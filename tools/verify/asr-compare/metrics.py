"""Deterministic text and timestamp metrics shared by both engines."""
import re
import statistics
import unicodedata


def units(text, language):
    text = unicodedata.normalize("NFKC", text).casefold()
    if language == "en":
        return re.findall(r"[^\W_]+(?:['’][^\W_]+)*", text.replace("’", "'"), re.UNICODE)
    return [char for char in text if unicodedata.category(char)[0] in "LMN"]


def error_rate(reference, hypothesis, language):
    ref, hyp = units(reference, language), units(hypothesis, language)
    if not ref:
        raise ValueError("empty reference")
    previous = list(range(len(hyp) + 1))
    for i, word in enumerate(ref, 1):
        row = [i]
        for j, observed in enumerate(hyp, 1):
            row.append(min(row[-1] + 1, previous[j] + 1, previous[j - 1] + (word != observed)))
        previous = row
    return {"name": "WER" if language == "en" else "CER", "edits": previous[-1],
            "reference_units": len(ref), "value": previous[-1] / len(ref)}


def whisper_words(segments, language="en"):
    """Join BPE fragments and use DTW time (units of 10 ms) at each word onset."""
    words = []
    for segment in segments:
        parts, starts = [], {}
        length = 0
        for token in segment.get("tokens", []):
            part = token["text"]
            if part.startswith(("[_", "<|")) or not part:
                continue
            position = length + len(part) - len(part.lstrip())
            start = token.get("t_dtw", -1)
            if start >= 0:
                starts[position] = round(start * 10)
            parts.append(part)
            length += len(part)
        text = "".join(parts)
        if language == "en":
            for word in re.finditer(r"[^\W_]+(?:['’][^\W_]+)*", text):
                words.append((word.group(), starts.get(word.start())))
        else:
            words.extend((char, starts.get(index)) for index, char in enumerate(text) if units(char, language))
    return words


def onset_error(reference, hypothesis, language="en"):
    """Use monotonic Levenshtein matches, excluding substitutions and missing times."""
    hyp = [(unit, start) for text, start in hypothesis for unit in units(text, language)]
    n, m = len(reference), len(hyp)
    distance = [[0] * (m + 1) for _ in range(n + 1)]
    distance[0] = list(range(m + 1))
    for i in range(1, n + 1):
        distance[i][0] = i
        for j in range(1, m + 1):
            distance[i][j] = min(
                distance[i - 1][j] + 1, distance[i][j - 1] + 1,
                distance[i - 1][j - 1] + (reference[i - 1]["word"] != hyp[j - 1][0]),
            )
    i, j = n, m
    errors = []
    while i and j:
        word, start = hyp[j - 1]
        ref = reference[i - 1]
        cost = word != ref["word"]
        if distance[i][j] == distance[i - 1][j - 1] + cost:
            if not cost and start is not None:
                errors.append(abs(ref["start_ms"] - start))
            i, j = i - 1, j - 1
        elif distance[i][j] == distance[i - 1][j] + 1:
            i -= 1
        else:
            j -= 1
    return onset_summary(errors, n)


def onset_summary(errors, n):
    return {
        "matched_words": len(errors), "reference_words": n,
        "mae_ms": statistics.mean(errors) if errors else None,
        "median_ms": statistics.median(errors) if errors else None,
        "max_ms": max(errors, default=None),
    }
