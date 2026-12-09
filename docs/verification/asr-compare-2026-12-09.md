# Bubo ASR 对比

起始 UTC 时间 2026-12-09T07:16:39+00:00
整体状态 **partial**

峰值 RSS 单位为字节。RTF 为含词时间戳的推理耗时除以音频秒数，进程耗时另列。
词起点误差仅对有独立参考对齐的词计算，报告匹配数和平均绝对误差。

| 样本 | 语言 | 引擎 | 状态 | CER/WER | 音频秒 | 推理秒 | 进程秒 | RTF | 峰值 RSS | 字词起点平均误差 |
| --- | --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| sherpa-four-speakers-zh | zh | qwen3-asr-1.7b-mlx+forcedaligner-0.6b | ok | CER 0.8% | 56.861 | 63.170 | 107.750 | 1.111 | 870039552 | — |
| librispeech-1089-134686-0000 | en | qwen3-asr-1.7b-mlx+forcedaligner-0.6b | ok | WER 0.0% | 10.435 | 4.723 | 9.174 | 0.453 | 3509764096 | 22.308 ms (26/28) |
| fleurs-ja-dev-10411584430488337925 | ja | qwen3-asr-1.7b-mlx+forcedaligner-0.6b | ok | CER 0.0% | 12.120 | 3.236 | 10.227 | 0.267 | 3396780032 | — |
| sherpa-four-speakers-zh | zh | whisper-large-v3-turbo-coreml | failed | — | — | — | — | — | — | — |
| librispeech-1089-134686-0000 | en | whisper-large-v3-turbo-coreml | failed | — | — | — | — | — | — | — |
| fleurs-ja-dev-10411584430488337925 | ja | whisper-large-v3-turbo-coreml | failed | — | — | — | — | — | — | — |

## 执行详情

- host · ok
- qwen3-asr-1.7b-mlx+forcedaligner-0.6b · ok
- whisper-large-v3-turbo-coreml · ok
- sherpa-four-speakers-zh · ok
- librispeech-1089-134686-0000 · ok
- fleurs-ja-dev-10411584430488337925 · ok
- sherpa-four-speakers-zh / whisper-large-v3-turbo-coreml · 引擎推理：进程退出码 1
- librispeech-1089-134686-0000 / whisper-large-v3-turbo-coreml · 引擎推理：进程退出码 1
- fleurs-ja-dev-10411584430488337925 / whisper-large-v3-turbo-coreml · 引擎推理：进程退出码 1

## 纪要冒烟

- 状态 failed · 纪要冒烟：进程退出码 -9
