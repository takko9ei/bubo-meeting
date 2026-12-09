# Bubo Meeting P1 核心原型报告

## 实现

- `bubo-core` 提供会议、参会者、词、段投影、人工标记、分离区间、笔记和结构化纪要。SQLite 使用 bundled SQLite，迁移由 `user_version` 管理。重跑转录或分离会在同一事务中重新投影词归属，保留人工标记。
- 归属按半开区间计算。每个候选说话人的覆盖至少达到词时长的 50%。两人同时覆盖词内同一时间或有两位候选都达到阈值时，保留不确定。词和任一人工标记重叠时只用人工区间判定，人工覆盖不足也保留不确定。
- 分片写入器接收 16 kHz、16 bit、单声道 PCM，每 5 秒同步并发布一个 WAV 文件，再原子替换清单。正常结束可发布短尾片。恢复从第 0 片迭代，校验 WAV 头和载荷长度，找到最后一片连续完整文件，并重建可恢复时长。清单落后时也能找到已发布的文件。
- 删除事务先在同一文件系统隔离会议目录，再让 SQLite 级联删除行。提交后清理音频和导出缓存。回滚后恢复原目录。启动时重试中断的清理或恢复。录音接入需在删除前停止该会议的写入。
- ASR 接口接收语言策略和术语。whisper.cpp 参考实现通过 CLI 解析 token 或段时间，输出词及精度等级。Python spike 复用同一 ASR 适配器和 Rust 对齐逻辑。
- 评测台提供 WER、CER、DER（漏检、误报、混淆）和人工标记词级归属准确率。参数及输入格式见[评测台说明](../tools/eval/README.md)。

## 构建与测试

Linux x86_64，CPU 模式，Rust/Cargo 1.100.1，Python 3.12.3。

| 命令 | 实际结果 |
| --- | --- |
| `cargo test --locked -j 2` | 15 个单元测试通过，0 失败，0 文档测试。覆盖归属边界和竞争、详细 JSON 和估时回退、半片崩溃模拟与旧清单、SQLite 重开和删除回滚/重试。 |
| `cargo build --locked --workspace --all-targets -j 2` | 通过，无 Cargo 编译警告。 |
| `cargo fmt --all -- --check` | 通过。 |
| `cargo clippy --locked --workspace --all-targets -j 2 -- -D warnings` | 通过。 |
| 三个评测脚本的 `--self-test` 和 `--help` | 全部通过。另用 RTTM 和 JSON 交叉输入跑通 DER，构造样例的漏检、误报、混淆各 500 ms，DER 为 37.5%。 |

## 管线实跑

使用 whisper.cpp v1.8.3 的多语言 `base`、sherpa-onnx 2.0.3、pyannote segmentation-3.0 和 3D-Speaker ERes2Net，每个推理引擎配置两个 CPU 线程。已知说话人数分别设为 4 和 1。输出含原音频毫秒时间轴、词归属、分离区间及运行用时。复现命令、日志摘要和原始 JSON 摘录见[管线说明](../tools/pipeline/README.md)。

| 样本 | 音频时长 | ASR 设置 | 词级输出 | 分离输出 | 管线耗时 |
| --- | ---: | --- | --- | --- | ---: |
| sherpa-onnx `0-four-speakers-zh.wav` | 56.861 s | Silero，锁定中文，25 秒上限，8 个片段 | 89 个单位，86 个有归属，涉及 3 个聚类 | 10 区间、4 个聚类 | 54.244 s |
| 同一四人样本 | 56.861 s | Silero，锁定中文，7 秒上限，9 个片段 | 132 个单位，126 个有归属，涉及 4 个聚类，6 个不确定 | 10 区间、4 个聚类 | 58.881 s |
| whisper.cpp `jfk.wav` | 11.000 s | 能量 VAD，自动语言，1 个片段 | 22 词，18 个有归属，4 个不确定 | 4 区间、1 个聚类 | 22.095 s |

四人样本的 7 秒上限运行有 89 个 `token_aligned`、43 个 `token_estimated` 单位。JFK 样本用官方讲话稿对应一句作参考，WER 为 0/22。该数字仅代表这段单人短句。[JFK 总统图书馆讲话稿](https://www.jfklibrary.org/sites/default/files/2018-06/Interpreting_JFKs_Inaugural_Address.pdf#page=10)

## 失败与未验证项

- 默认 25 秒上限下，whisper.cpp 对四人样本中一个 13.550 秒片段仅产出 2.540 秒的段文本。单独调用 CLI 复现了漏转，7 秒切分后四个匿名聚类均有词归属。短切分的总体收益还需要在正式会议集上测量。
- 首次解包 segmentation-3.0 时，tar 尝试恢复打包者的属主，环境拒绝了该操作。重试后模型可用。下载脚本现只流式提取模型内容，通过临时文件发布，无需恢复属主。
- 四人样本缺少本轮可用的逐词参考文本和人工时间标注，所以没有报告该样本 CER、DER、词边界误差或人工归属准确率。未知人数聚类、日文和真实会议混合语言、长时运行峰值内存均待验证。
- 恢复测试覆盖临时目录里的半写 WAV、清单滞后与删除中断。实机断电、长录音、设备切换及 macOS 权限待验证。
- Apple Silicon 上的 Qwen3-ASR / MLX / ForcedAligner、Whisper large-v3-turbo / CoreML、sherpa-onnx Rust 进程内性能以及 Codex CLI 纪要、引用校验与登录态均待后续工单验证。

## 下一步

1. 采集少量已授权、带逐词文本和说话人时间区间的中英日及混合会议，比较 CER、WER、DER、词边界误差和人工归属准确率。用已知与未知两种聚类设置记录结果。
2. 在 Apple Silicon 上通过 ADR-006 的本机验证通道复测两套 ASR 与 Rust 分离，记录耗时和峰值内存，再按 ADR-002 确定 ASR 主备。
3. 将 CPAL 接到写入接口，实测杀进程和设备切换。接入 Codex CLI 前补齐纪要分块、引用验证和待生成状态。
