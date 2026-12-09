#!/usr/bin/env python3
"""在 CPU 上运行 VAD、whisper.cpp 转录和 sherpa-onnx 说话人分离。"""

import argparse
import json
import math
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import wave

import numpy as np
import sherpa_onnx


HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
MODELS = HERE / "models"
SAMPLE_RATE = 16_000


def normalize_wav(source, destination):
    subprocess.run(
        [
            "ffmpeg", "-nostdin", "-v", "error", "-i", str(source),
            "-vn", "-ac", "1", "-ar", str(SAMPLE_RATE), "-c:a", "pcm_s16le",
            str(destination),
        ],
        check=True,
    )
    with wave.open(str(destination), "rb") as wav:
        samples = np.frombuffer(wav.readframes(wav.getnframes()), dtype="<i2")
    if not samples.size:
        raise ValueError("输入音频没有样本")
    return samples


def silero_regions(audio, model, threads):
    vad_config = sherpa_onnx.SileroVadModelConfig(
        model=str(model), threshold=0.5, min_silence_duration=0.25,
        min_speech_duration=0.20, max_speech_duration=25,
    )
    config = sherpa_onnx.VadModelConfig(
        silero_vad=vad_config, sample_rate=SAMPLE_RATE, num_threads=threads,
        provider="cpu",
    )
    if not config.validate():
        raise ValueError("Silero VAD 配置无效")
    vad = sherpa_onnx.VoiceActivityDetector(config, buffer_size_in_seconds=30)
    regions = []

    def collect():
        while not vad.empty():
            segment = vad.front
            start = int(segment.start)
            end = min(start + len(segment.samples), len(audio))
            if start < end:
                regions.append((start, end))
            vad.pop()

    window = vad_config.window_size
    for offset in range(0, len(audio), window):
        frame = audio[offset:offset + window]
        vad.accept_waveform(np.pad(frame, (0, window - len(frame))) if len(frame) < window else frame)
        collect()
    vad.flush()
    collect()
    return regions


def energy_regions(audio, threshold_db):
    frame_size = 480
    max_gap = SAMPLE_RATE // 4
    min_size = SAMPLE_RATE // 5
    limit = 10 ** (threshold_db / 10)
    regions = []
    for start in range(0, len(audio), frame_size):
        frame = audio[start:start + frame_size]
        if float(np.mean(frame * frame)) < limit:
            continue
        end = start + len(frame)
        if regions and start - regions[-1][1] <= max_gap:
            regions[-1] = (regions[-1][0], end)
        else:
            regions.append((start, end))
    return [(start, end) for start, end in regions if end - start >= min_size]


def to_ms(samples):
    return round(samples * 1000 / SAMPLE_RATE)


def write_clips(pcm, regions, directory, max_samples):
    clips = []
    for start, end in regions:
        duration = end - start
        count = (duration + max_samples - 1) // max_samples
        for index in range(count):
            left = start + duration * index // count
            right = start + duration * (index + 1) // count
            path = directory / f"clip-{len(clips):04d}.wav"
            with wave.open(str(path), "wb") as wav:
                wav.setparams((1, 2, SAMPLE_RATE, 0, "NONE", "not compressed"))
                wav.writeframes(pcm[left:right].tobytes())
            clips.append({"path": str(path), "start_ms": to_ms(left), "end_ms": to_ms(right)})
    return clips


def diarize(audio, args):
    config = sherpa_onnx.OfflineSpeakerDiarizationConfig(
        segmentation=sherpa_onnx.OfflineSpeakerSegmentationModelConfig(
            pyannote=sherpa_onnx.OfflineSpeakerSegmentationPyannoteModelConfig(
                model=str(args.segmentation_model), window_shift_ratio=0.1,
            ),
            num_threads=args.threads,
            provider="cpu",
        ),
        embedding=sherpa_onnx.SpeakerEmbeddingExtractorConfig(
            model=str(args.embedding_model), num_threads=args.threads, provider="cpu",
        ),
        clustering=sherpa_onnx.FastClusteringConfig(
            num_clusters=args.speakers if args.speakers is not None else -1,
            threshold=args.cluster_threshold,
        ),
        min_duration_on=0.3,
        min_duration_off=0.5,
    )
    if not config.validate():
        raise ValueError("sherpa-onnx 分离配置无效，请检查模型参数")
    engine = sherpa_onnx.OfflineSpeakerDiarization(config)
    if engine.sample_rate != SAMPLE_RATE:
        raise ValueError(f"分离模型采样率为 {engine.sample_rate}，需要 {SAMPLE_RATE}")
    intervals = []
    duration_ms = to_ms(len(audio))
    for segment in engine.process(audio).sort_by_start_time():
        start = max(0, round(segment.start * 1000))
        end = min(duration_ms, round(segment.end * 1000))
        if start < end:
            intervals.append({
                "speaker_label": f"speaker_{segment.speaker:02d}",
                "start_ms": start,
                "end_ms": end,
                # sherpa-onnx 的公开结果只含起止和聚类编号。
                "confidence": None,
            })
    return intervals


def call_core(executable, action, payload):
    process = subprocess.run(
        [str(executable), action], input=json.dumps(payload),
        stdout=subprocess.PIPE, text=True, check=True,
    )
    return json.loads(process.stdout)["words"]


def log(message):
    print(message, file=sys.stderr, flush=True)


def run(args):
    started = time.perf_counter()
    if args.vad == "auto":
        vad_name = "silero" if args.vad_model.is_file() else "energy"
    else:
        vad_name = args.vad
    required = [args.wav, args.whisper_model, args.segmentation_model, args.embedding_model, args.core]
    if vad_name == "silero":
        required.append(args.vad_model)
    for path in required:
        if not path.is_file():
            raise ValueError(f"找不到文件：{path}")

    with tempfile.TemporaryDirectory(prefix="bubo-pipeline-") as work:
        directory = Path(work)
        pcm = normalize_wav(args.wav, directory / "normalized.wav")
        audio = pcm.astype(np.float32) / 32768
        duration_ms = to_ms(len(audio))
        stage = time.perf_counter()
        if vad_name == "silero":
            regions = silero_regions(audio, args.vad_model, args.threads)
        else:
            regions = energy_regions(audio, args.energy_threshold_db)
        clips = write_clips(pcm, regions, directory, args.max_clip_seconds * SAMPLE_RATE)
        speech = [
            {"start_ms": clip["start_ms"], "end_ms": clip["end_ms"]}
            for clip in clips
        ]
        vad_seconds = time.perf_counter() - stage
        log(f"输入 {args.wav.name}，{duration_ms / 1000:.3f} 秒；VAD={vad_name}，"
            f"{len(clips)} 个 ASR 片段，耗时 {vad_seconds:.3f} 秒")

        stage = time.perf_counter()
        words = call_core(args.core.resolve(), "transcribe", {
            "engine": {"executable": args.whisper_cli, "model": str(args.whisper_model), "threads": args.threads},
            "options": {"language": "auto" if args.language == "auto" else {"locked": args.language},
                        "glossary": args.term},
            "clips": clips,
        })
        asr_seconds = time.perf_counter() - stage
        log(f"whisper.cpp {args.whisper_model.name}，{len(words)} 个转录单位，耗时 {asr_seconds:.3f} 秒")

        stage = time.perf_counter()
        intervals = diarize(audio, args)
        diarization_seconds = time.perf_counter() - stage
        log(f"sherpa-onnx：{len(intervals)} 个区间，{len({i['speaker_label'] for i in intervals})} 个聚类，"
            f"耗时 {diarization_seconds:.3f} 秒")

        words = call_core(args.core.resolve(), "align", {"words": words, "diarization_intervals": intervals})
    assigned = sum(word["speaker"] is not None for word in words)
    document = {
        "schema_version": 1,
        "source": args.wav.name,
        "duration_ms": duration_ms,
        "vad": {"method": vad_name, "clips": speech, "max_clip_seconds": args.max_clip_seconds},
        "asr": {"engine": "whisper.cpp", "model": args.whisper_model.name, "language": args.language},
        "diarization": {
            "engine": "sherpa-onnx", "expected_speakers": args.speakers, "cluster_threshold": args.cluster_threshold,
        },
        "words": words,
        "diarization_intervals": intervals,
        "timing_seconds": {
            "vad": round(vad_seconds, 3), "asr": round(asr_seconds, 3),
            "diarization": round(diarization_seconds, 3),
            "total": round(time.perf_counter() - started, 3),
        },
    }
    args.output.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(
        mode="w", encoding="utf-8", dir=args.output.parent, delete=False,
    ) as temp_output:
        temp_path = Path(temp_output.name)
        try:
            json.dump(document, temp_output, ensure_ascii=False, indent=2, allow_nan=False)
            temp_output.write("\n")
            temp_output.close()
            temp_path.replace(args.output)
        finally:
            temp_path.unlink(missing_ok=True)
    log(f"归属已确定 {assigned}/{len(words)}，总耗时 {document['timing_seconds']['total']:.3f} 秒，"
        f"写入 {args.output}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("wav", type=Path, help="待处理的本地 WAV")
    parser.add_argument("-o", "--output", required=True, type=Path, help="统一 JSON 输出路径")
    parser.add_argument("--core", type=Path, default=ROOT / "target/debug/examples/pipeline_core", help="Rust JSON 桥接程序")
    parser.add_argument("--whisper-cli", default="whisper-cli", help="whisper-cli 路径或命令名")
    parser.add_argument("--whisper-model", type=Path, required=True, help="whisper.cpp GGML 模型路径")
    parser.add_argument("--language", default="auto", help="auto 逐段检测，或锁定语言代码，例如 zh、ja、en")
    parser.add_argument("--term", action="append", default=[], help="术语提示，可重复指定")
    parser.add_argument("--vad", choices=("auto", "silero", "energy"), default="auto", help="auto 在模型缺失时使用能量 VAD")
    parser.add_argument("--vad-model", type=Path, default=MODELS / "silero_vad.onnx", help="Silero ONNX 模型")
    parser.add_argument("--energy-threshold-db", type=float, default=-42, help="能量 VAD 的 RMS 阈值（dBFS）")
    parser.add_argument("--segmentation-model", type=Path, default=MODELS / "sherpa-onnx-pyannote-segmentation-3-0/model.onnx", help="segmentation-3.0 ONNX 模型")
    parser.add_argument("--embedding-model", type=Path, default=MODELS / "3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx", help="3D-Speaker ERes2Net ONNX 模型")
    parser.add_argument("--speakers", type=int, help="已知说话人数，缺省时按距离阈值聚类")
    parser.add_argument("--cluster-threshold", type=float, default=0.9, help="人数未知时的聚类距离阈值")
    parser.add_argument("--max-clip-seconds", type=int, default=25, help="每个 ASR 片段的秒数上限，范围 1–25")
    parser.add_argument("--threads", type=int, default=2, help="CPU 推理线程数")
    args = parser.parse_args()
    if args.threads < 1 or (args.speakers is not None and args.speakers < 1):
        parser.error("线程数和已知说话人数必须为正整数")
    if not 1 <= args.max_clip_seconds <= 25:
        parser.error("ASR 片段上限必须在 1–25 秒内")
    if not 0 <= args.cluster_threshold <= 2:
        parser.error("聚类距离阈值必须在 [0, 2] 内")
    if not math.isfinite(args.energy_threshold_db) or args.energy_threshold_db >= 0:
        parser.error("能量阈值须为有限负数")
    try:
        run(args)
    except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        parser.exit(1, f"管线失败：{error}\n")


if __name__ == "__main__":
    main()
