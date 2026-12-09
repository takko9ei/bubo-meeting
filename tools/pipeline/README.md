# P1 本地语音管线

Linux x86_64、CPU 环境下，用 FFmpeg 将输入统一为 16 kHz 单声道 WAV。sherpa-onnx 的 Silero VAD 选出语音片段，whisper.cpp 逐片转录。sherpa-onnx 对整段音频运行 pyannote segmentation-3.0 和 3D-Speaker ERes2Net，再将聚类区间交给 Rust 核心做词归属。Python 是原型入口，桌面集成按 ADR-003 使用官方 Rust crate。[sherpa-onnx 官方分离示例和模型链接](https://github.com/k2-fsa/sherpa-onnx/blob/master/python-api-examples/offline-speaker-diarization.py)

## 复现

在仓库根目录执行。需要 Rust 工具链及 C 编译器、Python 3.12、Git、cURL、tar、CMake、C++ 编译器和 FFmpeg。

```bash
python3 -m venv .venv
.venv/bin/python -m pip install -r tools/pipeline/requirements.txt
tools/pipeline/download_models.sh
cargo build --locked --example pipeline_core -j 2

mkdir -p .p1-work
git clone --depth 1 --branch v1.8.3 https://github.com/ggml-org/whisper.cpp.git .p1-work/whisper.cpp
cmake -S .p1-work/whisper.cpp -B .p1-work/whisper-build \
  -DCMAKE_BUILD_TYPE=Release -DWHISPER_BUILD_TESTS=OFF -DGGML_OPENMP=OFF
cmake --build .p1-work/whisper-build --target whisper-cli -j 2

.venv/bin/python tools/pipeline/run_pipeline.py tools/pipeline/samples/0-four-speakers-zh.wav \
  --whisper-cli .p1-work/whisper-build/bin/whisper-cli \
  --whisper-model tools/pipeline/models/ggml-base.bin --language zh --speakers 4 \
  -o tools/pipeline/output/four-speakers.json

.venv/bin/python tools/pipeline/run_pipeline.py tools/pipeline/samples/0-four-speakers-zh.wav \
  --whisper-cli .p1-work/whisper-build/bin/whisper-cli \
  --whisper-model tools/pipeline/models/ggml-base.bin --language zh --speakers 4 \
  --max-clip-seconds 7 -o tools/pipeline/output/four-speakers-7s.json

.venv/bin/python tools/pipeline/run_pipeline.py tools/pipeline/samples/jfk.wav \
  --whisper-cli .p1-work/whisper-build/bin/whisper-cli \
  --whisper-model tools/pipeline/models/ggml-base.bin --vad energy --speakers 1 \
  -o tools/pipeline/output/jfk.json
```

默认下载多语言 `base` 模型。可用 `WHISPER_MODEL=large-v3-turbo tools/pipeline/download_models.sh` 下载桌面备选模型，再通过 `--whisper-model` 指定它。模型、上游样本和完整输出均留在被 Git 忽略的目录。样本由 sherpa-onnx 发布及 whisper.cpp 仓库提供。[四人中文 WAV](https://github.com/k2-fsa/sherpa-onnx/releases/tag/speaker-segmentation-models) · [JFK WAV](https://github.com/ggml-org/whisper.cpp/blob/v1.8.3/samples/jfk.wav) · [Whisper GGML 权重](https://huggingface.co/ggerganov/whisper.cpp)

- `--vad auto` 优先使用 Silero，文件缺失时使用能量 VAD。指定 `--vad energy` 可显式使用 30 ms RMS 窗口、默认 −42 dBFS 阈值。区间最长 25 秒，可用 `--max-clip-seconds` 缩短。
- `--language auto` 逐 VAD 片段检测语言，指定 `zh`、`ja`、`en` 等代码可锁定。`--term` 可重复传入术语作为初始提示。
- `--speakers` 提供已知人数。省略后由 `--cluster-threshold` 控制自动聚类。查看其余参数可运行 `--help`。

## JSON 输出

`words` 的时间戳为原始音频上的整数毫秒。英文按词输出，中文和日文的无空格文字按字输出。时间戳精度为 `token_aligned`、`token_estimated`（对跨词 token 的时间做插值）或 `segment_estimated`（缺少可用 token 时间时按非空白字数分摊段时长）。ASR 的相邻重复段与低词元均值段用 `asr_flags` 标记。分离 API 未提供区间置信度，序列化为 `null`。词与多人的区间竞争或覆盖不足时，归属为 `uncertain`。

下列字段取自实跑的 `four-speakers.json`，仅摘录部分词和区间。

```json
{
  "schema_version": 1,
  "source": "0-four-speakers-zh.wav",
  "duration_ms": 56861,
  "words": [
    {"text": "這", "start_ms": 662, "end_ms": 862, "speaker": "speaker_00", "attribution": "auto", "timestamp_precision": "token_estimated"},
    {"text": "措", "start_ms": 1592, "end_ms": 1832, "speaker": "speaker_00", "attribution": "auto", "timestamp_precision": "token_aligned"},
    {"text": "频", "start_ms": 6782, "end_ms": 6992, "speaker": null, "attribution": "uncertain", "timestamp_precision": "token_aligned"}
  ],
  "diarization_intervals": [
    {"speaker_label": "speaker_00", "start_ms": 318, "end_ms": 6865, "confidence": null},
    {"speaker_label": "speaker_01", "start_ms": 7017, "end_ms": 10747, "confidence": null}
  ]
}
```

## Linux 实跑日志摘要

whisper.cpp v1.8.3、sherpa-onnx 2.0.3、Whisper `ggml-base.bin`、两线程 CPU。总耗时为脚本记录的处理时长，含音频归一化与归属。

| 输入 | 音频时长 | VAD 与 ASR 片段 | 转录单位 / 有归属 | 分离区间 / 聚类 | VAD / ASR / 分离 / 总耗时（秒） |
| --- | ---: | --- | ---: | ---: | ---: |
| `0-four-speakers-zh.wav` | 56.861 s | Silero，8 | 89 / 86 | 10 / 4 | 0.477 / 42.379 / 10.915 / 54.244 |
| `0-four-speakers-zh.wav`，7 秒片段上限 | 56.861 s | Silero，9 | 132 / 126 | 10 / 4 | 0.482 / 46.990 / 11.237 / 58.881 |
| `jfk.wav` | 11.000 s | 能量，1 | 22 / 18 | 4 / 1 | 0.010 / 18.735 / 2.773 / 22.095 |

四人样本默认切分的 10 个分离区间覆盖 4 个匿名聚类，产出的词落在其中 3 个聚类。单独对跨度 13.550 秒的 VAD 片段运行同一 whisper.cpp 配置，原始 CLI JSON 只返回一条 2.540 秒的转录段，丢词出现在识别阶段。将片段上限改为 7 秒后，4 个聚类均有对应的转录词，另外 6 个词保留为不确定。三次运行均配置了已知人数。完整验证状态见[原型报告](../../docs/prototype-p1-report.md)。
