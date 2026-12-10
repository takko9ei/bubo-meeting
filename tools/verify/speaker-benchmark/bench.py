#!/usr/bin/env python3
"""Generate and score local, unhinted Bubo speaker-separation benchmarks."""
import argparse
from array import array
from collections import Counter
from hashlib import file_digest
import json
from pathlib import Path
import platform
import subprocess
import sys
from time import perf_counter
import wave

SAMPLE_RATE = 16_000
SAMPLES_PER_MS = SAMPLE_RATE // 1000
MODELS = {
    "pyannote-segmentation-3.0.onnx": "220ad67ca923bef2fa91f2390c786097bf305bceb5e261d4af67b38e938e1079",
    "3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx": "f1ee61be04000b50392a63442e5dd9feaea7e81dddd494d3647cf1c3d88a1498",
}


def sha256(path):
    with path.open("rb") as source:
        return file_digest(source, "sha256").hexdigest()


def write_json(path, data):
    path.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def read_pcm(path):
    with wave.open(str(path), "rb") as wav:
        if (wav.getnchannels(), wav.getsampwidth(), wav.getframerate()) != (1, 2, SAMPLE_RATE):
            raise ValueError(f"Expected mono PCM16 at 16 kHz: {path.name}")
        samples = array("h", wav.readframes(wav.getnframes()))
    if sys.byteorder != "little":
        samples.byteswap()
    return samples


def write_pcm(path, samples):
    data = array("h", (max(-32768, min(32767, sample)) for sample in samples))
    if sys.byteorder != "little":
        data.byteswap()
    with wave.open(str(path), "wb") as wav:
        wav.setparams((1, 2, SAMPLE_RATE, 0, "NONE", "not compressed"))
        wav.writeframes(data.tobytes())


def trim_synthesis(samples):
    # Drop only leading/trailing sub-threshold 10 ms blocks. Internal pauses retain the turn label.
    block = SAMPLE_RATE // 100
    active = []
    for start in range(0, len(samples), block):
        window = samples[start:start + block]
        if sum(sample * sample for sample in window) >= len(window) * 120 * 120:
            active.append(start)
    if not active:
        raise ValueError("Generated utterance is silent")
    return samples[active[0]:min(len(samples), active[-1] + block)]


def generate(destination):
    destination.mkdir(parents=True, exist_ok=True)
    recipes = json.loads(Path(__file__).with_name("fixtures.json").read_text(encoding="utf-8"))
    cases = []
    for split, meetings in recipes.items():
        for meeting in meetings:
            reference = []
            mixed = []
            previous_end = 0
            for voice, gap_ms, gain, text in meeting["turns"]:
                # The repository owns these short synthetic phrases. No external synthesizer.
                utterance = destination / "utterance.wav"
                subprocess.run([
                    "ffmpeg", "-y", "-v", "error", "-f", "lavfi", "-i", f"flite=voice={voice}:text='{text}'",
                    "-ar", str(SAMPLE_RATE), "-ac", "1", str(utterance),
                ], check=True)
                samples = trim_synthesis(read_pcm(utterance))
                utterance.unlink()
                start = previous_end + gap_ms * SAMPLES_PER_MS
                end = start + len(samples)
                if start < 0 or end <= previous_end:
                    raise ValueError(f"Invalid overlap in {meeting['id']}")
                mixed.extend([0] * max(0, end - len(mixed)))
                for index, sample in enumerate(samples, start):
                    mixed[index] += round(gain * sample)
                reference.append([voice, start, end])
                previous_end = end
            mixed.extend([0] * SAMPLE_RATE)
            wav = f"{meeting['id']}.wav"
            write_pcm(destination / wav, mixed)
            cases.append({
                "id": meeting["id"], "split": split, "tags": meeting["tags"], "wav": wav,
                "sample_count": len(mixed), "reference": reference, "audio_sha256": sha256(destination / wav),
            })
    write_json(destination / "manifest.json", cases)


def score_intervals(reference, hypothesis, sample_count):
    # Compute overlap-exact DER components, with an optimal one-to-one global label mapping.
    changes = {0: [], sample_count: []}
    for track, intervals in enumerate((reference, hypothesis)):
        for label, start, end in intervals:
            if not 0 <= start < end <= sample_count:
                raise ValueError(f"Invalid interval {label}: {start}..{end}")
            changes.setdefault(start, []).append((track, label, 1))
            changes.setdefault(end, []).append((track, label, -1))
    active = [Counter(), Counter()]
    cooccurrences = Counter()
    ref_time = missed = false_alarm = same_cardinality = overlap = silence = 0
    previous = 0
    for boundary, events in sorted(changes.items()):
        width = boundary - previous
        ref, hyp = active
        ref_time += width * len(ref)
        missed += width * max(0, len(ref) - len(hyp))
        false_alarm += width * max(0, len(hyp) - len(ref))
        same_cardinality += width * min(len(ref), len(hyp))
        overlap += width if len(ref) > 1 else 0
        silence += width if not ref else 0
        for left in ref:
            for right in hyp:
                cooccurrences[left, right] += width
        for track, label, delta in events:
            active[track][label] += delta
            if active[track][label] == 0:
                del active[track][label]
        previous = boundary

    reference_labels = sorted({label for label, _, _ in reference})
    hypothesis_labels = sorted({label for label, _, _ in hypothesis})
    # Reference fixtures have at most four speakers. A bit mask avoids factorial permutations.
    best = {0: 0}
    for right in hypothesis_labels:
        next_best = dict(best)
        for mask, value in best.items():
            for index, left in enumerate(reference_labels):
                bit = 1 << index
                if mask & bit == 0 and cooccurrences[left, right] > 0:
                    new_mask = mask | bit
                    next_best[new_mask] = max(next_best.get(new_mask, 0), value + cooccurrences[left, right])
        best = next_best
    confusion = same_cardinality - max(best.values())
    return {
        "reference_count": len(reference_labels), "predicted_count": len(hypothesis_labels),
        "reference_speaker_samples": ref_time, "miss_samples": missed, "false_alarm_samples": false_alarm,
        "confusion_samples": confusion, "overlap_audio_samples": overlap, "silence_audio_samples": silence,
        "der": (missed + false_alarm + confusion) / ref_time if ref_time else None,
    }


def summarize(results):
    count = len(results)
    ref_time = sum(case["reference_speaker_samples"] for case in results)
    errors = sum(case["miss_samples"] + case["false_alarm_samples"] + case["confusion_samples"] for case in results)
    return {
        "cases": count,
        "correct_counts": sum(case["predicted_count"] == case["reference_count"] for case in results),
        "count_mae": sum(abs(case["predicted_count"] - case["reference_count"]) for case in results) / count,
        "micro_der": errors / ref_time if ref_time else None,
        "rtf": sum(case["wall_s"] for case in results) * SAMPLE_RATE / sum(case["sample_count"] for case in results),
    }


def run_benchmark(args):
    engine = args.engine.resolve()
    models = args.models.resolve()
    for name, expected in MODELS.items():
        path = models / name
        if not path.is_file() or sha256(path) != expected:
            raise ValueError(f"Missing or invalid pinned model {name}; no download was attempted")
    results = []
    for manifest in args.manifest:
        fixtures = json.loads(manifest.read_text(encoding="utf-8"))
        for case in fixtures:
            if args.split and case["split"] not in args.split:
                continue
            wav = manifest.parent / case["wav"]
            if sha256(wav) != case["audio_sha256"]:
                raise ValueError(f"Fixture bytes changed: {wav.name}")
            start = perf_counter()
            # This subcommand always uses automatic labels, with no count or manual marks.
            output = subprocess.run([engine, "diarize", wav.resolve(), models],
                                    check=True, capture_output=True, text=True, timeout=180)
            elapsed = perf_counter() - start
            hypothesis = [
                [interval["speaker_label"], interval["start_ms"] * SAMPLES_PER_MS,
                 min(interval["end_ms"] * SAMPLES_PER_MS, case["sample_count"])]
                for interval in json.loads(output.stdout)
            ]
            results.append({
                **{key: case[key] for key in ("id", "split", "tags", "sample_count", "audio_sha256")},
                **score_intervals(case["reference"], hypothesis, case["sample_count"]),
                "wall_s": elapsed,
                "rtf": elapsed * SAMPLE_RATE / case["sample_count"],
            })
            row = results[-1]
            error = f'{row["der"]:.1%}' if row["der"] is not None else "n/a"
            print(f'{row["id"]}: {row["reference_count"]} → {row["predicted_count"]}, '
                  f'DER={error}, wall={elapsed:.2f}s', flush=True)
    if not results:
        raise ValueError("No cases match the requested split")
    write_json(args.output, {
        "automatic_count": True,
        "sample_rate": SAMPLE_RATE,
        "platform": platform.platform(),
        "engine_sha256": sha256(engine),
        "model_sha256": MODELS,
        "splits": {
            split: summarize([case for case in results if case["split"] == split])
            for split in dict.fromkeys(case["split"] for case in results)
        },
        "cases": results,
    })


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    synth = commands.add_parser("generate")
    synth.add_argument("destination", type=Path)
    score = commands.add_parser("score")
    score.add_argument("--engine", type=Path, required=True)
    score.add_argument("--models", type=Path, required=True)
    score.add_argument("--manifest", type=Path, action="append", required=True)
    score.add_argument("--split", action="append", choices=["calibration", "holdout", "public_holdout"])
    score.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.command == "generate":
        generate(args.destination.resolve())
    else:
        run_benchmark(args)


if __name__ == "__main__":
    main()
