# Bubo Meeting 本机 ASR 对比

从 GitHub Actions 的 **Bubo-ASR-Compare-macOS** 下载产物并解压其中的 `bubo-asr-compare.zip`。将目录放到桌面，双击其中的 `bubo-asr-compare.command`。ZIP 保留可执行位，并包含 CI 构建的 arm64 CoreML Whisper CLI 和 Rust 纪要冒烟程序。验证需要 Apple Silicon、原生 arm64 Python 3.12 或以上、网络和约 15 GB 磁盘。首次下载约 10 GB。系统软件和全局 Python 环境无需安装依赖。

自备样本放在桌面的 `bubo-verify-results/asr-compare-input/`。每条用同一基名，语言后缀为 `.zh`、`.ja` 或 `.en`，例如 `meeting.zh.wav` 和 `meeting.zh.txt`。参考文本用 UTF-8。自备 WAV 仅在本机评测。脚本在末尾另行询问是否把**公开英文样本的转录文本**发送给使用 ChatGPT 登录的 Codex。启用术语表或两个引擎都没有可用的英文转录时，冒烟使用该公开样本的参考转录，报告写出来源。

取回 `asr-compare.json` 和 `asr-compare.md`。模型、缓存和 venv 在同目录的 `asr-compare-work/`，生成的原始识别结果只在运行时暂存。报告只写指标、固定的样本 ID、错误阶段/退出码及纪要结构和引用统计。

两个引擎读取同一份桌面应用术语表。首次保存设置前使用内置术语表。评测时 Whisper 通过 initial prompt 接收术语，Qwen3-ASR 通过 MLX 的 `context` 参数接收热词。报告记录术语数量。要用空词表评测，在 Bubo Meeting 设置中清空术语表并保存。

## 样本与出处

| 样本 | 参考文本与授权 |
| --- | --- |
| sherpa-onnx 官方四人中文 WAV | 仓库附候选参考稿，以独立的 SenseVoice 解码、P2 转录及原讲话文字交叉校订。上游公开下载，发布页未单独声明 WAV 许可。运行时直连上游下载，ZIP 不分发音频。 [sherpa-onnx 发布](https://github.com/k2-fsa/sherpa-onnx/releases/tag/speaker-segmentation-models) |
| LibriSpeech test-clean `1089-134686-0000` | CC BY 4.0，V. Panayotov 等。镜像仅把原 FLAC 转为 WAV，未裁剪。词对齐来自 Loren Lugosch 发布的 Montreal Forced Aligner 结果（CC BY 4.0），从 TextGrid 词层提取并转换为整数毫秒。 [原始语料](https://www.openslr.org/12) · [WAV 镜像及转码说明](https://huggingface.co/datasets/podscripter-project/test-fixtures) · [词对齐](https://zenodo.org/records/2619474) |
| Google FLEURS 日文 dev `10411584430488337925.wav` | CC BY 4.0，A. Conneau 等。参考为官方 dev.tsv 原文，脚本从日文 dev 包提取这一条并在评测前统一转码。 [Google FLEURS](https://huggingface.co/datasets/google/fleurs) |

## 指标

- 所有音频转为 16 kHz 单声道 PCM WAV，锁定样本语言。Qwen 使用原版 Qwen3-ASR-1.7B 和 Qwen3-ForcedAligner-0.6B 权重，由 Apache-2.0 的 `mlx-qwen3-asr` 0.4.4 推理；Whisper 使用未量化的 large-v3-turbo、whisper.cpp v1.8.3 和已编译 CoreML 编码器，DTW 产生 token 起点。CoreML 加载失败时记失败。 [MLX 包](https://pypi.org/project/mlx-qwen3-asr/0.4.4/) · [Whisper 权重及编码器](https://huggingface.co/ggerganov/whisper.cpp) · [whisper.cpp](https://github.com/ggml-org/whisper.cpp/tree/v1.8.3)
- CER/WER 使用 NFKC、大小写归一和去标点。中文保留简繁字差异，日文保留数字写法差异，英文保留词内撇号。每个引擎每条样本运行一次。RTF 计语音推理和词对齐，计时排除权重初始化、下载和脚本转码。进程墙钟和 `/usr/bin/time -l` 峰值 RSS 另报。RSS 是进程驻留内存，不能独立代表 GPU/ANE 使用的统一内存。
- 英文样本按最小编辑距离单调匹配词序列。仅统计有时间戳的同词起点绝对误差、均值、中位数、最大值以及覆盖率。Whisper 取组成一个词的第一个 BPE 片段的 DTW 起点。日文、中文和自备样本没有随包提供独立词对齐。

Linux 逻辑自检可运行 `./bubo-asr-compare.command --dry-run` 和 `python3 -B -m unittest discover -s .`。
