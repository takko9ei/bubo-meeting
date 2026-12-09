"""Score optional human annotations, using the desktop diarizer and P1 scorers."""
import json
import sys
from pathlib import Path

from metrics import onset_summary, units

HERE = Path(__file__).resolve().parent
EVAL = HERE / "eval" if (HERE / "eval").is_dir() else HERE.parents[1] / "eval"
sys.path.insert(0, str(EVAL))

import align_accuracy
import der
from rapidfuzz.distance import Levenshtein


def match_units(reference, hypothesis):
    left = [word["text"] for word in reference]
    right = [word["text"] for word in hypothesis]
    for op in Levenshtein.opcodes(left, right):
        if op.tag == "equal":
            yield from zip(range(op.src_start, op.src_end), range(op.dest_start, op.dest_end))


def word_scores(payload):
    language = payload["language"]
    audio_ms = payload["audio_ms"]
    reference = []
    last_start = -1
    for word in align_accuracy.read_words(Path(payload["reference"])):
        start, end = word["start_ms"], word["end_ms"]
        if type(start) is not int or type(end) is not int or not 0 <= start < end <= audio_ms or start < last_start:
            raise ValueError("参考词须按起点排序，并提供音频内的 start_ms 和 end_ms 整数")
        last_start = start
        speaker = align_accuracy.speaker({"speaker": word.get("speaker")})
        reference.extend(dict(text=unit, start_ms=start, speaker=speaker) for unit in units(word["text"], language))
    if not reference:
        raise ValueError("词参考没有可评测内容")

    timed = [dict(text=unit, start_ms=start) for text, start in payload["onset"]
             for unit in units(text, language)]
    errors = [abs(reference[i]["start_ms"] - timed[j]["start_ms"])
              for i, j in match_units(reference, timed) if timed[j]["start_ms"] is not None]
    result = {"word_onset_error": onset_summary(errors, len(reference))}
    if payload["mapping"] is not None:
        mapping = payload["mapping"]
        observed = [dict(text=unit, speaker=mapping.get(str(word["speaker"])))
                    for word in payload["assigned"] for unit in units(word["text"], language)]
        projected = [dict(text=word["text"], speaker=None) for word in reference]
        matched = 0
        for i, j in match_units(reference, observed):
            projected[i]["speaker"] = observed[j]["speaker"]
            matched += 1
        result["speaker_attribution"] = {
            **align_accuracy.accuracy(reference, projected),
            "matched_reference_units": matched, "reference_units": len(reference),
        }
    return result


def diarization_score(payload):
    reference = der.read_intervals(Path(payload["reference"]))
    if len(reference) != 1:
        raise ValueError("每个 RTTM 必须包含一个录音和一个通道")
    if any(item.end > payload["audio_ms"] for items in reference.values() for item in items):
        raise ValueError("RTTM 区间超出音频时长")
    intervals = [der.Interval(item["speaker_label"], item["start_ms"], item["end_ms"])
                 for item in payload["intervals"]]
    result = der.score(reference, {None: intervals})
    mapping = result.pop("mappings")[0]["hyp_to_ref"]
    return {"metrics": result, "mapping": mapping}


if __name__ == "__main__":
    payload = json.load(sys.stdin)
    result = diarization_score(payload) if sys.argv[1] == "der" else word_scores(payload)
    print(json.dumps(result, ensure_ascii=False))
