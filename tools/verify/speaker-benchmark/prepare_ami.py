#!/usr/bin/env python3
"""Prepare two attributed AMI Array1-01 holdout excerpts from local CC BY 4.0 source files."""
import argparse
from pathlib import Path
import wave
from xml.etree import ElementTree
from zipfile import ZipFile

from bench import SAMPLE_RATE, sha256, write_json

ANNOTATIONS = "ami_public_manual_1.6.2.zip"
ANNOTATIONS_SHA256 = "b56e5babb2496b8795deeeda7e71178d7fbc9963f94276cf2a3f4b56ebbc9f9d"
ORIGINALS = {
    "ES2002a": "38887e3bf7b597fe348f3818e9fc9844d7a1e15382aab52e5316dc3228fb6c1d",
    "ES2016a": "e858a6891f775f240c78e932e431782a7ec61c3e868ca50a3a3988f0f98ad043",
}
WINDOWS_S = (120, 300, 480)
DURATION_S = 35


def read_turns(annotations, meeting):
    reference = []
    prefix = f"segments/{meeting}."
    for name in sorted(annotations.namelist()):
        if not name.startswith(prefix) or not name.endswith(".segments.xml"):
            continue
        speaker = name.removeprefix(prefix).split(".", maxsplit=1)[0]
        for element in ElementTree.fromstring(annotations.read(name)).iter("segment"):
            start, end = (round(float(element.attrib[key]) * SAMPLE_RATE)
                          for key in ("transcriber_start", "transcriber_end"))
            if end > start:
                reference.append((speaker, start, end))
    return reference


def select_window(reference, total_samples):
    for start_s in WINDOWS_S:
        start = start_s * SAMPLE_RATE
        end = start + DURATION_S * SAMPLE_RATE
        if end > total_samples:
            continue
        clipped = [(speaker, max(left, start) - start, min(right, end) - start)
                   for speaker, left, right in reference if left < end and right > start]
        totals = {}
        for speaker, left, right in clipped:
            totals[speaker] = totals.get(speaker, 0) + right - left
        # Choose from annotations alone, before running any diarization predictions.
        if sum(total >= 1.5 * SAMPLE_RATE for total in totals.values()) >= 2 and sum(totals.values()) >= 20 * SAMPLE_RATE:
            return start_s, clipped
    raise ValueError("No predefined window met the annotation-only selection criteria")


def prepare(sources, destination):
    archive = sources / ANNOTATIONS
    if sha256(archive) != ANNOTATIONS_SHA256:
        raise ValueError("AMI annotation archive failed SHA256 check")
    destination.mkdir(parents=True, exist_ok=True)
    cases = []
    with ZipFile(archive) as annotations:
        for meeting, expected in ORIGINALS.items():
            original = sources / f"{meeting}.Array1-01.wav"
            if sha256(original) != expected:
                raise ValueError(f"AMI signal failed SHA256 check: {original.name}")
            wav = f"ami-{meeting}.wav"
            with wave.open(str(original), "rb") as signal:
                if (signal.getnchannels(), signal.getsampwidth(), signal.getframerate()) != (1, 2, SAMPLE_RATE):
                    raise ValueError(f"Unexpected input format: {original.name}")
                start_s, reference = select_window(read_turns(annotations, meeting), signal.getnframes())
                signal.setpos(start_s * SAMPLE_RATE)
                with wave.open(str(destination / wav), "wb") as excerpt:
                    excerpt.setparams(signal.getparams())
                    excerpt.writeframes(signal.readframes(DURATION_S * SAMPLE_RATE))
            cases.append({
                "id": f"ami-{meeting}", "split": "public_holdout", "tags": ["CC BY 4.0", "single far-field mic"],
                "wav": wav, "sample_count": DURATION_S * SAMPLE_RATE, "reference": reference,
                "audio_sha256": sha256(destination / wav), "source_meeting": meeting,
                "source_start_s": start_s, "source_end_s": start_s + DURATION_S,
            })
    write_json(destination / "manifest.json", cases)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sources", type=Path)
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    prepare(args.sources, args.destination)
