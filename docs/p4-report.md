# P4 ASR 对比修复与定版准备

## Whisper 失败诊断

首轮在 macOS 27.2.1 的三条样本均显示退出码 1。验证包把 Whisper 放在 `/usr/bin/time -l` 下执行，非零退出时丢弃 stderr，并将 stdout 重定向到空设备。旧结果只保留了外层退出状态。这个诊断缺口可以确认，首轮退出的触发原因仍待目标机日志确认。 [首轮 JSON](verification/asr-compare-2026-12-09.json)

Linux 使用与包相同的 whisper.cpp v1.8.3（`2eeeba56`）和 `-nfa -dtw large.v3.turbo -ojf -of` 参数复核：

| 试验 | 观测 |
| --- | --- |
| 缺失权重路径 | 退出码 3，stderr 有 `failed to open` 与 `failed to initialize whisper context`。 |
| Turbo q5_0 权重、截取公开英文 3 秒、CPU | 退出码 0，生成含 DTW 的完整 JSON。推理 83.626 秒，峰值 RSS 1,077,878,784 字节。该实验只用于验证参数、模型初始化与输出。 |
| 人工注入 Whisper 退出码 1 | ASR 仍写 JSON，`reason` 带关键错误行，公开样本写双流尾部，自备样本写仅本机可见的诊断文件。 |

上游无 CoreML 回退构建在编码器加载失败时将空上下文返回给 CLI，按该源码路径预期退出码是 3。上游另有 M4 上 CoreML/ANE 推理失败记录，涉及不同的系统版本。macOS 27 上编译编码器的兼容性仍未复现。P4 验证包使用 Metal 以移除预编译编码器依赖，保留原 Turbo 权重和 DTW；应用默认引擎和模型沿用 FIX-2。macOS CI 冒烟采用同一调用函数，将公开 JFK 音频从 48 kHz 双声道转回 16 kHz 单声道，用校验过的 base 模型产出可识别文本、DTW 时间戳、推理耗时和 RSS。 [whisper.cpp 初始化](https://github.com/ggml-org/whisper.cpp/blob/v1.8.3/src/whisper.cpp) · [CLI 退出分支](https://github.com/ggml-org/whisper.cpp/blob/v1.8.3/examples/cli/cli.cpp) · [上游 CoreML/ANE 记录](https://github.com/ggml-org/whisper.cpp/issues/3702)

## Qwen3 中文速度

首轮 56.861 秒样本的 Qwen3 FP16 + ForcedAligner 总推理为 63.170 秒，RTF 1.111。达到 0.5 时两阶段合计须在 28.431 秒内，比首轮少约 55%。首轮只记录合计，无法从中判断哪一阶段更慢。P4 直接在对齐器入口计时，并在 MLX 同步后读表。ASR 时间为总推理减对齐，含分片、特征、识别及拼接开销。两档都在进程内复用已加载的识别和对齐模型。上游只对有识别文本且语言可用的分片进行对齐。

| 配置 | 适用场景 | 短中文 ASR / 对齐 | 短中文 CER / RTF | 600 秒 RTF / RSS / MLX |
| --- | --- | --- | --- | --- |
| 首轮 FP16 | 历史对照 | 未分计 | 0.8%（探索） / 1.111 | 未跑 |
| P4 精度优先，FP16 | 真实会议精度基线 | 待测 | 待测 | 待测 |
| P4 速度优先，1.7B 8-bit | 保留 ForcedAligner 时间戳，实测量化收益与 CER 代价 | 待测 | 待测 | 待测 |

8-bit 权重上游报告英语 LibriSpeech clean 的 WER 与其 FP16 基线同为 1.94%，可用来筛选候选档。该数字无法代入 Li 的真实中文或混合会议。P4 的 600 秒样本使用同一公开中文 WAV 拼接十份，音频生成、帧数和静音位置在 Linux 自检通过。长样本仍需测量两档 RTF 和峰值。当前有据可查的中文 RTF 仍为 1.111，实测下限、瓶颈和是否达到 0.5 留待 Mac 复测。应用侧 Qwen 接口和下载骨架在达到工单门槛后再引入。 [首轮报告](verification/asr-compare-2026-12-09.md) · [上游量化说明](https://pypi.org/project/mlx-qwen3-asr/0.4.4/)

## 纪要与定版

`--summary-smoke` 独立运行。它只发送公开英文参考稿的两个短片段，按段检查时限、进程组 RSS 与系统内存，失败记录写 `summary-smoke.json`。Linux 自检注入超时和 SIGKILL，核对 stderr、内存快照和原 ASR 文件。首轮 -9 的触发原因仍无证据，Li 的 ChatGPT 登录态和云端调用留待 Mac 实测。

自备录音可加入人工 RTTM 和词级标注。评测复用桌面分离/归属与 `tools/eval`，共享 DER 并逐引擎核对词归属和起点误差。真实中日英混合会议、长会内存、Metal 运行状态、纪要，以及 ADR-002 的最终锁定条件，都有对应复测入口和判定列。 [操作说明](../tools/verify/asr-compare/README.md) · [定版判定表](verification/asr-final-decision-template.md)

## 已验证

Linux 运行 `cargo test --locked --workspace --all-features`（30 项核心测试、5 项纪要测试通过）、ShellCheck、Linux 干跑、Python 自检及 actionlint。桌面原生分离引擎处理公开四人 WAV 后输出 10 个区间、3 个聚类。受控人工标注夹具验证了 DER 的匿名标签映射、漏词记错和词起点误差。Mac 侧以 CI 冒烟和 Li 目标机数据分别记录。
