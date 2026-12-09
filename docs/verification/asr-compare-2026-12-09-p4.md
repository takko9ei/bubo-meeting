# Bubo ASR 对比

起始 UTC 时间 2026-12-09T09:12:22+00:00
整体状态 **partial**

峰值 RSS 单位为字节。RTF 为含词时间戳的推理耗时除以音频秒数，进程耗时另列。
词起点误差仅对独立参考中匹配且有时间戳的词计算。DER 使用共享的桌面分离结果。

| 样本 | 语言 | 引擎 | 状态 | CER/WER | DER | 归属 | 音频秒 | ASR 秒 | 对齐秒 | 推理秒 | 进程秒 | RTF | 峰值 RSS | MLX 峰值 | 起点 MAE |
| --- | --- | --- | --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| sherpa-four-speakers-zh | zh | qwen3-asr-1.7b-mlx+forcedaligner-0.6b | ok | CER 0.8% | — | — | 56.861 | 5.018 | 0.823 | 5.841 | 25.734 | 0.103 | 2274394112 | 6306855126 | — |
| sherpa-four-speakers-zh-600s | zh | qwen3-asr-1.7b-mlx+forcedaligner-0.6b | ok | CER 0.8% | — | — | 600.000 | 50.042 | 8.769 | 58.812 | 63.457 | 0.098 | 4123623424 | 6368272832 | — |
| librispeech-1089-134686-0000 | en | qwen3-asr-1.7b-mlx+forcedaligner-0.6b | ok | WER 0.0% | — | — | 10.435 | 1.926 | 0.174 | 2.100 | 8.320 | 0.201 | 4068655104 | 6202645862 | 22.308 ms (26/28) |
| fleurs-ja-dev-10411584430488337925 | ja | qwen3-asr-1.7b-mlx+forcedaligner-0.6b | ok | CER 0.0% | — | — | 12.120 | 1.532 | 0.197 | 1.730 | 10.472 | 0.143 | 3770859520 | 6221668082 | — |
| sherpa-four-speakers-zh | zh | qwen3-asr-1.7b-8bit-mlx+forcedaligner-0.6b | ok | CER 0.8% | — | — | 56.861 | 3.480 | 0.819 | 4.298 | 7.043 | 0.076 | 3795173376 | 4434286548 | — |
| sherpa-four-speakers-zh-600s | zh | qwen3-asr-1.7b-8bit-mlx+forcedaligner-0.6b | ok | CER 0.8% | — | — | 600.000 | 34.832 | 8.730 | 43.563 | 46.108 | 0.073 | 3779248128 | 4494007266 | — |
| librispeech-1089-134686-0000 | en | qwen3-asr-1.7b-8bit-mlx+forcedaligner-0.6b | ok | WER 0.0% | — | — | 10.435 | 1.141 | 0.174 | 1.315 | 3.358 | 0.126 | 3995041792 | 4296303830 | 22.308 ms (26/28) |
| fleurs-ja-dev-10411584430488337925 | ja | qwen3-asr-1.7b-8bit-mlx+forcedaligner-0.6b | ok | CER 0.0% | — | — | 12.120 | 1.086 | 0.197 | 1.283 | 3.542 | 0.106 | 4183539712 | 4315326050 | — |
| sherpa-four-speakers-zh | zh | whisper-large-v3-turbo-metal | failed | — | — | — | — | — | — | — | — | — | 32768 | — | — |
| librispeech-1089-134686-0000 | en | whisper-large-v3-turbo-metal | failed | — | — | — | — | — | — | — | — | — | 32768 | — | — |
| fleurs-ja-dev-10411584430488337925 | ja | whisper-large-v3-turbo-metal | ok | CER 0.0% | — | — | 12.120 | — | — | 1.988 | 11.778 | 0.164 | 1831469056 | — | — |

## 执行详情

- host · ok
- glossary · ok
- qwen_mlx · ok
- qwen3-asr-1.7b-mlx+forcedaligner-0.6b · ok
- qwen3-asr-1.7b-8bit-mlx+forcedaligner-0.6b · ok
- whisper-large-v3-turbo-metal · ok
- sherpa-four-speakers-zh · ok
- sherpa-four-speakers-zh-600s · ok
- librispeech-1089-134686-0000 · ok
- fleurs-ja-dev-10411584430488337925 · ok
- sherpa-four-speakers-zh / qwen3-asr-1.7b-mlx+forcedaligner-0.6b · 耗时较多 ASR · 对齐占 14.1% · 识别阶段 RTF 0.088 · 达到 RTF ≤ 0.5
- sherpa-four-speakers-zh-600s / qwen3-asr-1.7b-mlx+forcedaligner-0.6b · 耗时较多 ASR · 对齐占 14.9% · 识别阶段 RTF 0.083 · 达到 RTF ≤ 0.5
- sherpa-four-speakers-zh / qwen3-asr-1.7b-8bit-mlx+forcedaligner-0.6b · 耗时较多 ASR · 对齐占 19.0% · 识别阶段 RTF 0.061 · 达到 RTF ≤ 0.5
- sherpa-four-speakers-zh-600s / qwen3-asr-1.7b-8bit-mlx+forcedaligner-0.6b · 耗时较多 ASR · 对齐占 20.0% · 识别阶段 RTF 0.058 · 达到 RTF ≤ 0.5
- sherpa-four-speakers-zh / whisper-large-v3-turbo-metal · Whisper 推理：进程退出码 -9（SIGKILL）
- librispeech-1089-134686-0000 / whisper-large-v3-turbo-metal · Whisper 推理：进程退出码 -9（SIGKILL）
