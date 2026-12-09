# Bubo Meeting P2 实现与验证

## 实现

- Tauri 2、React、TypeScript、Vite 桌面骨架。主窗口用三栏展示会议、按说话人分段的转录稿、手动笔记和参会者。支持 WAV 导入、中文界面、段落改派、匿名说话人映射及合并、参会者改名和 Markdown、TXT、JSON 导出。文件导入和导出使用原生对话框。
- 应用数据目录由 Tauri 的 `app_local_data_dir` 提供。核心管理 SQLite、会议目录、分片与清单、模型缓存和工作区锁。删除会议级联清掉本地音频与派生数据。用户选择位置保存的导出文件由用户管理。
- CPAL 枚举输入，录音状态为 `idle`、`recording`、`paused`、`finalizing`。采集线程把输入转换为 16 kHz 单声道 PCM，录音线程以 5 秒为单位发布 WAV 分片。设备中断或格式变化时结束当前录音并发送错误事件。电平以 50 ms 音频窗口计算。应用内数字键 1–9 切换参会者，0 清除人工标记，让该区间按自动分离结果归属。
- 会后手动启动后台处理。Silero VAD 检测语音，ASR 段长最多 7 秒，长段切分共享 300 ms，相邻段按文本与时间戳去重。whisper.cpp 子进程转录，sherpa-onnx Rust crate 在本机进程内分离说话人。Rust 对齐词归属并在事务中写入 SQLite。取消或失败后保留录音、原有转录和已完成阶段的检查点，同参数重试可复用。重新分离产生新聚类时需重新映射匿名说话人，参会者名单和人工改派可随重跑保留。
- macOS 构建包含双语麦克风权限文案、ad-hoc 签名及 whisper.cpp v1.8.3 sidecar。P2 使用 CPU 多语言 Whisper `base`，与 P1 的 CPU 样本结果可对照。Qwen3-ASR 预留引擎接口，纪要按钮注明 P3 与 Codex 云端处理的范围。 [Tauri sidecar 文档](https://v2.tauri.app/develop/sidecar/)

## 模型来源

首次使用时下载到应用数据目录的 `models/`。下载与缓存读取均校验 SHA-256，失败最多尝试三次。分离模型压缩包和包内模型分别校验。模型文件留在本机缓存中。哈希、字节上限和 URL 定义见 [models.rs](../crates/bubo-core/src/models.rs)。

| 模型 | 来源 |
| --- | --- |
| Silero VAD | [sherpa-onnx 模型发布](https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/silero_vad.onnx) |
| Whisper 多语言 base | [whisper.cpp 固定版本权重](https://huggingface.co/ggerganov/whisper.cpp/resolve/5359861c739e955e79d9a303bcbc70fb988958b1/ggml-base.bin) |
| pyannote segmentation-3.0 | [sherpa-onnx 分离模型发布](https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-segmentation-models/sherpa-onnx-pyannote-segmentation-3-0.tar.bz2) |
| 3D-Speaker ERes2Net | [sherpa-onnx 嵌入模型发布](https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-recongition-models/3dspeaker_speech_eres2net_base_sv_zh-cn_3dspeaker_16k.onnx) |

## Linux 实测

Linux x86_64，无 GPU，Rust 1.100.1、Node 24.22.1、npm 10.9.4。原先的 npm 安装报 `edgesOut`，断点中的重试已用 Vitest `~3.2.0` 成功安装。续跑复核 `npm ci` 干净安装通过。

| 验证 | 实际结果 |
| --- | --- |
| `cargo check --locked -p bubo-core` | 通过。 |
| `cargo check --locked -p bubo-desktop -j 1` | 通过。Linux 装入 GTK 3.24.41、WebKitGTK 2.52.6 及 Tauri 的系统依赖后复核桌面 crate。 |
| `cargo test --locked -j 2` | 22 个默认特性测试通过。 |
| `BUBO_EXPECT_NO_AUDIO=1 cargo test --locked -p bubo-core --all-features -j 2` | 23 个测试通过，包括无设备枚举、假音频录音状态机、立体声 WAV 重采样、去重、进度、会后修正重跑和导出。 |
| `npm --prefix apps/desktop test` | 3 个冒烟测试通过，覆盖隐私提示、数字键标注、转录进度、段落改派和 Markdown 导出入口。 |
| `npm --prefix apps/desktop run build` | TypeScript 检查与 Vite 生产构建通过。 |
| `actionlint .github/workflows/build-macos.yml` | 通过。 |
| GitHub Actions Linux CI | 核心检查、全特性测试、前端冒烟和生产构建通过。 [Linux CI 日志](https://github.com/takko9ei/bubo-meeting/actions/runs/48242147802/job/148091661634) |
| 四人中文 WAV 命令行端到端 | 从空模型缓存首次下载并校验 4 个模型。12 个音频分片共 56,860 ms。Silero 输出 9 个 ASR 段，最长 6.925 秒，跨段重叠 300 ms。SQLite 保存 132 个转录单位，其中 126 个有归属、6 个不确定，以及覆盖 4 位匿名说话人的 10 个分离区间。数据库完整性检查为 `ok`，外键检查无记录，Markdown 导出 1,026 字节。 |

四人中文样本使用已知人数 4、锁定中文。导出的 Markdown 包含时间戳、匿名说话人和不确定标记。[上游四人 WAV](https://github.com/k2-fsa/sherpa-onnx/releases/tag/speaker-segmentation-models)

## macOS 构建

GitHub Actions 在 `macos-latest` 上完成了 arm64 `.app` 构建。runner 验证了 ad-hoc 签名、内置 `whisper-cli --help` 和双语麦克风权限。下载后复核 ZIP 完整，应用及 sidecar 均为 arm64 Mach-O，Info.plist 标注最低 macOS 13.0。[macOS 构建日志](https://github.com/takko9ei/bubo-meeting/actions/runs/48242147802/job/148091661004) · [Bubo-Meeting-macOS 产物](https://github.com/takko9ei/bubo-meeting/actions/runs/48242147802/artifacts/16255456908)

首轮 runner 的 `sha256sum` 与 GNU 参数不兼容。下载脚本改用 macOS 的 `shasum -a 256` 后通过校验及打包。[首次 Actions](https://github.com/takko9ei/bubo-meeting/actions/runs/48241950160)

## 复现 WAV 全链路

在仓库根目录运行。需 Rust、Git、CMake、C/C++ 编译器、curl 和 tar。首次运行下载约 196 MB 的语音模型，另需约 24 MB 的 Linux sherpa-onnx 编译库。

```bash
export PATH="$HOME/.cargo/bin:$PATH"
mkdir -p .p2-work
native_dir=$(tools/pipeline/fetch-native.sh .p2-work/native)
export SHERPA_ONNX_LIB_DIR="$native_dir"

git clone --depth 1 --branch v1.8.3 https://github.com/ggml-org/whisper.cpp.git .p2-work/whisper.cpp
cmake -S .p2-work/whisper.cpp -B .p2-work/whisper-build \
  -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF -DWHISPER_BUILD_TESTS=OFF -DGGML_OPENMP=OFF
cmake --build .p2-work/whisper-build --target whisper-cli -j 2
export BUBO_WHISPER_CLI="$PWD/.p2-work/whisper-build/bin/whisper-cli"

curl --fail --location --retry 3 \
  https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-segmentation-models/0-four-speakers-zh.wav \
  -o .p2-work/0-four-speakers-zh.wav
cargo run --locked -p bubo-core --features speech --example import_wav -- \
  .p2-work/0-four-speakers-zh.wav .p2-work/e2e-app .p2-work/four-speakers.md zh 4
```

## 已知限制与待验证项

- sherpa-onnx 的整段分离调用无法中途打断。分离期间点取消会在当前调用返回后结束任务，SQLite 保留此前的结果。长会议的峰值内存与所需时间待测。 [sherpa-onnx 上游跟踪](https://github.com/k2-fsa/sherpa-onnx/issues/4269)
- 仍需在 macOS 实机验证麦克风权限、录音设备变更、长录音、暂停和恢复，以及应用内原生文件对话框。中文四人短样本用于功能验证，日文、真实混合语言及识别准确率待测。
- Linux 的 WAV 功能验收通过无界面的 Rust 示例复用桌面导入、离线处理和导出入口。原生麦克风和文件对话框仍需通过桌面界面验证。
