# Bubo Meeting 本机 ASR 对比

在 GitHub Actions 下载 **Bubo-ASR-Compare-macOS**，解压其中的 `bubo-asr-compare.zip`，双击 `bubo-asr-compare.command`。验证需要 Apple Silicon、原生 arm64 Python 3.12 或以上、网络和约 15 GB 可用磁盘。包内带 whisper.cpp Metal CLI、原生分离评测和纪要冒烟程序。模型只在第一次运行所选配置时下载，Python 依赖安装到验证目录的 venv。

```bash
./bubo-asr-compare.command                                   # 公开中英日样本，FP16 + Whisper
./bubo-asr-compare.command --qwen-profile both --long-zh --warmup
./bubo-asr-compare.command --meeting-only --qwen-profile both --warmup
./bubo-asr-compare.command --summary-smoke                   # 明确授权发送公开英文参考给 Codex
```

- `--qwen-profile both` 同音频对照原版 1.7B FP16 与 1.7B 8-bit。两档使用同一个 FP16 ForcedAligner。可用 `quality` 或 `speed` 单跑。
- `--long-zh` 追加十份四人中文音频，每份补静音至一分钟，专测两档 Qwen 的 600 秒 RTF 和内存。3.139 秒 × 10 的填充静音计入分母。
- `--warmup` 对每次 Qwen 进程先用前五秒完成一次识别和对齐，预热单列。复现首轮的计时方式时省略该选项。
- `--summary-smoke` 只读随包公开英文参考，将两个短片段逐个交给 Codex，结果写 `summary-smoke.json`。每段限时 180 秒，开始前检查系统可用内存，运行中每两秒检查内存状态和进程组 RSS。超过 1 GiB RSS、macOS 系统可用内存低于 5% 或 Linux 可用内存低于 512 MiB 时终止。失败行含 stderr 尾部和告警前后的系统内存快照。使用本机 ChatGPT 登录态。

两个引擎读取同一份桌面应用术语表。首次保存设置前使用内置术语表。评测时 Whisper 通过 initial prompt 接收术语，Qwen3-ASR 通过 MLX 的 `context` 参数接收热词。报告记录术语数量。要用空词表评测，在 Bubo Meeting 设置中清空术语表并保存。

默认输出目录为桌面的 `bubo-verify-results/`。取回 `asr-compare.json` 与 `asr-compare.md`。公开样本失败会附子进程 stdout/stderr 尾部，可能出现本机路径和公开转录文字。自备音频失败的原始错误尾部在仅本机留存的 `asr-compare-local-diagnostics.json`，后一次 ASR 运行会覆盖或清除它。真实录音、参考稿与引擎原始输出均在本机处理。缓存位于 `asr-compare-work/`。

## 人工参考稿

将 WAV、UTF-8 参考稿和可选标注放到 `~/Desktop/bubo-verify-results/asr-compare-input/`。文件使用相同基名和语言后缀，例如 `meeting.zh.wav`、`meeting.zh.txt`。也支持 `.en`、`.ja` 和 `.mixed`。混合语言启用引擎自检语言，整体用 CER；专项测试片段另存为单语言或混合 WAV。输出用排序后的 `private-001` 编号，供 Li 与本地文件对应。

| 文件 | 标注方法 |
| --- | --- |
| `meeting.zh.txt` | 按录音顺序逐字转写，保留口误、重复和术语，按实际听到的文字记录。重叠处能辨认的两人按起点排序，约定同起点的排序。留空静音，参考稿正文避免加入说话人名、时间码或编辑说明。 |
| `meeting.zh.rttm` | 标出同一录音、同一通道上的发言区间。秒数从 WAV 开始，时间字段为起点和时长。重叠发言分别记两条。保持匿名标签一致，例如 `spk_A`。|
| `meeting.zh.words.json` | 从源 WAV 按开口顺序复核词时间轴。起点和终点均为整数毫秒。中文、日文和混合按字，英文按词。 `speaker` 用 RTTM 同一匿名标签；拿不准时用 `null`。词的起止应覆盖实际发音，处于 WAV 时长内。 |

```text
SPEAKER meeting 1 0.420 1.180 <NA> <NA> spk_A <NA> <NA>
SPEAKER meeting 1 1.240 0.750 <NA> <NA> spk_B <NA> <NA>
```

```json
{
  "words": [
    {"text": "好", "start_ms": 420, "end_ms": 690, "speaker": "spk_A"}
  ]
}
```

RTTM 触发桌面的 sherpa-onnx 分离引擎，同一音频的 DER 在两种 ASR 引擎之间共享，计算使用 [tools/eval/der.py](../../eval/der.py) 默认每边 250 ms 的容差并统计重叠。词时间轴可单独用于起点误差。两份标注齐全时，复用桌面按时间重叠归属、用 DER 的匿名标签映射，再在规范化文本的同词上对齐。人工明确归属但 ASR 漏词、替词或无法投影说话人的单位均记错。JSON 另列文本匹配覆盖率。替换 TXT 或标注后重跑相同命令即可。

## 指标与样本

- 音频统一为 16 kHz 单声道 PCM WAV。Qwen 使用 `mlx-qwen3-asr` 0.4.4，内部顺序处理约 30 秒的低能量边界分片，有文本时才运行对齐器。分开记录 ASR（含 mel、编码、解码和分片拼接）、ForcedAligner 和两者 RTF。长样本限制 MLX 的可复用空闲缓存为 512 MiB。模型加载、转码、下载和可选预热单列或排除在推理 RTF 外。进程峰值 RSS 与 MLX 活跃分配峰值分别报告，不能相加当作总统一内存。 [MLX 发布](https://pypi.org/project/mlx-qwen3-asr/0.4.4/) · [8-bit 权重](https://huggingface.co/moona3k/mlx-qwen3-asr-1.7b-8bit/tree/22c8abe6a6772122dda5905967d7496d1d3e8dd2)
- Whisper 使用未量化的 large-v3-turbo 和 whisper.cpp v1.8.3，启用 Metal，使用 DTW 词起点。若日志未确认 Metal，结果行带警告。人工归属沿用桌面 Whisper 解析器提供的词区间。 [模型权重](https://huggingface.co/ggerganov/whisper.cpp/tree/5359861c739e955e79d9a303bcbc70fb988958b1) · [whisper.cpp](https://github.com/ggml-org/whisper.cpp/tree/v1.8.3)
- CER/WER 用 NFKC、大小写归一和去标点。起点误差报告同词且有时间戳的覆盖数、均值、中位数和最大值。英文 Whisper 用首个 BPE 片段的 DTW 起点，中文或日文 token 跨字时不为缺少 DTW 点的字捏造时间。

| 公开样本 | 参考文本与授权 |
| --- | --- |
| sherpa-onnx 四人中文 WAV | 探索性参考稿，以独立 SenseVoice、P2 转录和原讲话文字交叉校订。上游未单独声明 WAV 许可，运行时从上游下载。 [发布](https://github.com/k2-fsa/sherpa-onnx/releases/tag/speaker-segmentation-models) |
| LibriSpeech test-clean `1089-134686-0000` | CC BY 4.0，V. Panayotov 等。WAV 由原 FLAC 转码。词时间轴来自 Loren Lugosch 发布的 Montreal Forced Aligner 结果。 [原始语料](https://www.openslr.org/12) · [WAV 镜像](https://huggingface.co/datasets/podscripter-project/test-fixtures) · [词对齐](https://zenodo.org/records/2619474) |
| Google FLEURS 日文 dev `10411584430488337925.wav` | CC BY 4.0，A. Conneau 等。参考为官方 dev.tsv 文本。 [Google FLEURS](https://huggingface.co/datasets/google/fleurs) |

Linux 逻辑自检可运行 `./bubo-asr-compare.command --dry-run` 和 `python3 -B -m unittest discover -s .`。
