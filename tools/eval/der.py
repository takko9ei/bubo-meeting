#!/usr/bin/env python3
"""用最优说话人映射计算 DER，支持 RTTM 和毫秒区间 JSON。"""

import argparse
from collections import Counter, defaultdict
from dataclasses import dataclass
from decimal import Decimal
import json
from pathlib import Path


@dataclass(frozen=True)
class Interval:
    speaker: str
    start: int
    end: int

    def __post_init__(self):
        if not isinstance(self.speaker, str) or not self.speaker.strip():
            raise ValueError("区间需含非空说话人标签")
        if type(self.start) is not int or type(self.end) is not int or not 0 <= self.start < self.end:
            raise ValueError("区间须为 start < end 的非负整数毫秒")


def read_intervals(path):
    text = path.read_text(encoding="utf-8")
    if path.suffix.lower() == ".json":
        payload = json.loads(text)
        entries = payload["diarization_intervals"] if isinstance(payload, dict) else payload
        if not isinstance(entries, list):
            raise ValueError("JSON 分离结果须提供 diarization_intervals 数组")
        return {None: [
            Interval(entry["speaker_label"], entry["start_ms"], entry["end_ms"])
            for entry in entries
        ]}
    recordings = defaultdict(list)
    for line_number, line in enumerate(text.splitlines(), start=1):
        fields = line.split()
        if not fields or fields[0].startswith("#") or fields[0] == "SPKR-INFO":
            continue
        if len(fields) != 10 or fields[0] != "SPEAKER":
            raise ValueError(f"{path}:{line_number}：无效的 RTTM SPEAKER 记录")
        start = Decimal(fields[3])
        duration = Decimal(fields[4])
        if not start.is_finite() or not duration.is_finite() or start < 0 or duration <= 0:
            raise ValueError(f"{path}:{line_number}：RTTM 时间无效")
        recordings[(fields[1], fields[2])].append(
            Interval(fields[7], round(start * 1000), round((start + duration) * 1000))
        )
    return dict(recordings)


def scored_spans(reference, hypothesis, collar_ms, skip_overlap):
    events = defaultdict(list)
    for stream, intervals in enumerate((reference, hypothesis)):
        for interval in intervals:
            events[interval.start].append((stream, interval.speaker, 1))
            events[interval.end].append((stream, interval.speaker, -1))
            if stream == 0 and collar_ms:
                for boundary in (interval.start, interval.end):
                    events[max(boundary - collar_ms, 0)].append((2, "", 1))
                    events[boundary + collar_ms].append((2, "", -1))
    active = [Counter(), Counter(), Counter()]
    previous = 0
    for time, changes in sorted(events.items()):
        ref, hyp, collar = active
        if (time > previous and not collar and (ref or hyp)
                and (not skip_overlap or len(ref) <= 1)):
            yield time - previous, frozenset(ref), frozenset(hyp)
        for stream, speaker, delta in changes:
            active[stream][speaker] += delta
            if active[stream][speaker] == 0:
                del active[stream][speaker]
        previous = time


def score_one(reference, hypothesis, collar_ms=250, skip_overlap=False):
    from scipy.optimize import linear_sum_assignment
    import numpy as np

    spans = list(scored_spans(reference, hypothesis, collar_ms, skip_overlap))
    ref_ids = sorted({speaker for _, ref, _ in spans for speaker in ref})
    hyp_ids = sorted({speaker for _, _, hyp in spans for speaker in hyp})
    ref_indices = {speaker: index for index, speaker in enumerate(ref_ids)}
    hyp_indices = {speaker: index for index, speaker in enumerate(hyp_ids)}
    overlap = np.zeros((len(ref_ids), len(hyp_ids)), dtype=np.int64)
    for duration, ref, hyp in spans:
        for ref_id in ref:
            for hyp_id in hyp:
                overlap[ref_indices[ref_id], hyp_indices[hyp_id]] += duration
    rows, columns = linear_sum_assignment(overlap, maximize=True)
    mapping = {hyp_ids[c]: ref_ids[r] for r, c in zip(rows, columns) if overlap[r, c] > 0}

    result = {"reference_ms": 0, "miss_ms": 0, "false_alarm_ms": 0, "confusion_ms": 0}
    for duration, ref, hyp in spans:
        correct = sum(mapping.get(speaker) in ref for speaker in hyp)
        result["reference_ms"] += duration * len(ref)
        result["miss_ms"] += duration * max(0, len(ref) - len(hyp))
        result["false_alarm_ms"] += duration * max(0, len(hyp) - len(ref))
        result["confusion_ms"] += duration * (min(len(ref), len(hyp)) - correct)
    return result, mapping


def score(reference, hypothesis, collar_ms=250, skip_overlap=False):
    if None in reference and None not in hypothesis and hypothesis:
        if len(hypothesis) != 1:
            raise ValueError("单录音 JSON 须与单录音、单通道 RTTM 配对")
        reference = {next(iter(hypothesis)): reference[None]}
    if None in hypothesis and None not in reference and reference:
        if len(reference) != 1:
            raise ValueError("单录音 JSON 须与单录音、单通道 RTTM 配对")
        hypothesis = {next(iter(reference)): hypothesis[None]}

    totals = Counter(reference_ms=0, miss_ms=0, false_alarm_ms=0, confusion_ms=0)
    mappings = []
    for key in sorted(reference.keys() | hypothesis.keys(), key=lambda key: key or ("", "")):
        counts, mapping = score_one(reference.get(key, []), hypothesis.get(key, []), collar_ms, skip_overlap)
        totals.update(counts)
        mappings.append({"recording": key, "hyp_to_ref": mapping})
    base = totals["reference_ms"]
    components = {name: totals[f"{name}_ms"] for name in ("miss", "false_alarm", "confusion")}
    errors = sum(components.values())
    return {
        "der": errors / base if base else (None if errors else 0.0),
        **{name: count / base if base else None for name, count in components.items()},
        **totals, "collar_ms_each_side": collar_ms, "skip_overlap": skip_overlap, "mappings": mappings,
    }


def self_test():
    ref = [Interval("A", 0, 2000), Interval("B", 2000, 4000)]
    hyp = [Interval("x", 0, 1000), Interval("y", 1500, 4500)]
    result = score({None: ref}, {None: hyp}, 0)
    assert result["der"] == 0.375
    assert (result["miss_ms"], result["false_alarm_ms"], result["confusion_ms"]) == (500, 500, 500)
    assert result["mappings"][0]["hyp_to_ref"] == {"x": "A", "y": "B"}

    ref = [Interval("A", 1000, 3000)]
    hyp = [Interval("x", 1100, 2900)]
    assert score({None: ref}, {None: hyp})["der"] == 0
    assert score({None: ref}, {None: hyp})["reference_ms"] == 1500

    ref = [Interval("A", 0, 2000), Interval("B", 1000, 2000)]
    hyp = [Interval("x", 0, 2000), Interval("x", 1200, 1500)]
    assert score({None: ref}, {None: hyp}, 0)["miss_ms"] == 1000
    assert score({None: ref}, {None: hyp}, 0, skip_overlap=True)["der"] == 0
    assert score({}, {None: hyp}, 0)["false_alarm_ms"] == 2000
    assert score({None: ref}, {}, 0)["der"] == 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", nargs="?", type=Path, help="参考 RTTM 或 JSON")
    parser.add_argument("hypothesis", nargs="?", type=Path, help="待评估 RTTM 或 JSON")
    parser.add_argument("--collar-ms", type=int, default=250, help="参考边界每侧排除的毫秒数，默认 250")
    parser.add_argument("--skip-overlap", action="store_true", help="跳过参考中两人以上同时讲话的区间")
    parser.add_argument("--self-test", action="store_true", help="运行内置自测")
    args = parser.parse_args()
    if args.self_test:
        self_test()
        print("der 自测通过")
        return
    if args.reference is None or args.hypothesis is None:
        parser.error("请提供参考和待评估文件，或使用 --self-test")
    if args.collar_ms < 0:
        parser.error("collar 毫秒数必须非负")
    try:
        result = score(read_intervals(args.reference), read_intervals(args.hypothesis), args.collar_ms, args.skip_overlap)
    except (OSError, ValueError, KeyError, TypeError, ArithmeticError, ImportError) as error:
        parser.error(str(error))
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
