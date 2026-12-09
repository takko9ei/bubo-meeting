#!/usr/bin/env python3
"""计算英文 WER 或中文、日文 CER，支持 TXT 和统一 JSON。"""

import argparse
import json
from pathlib import Path
import re
import unicodedata


def read_transcript(path):
    text = path.read_text(encoding="utf-8")
    if path.suffix.lower() != ".json":
        return text
    payload = json.loads(text)
    if isinstance(payload, str):
        return payload
    words = payload["words"] if isinstance(payload, dict) else payload
    if not isinstance(words, list):
        raise ValueError("JSON 转录须提供 words 数组")
    pieces = [word["text"] for word in words]
    if not all(isinstance(piece, str) for piece in pieces):
        raise ValueError("词的 text 须为字符串")
    return " ".join(pieces)


def units(text, metric):
    normalized = unicodedata.normalize("NFKC", text).casefold().replace("’", "'")
    if metric == "wer":
        return re.findall(r"[^\W_]+(?:'[^\W_]+)*", normalized)
    return [char for char in normalized if unicodedata.category(char)[0] in "LMN"]


def edit_distance(left, right):
    if len(left) < len(right):
        left, right = right, left
    previous = list(range(len(right) + 1))
    for row, left_unit in enumerate(left, start=1):
        current = [row]
        for column, right_unit in enumerate(right, start=1):
            current.append(min(
                previous[column] + 1,
                current[-1] + 1,
                previous[column - 1] + (left_unit != right_unit),
            ))
        previous = current
    return previous[-1]


def score(reference, hypothesis, metric):
    ref = units(reference, metric)
    hyp = units(hypothesis, metric)
    errors = edit_distance(ref, hyp)
    return {
        "metric": metric, "errors": errors, "reference_units": len(ref),
        "hypothesis_units": len(hyp), "rate": errors / len(ref) if ref else (None if hyp else 0.0),
    }


def self_test():
    assert score("Hello, WORLD!", "Hello there world.", "wer")["rate"] == 0.5
    assert score("别客气。", "別客气！", "cer")["errors"] == 1
    assert score("今 日、雨。", "今日雨", "cer")["rate"] == 0
    assert score("Don't", "don’t", "wer")["rate"] == 0
    assert score("", "word", "wer")["rate"] is None
    assert score("", "", "wer")["rate"] == 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", nargs="?", type=Path, help="参考 TXT 或 JSON")
    parser.add_argument("hypothesis", nargs="?", type=Path, help="待评估 TXT 或 JSON")
    parser.add_argument("--metric", choices=("wer", "cer"), default="wer", help="英文用 wer，中日文用 cer")
    parser.add_argument("--self-test", action="store_true", help="运行内置自测")
    args = parser.parse_args()
    if args.self_test:
        self_test()
        print("wer_cer 自测通过")
        return
    if args.reference is None or args.hypothesis is None:
        parser.error("请提供参考和待评估文件，或使用 --self-test")
    try:
        result = score(read_transcript(args.reference), read_transcript(args.hypothesis), args.metric)
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
