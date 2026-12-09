# P1 本地评测台

Python 3.12 环境中安装 DER 的依赖。两个文本评测脚本可直接用 Python 标准库运行。

```bash
python -m pip install -r tools/eval/requirements.txt
python tools/eval/wer_cer.py --self-test
python tools/eval/der.py --self-test
python tools/eval/align_accuracy.py --self-test
```

三个脚本均支持 `--help`，结果以 JSON 写到标准输出。比率以小数表示，例如 `0.25` 表示 25%。

| 命令 | 输入 | 评分口径 |
| --- | --- | --- |
| `python tools/eval/wer_cer.py ref.txt hyp.json --metric wer` | 纯文本、JSON 字符串或统一 JSON 的 `words[].text`。 | NFKC 归一化并折叠大小写，英文按词。保留英文词内撇号，忽略其余标点。 |
| `python tools/eval/wer_cer.py ref.txt hyp.json --metric cer` | 与 WER 相同。 | 中日文按 Unicode 字符计数。保留字母、数字和组合标记，忽略空白与标点。保留繁简差异。 |
| `python tools/eval/der.py ref.rttm hyp.json --collar-ms 250` | RTTM 或统一 JSON 的 `diarization_intervals`。JSON 可直接提供区间数组，每项含 `speaker_label`、`start_ms`、`end_ms`。 | 默认为参考边界每侧排除 250 ms，并计入重叠发言。加 `--skip-overlap` 可排除参考重叠区间。 |
| `python tools/eval/align_accuracy.py ref-words.json hyp.json` | 两份统一 JSON 或词数组。按位置比较同一词流，每个词须有 `text` 和 `speaker`。 | 只评分参考有明确归属的词。待评估词标为 `uncertain` 或 `speaker: null` 时记错。整数与字符串说话人标识按原值精确比较。 |

WER 和 CER 使用 Levenshtein 编辑距离除以参考单位数。参考为空而输出非空时，比率为 `null`，同时返回插入所产生的错误数。两边都为空时比率为 0。人工归属在无可评分词时返回 `null`。比较不同 ASR 转录文本时使用 WER/CER，再用同一词流评估标记投影。

DER 在排除 collar 后，对每个录音和通道分别按共同发言时长做匈牙利一对一映射，再汇总漏检、误报和混淆的说话人毫秒数。分母为参考说话人总时长，同时讲话各自计入。评分覆盖输入区间的整个时间轴，因此也计算参考静音处的误报。参考分母为 0 时保留原始时长，有误报时 DER 为 `null`。RTTM 以秒为单位，读入时四舍五入到毫秒。单录音 JSON 可直接与单录音、单通道 RTTM 配对。与 pyannote 对照时，传给本工具的单侧 collar 数值应为其总宽度参数的一半。[dscore 的 DER 实现说明](https://github.com/nryant/dscore#metrics) · [pyannote.metrics 论文](https://github.com/pyannote/pyannote-metrics-paper/blob/master/paper.tex)
