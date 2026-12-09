#!/usr/bin/env python3
"""评估同一词流上人工标记投影的词级说话人归属准确率。"""

import argparse
import json
from pathlib import Path


def read_words(path):
    payload = json.loads(path.read_text(encoding="utf-8"))
    words = payload["words"] if isinstance(payload, dict) else payload
    if not isinstance(words, list):
        raise ValueError("JSON 须提供 words 数组")
    return words


def speaker(word):
    value = word["speaker"]
    if value is not None and type(value) not in (str, int):
        raise ValueError("speaker 须为字符串、整数或 null")
    return None if word.get("attribution") == "uncertain" else value


def accuracy(reference, hypothesis):
    if len(reference) != len(hypothesis):
        raise ValueError("参考和待评估须使用同一词流，词数不同")
    scored = correct = unassigned = 0
    for index, (ref, hyp) in enumerate(zip(reference, hypothesis), start=1):
        if not isinstance(ref["text"], str) or ref["text"] != hyp["text"]:
            raise ValueError(f"第 {index} 个词的文本不一致")
        expected, predicted = speaker(ref), speaker(hyp)
        if expected is not None:
            scored += 1
            correct += expected == predicted
            unassigned += predicted is None
    return {
        "accuracy": correct / scored if scored else None,
        "correct": correct, "scored": scored, "unassigned": unassigned,
        "reference_without_label": len(reference) - scored,
    }


def self_test():
    ref = [{"text": "甲", "speaker": 1}, {"text": "乙", "speaker": 2}, {"text": "丙", "speaker": None}]
    hyp = [{"text": "甲", "speaker": 1}, {"text": "乙", "speaker": None, "attribution": "uncertain"},
           {"text": "丙", "speaker": 3}]
    assert accuracy(ref, hyp) == {
        "accuracy": 0.5, "correct": 1, "scored": 2, "unassigned": 1, "reference_without_label": 1,
    }
    assert accuracy([], [])["accuracy"] is None
    try:
        accuracy(ref, hyp[:-1])
    except ValueError:
        pass
    else:
        raise AssertionError("词数不符时应拒绝计算")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("reference", nargs="?", type=Path, help="参考词归属 JSON")
    parser.add_argument("hypothesis", nargs="?", type=Path, help="待评估词归属 JSON")
    parser.add_argument("--self-test", action="store_true", help="运行内置自测")
    args = parser.parse_args()
    if args.self_test:
        self_test()
        print("align_accuracy 自测通过")
        return
    if args.reference is None or args.hypothesis is None:
        parser.error("请提供参考和待评估文件，或使用 --self-test")
    try:
        result = accuracy(read_words(args.reference), read_words(args.hypothesis))
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
