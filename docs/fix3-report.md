# FIX-3 纪要诊断、中文标点和术语表

## 纪要失败诊断

- FIX-2 只扩充了几项 PATH。Finder 环境下，安装在自定义 npm 前缀或仅由登录 shell 加入 PATH 的 Codex 仍可能找不到。用 `/usr/bin:/bin` 模拟 GUI 的 PATH，分别验证了 `~/.local/bin`、自定义 npm 全局目录和登录 shell 回退。三种安装方式都成功执行了正式版 Codex CLI 0.173.0 的预检。无 CLI 的对照返回安装指引。
- Li 截图中的旧版提示来自通用执行错误。二进制直接缺失在旧版已有专用提示。截图缺少退出状态和 stderr，具体根因仍待 Li 的新版日志确认。
- 用正式版 0.173.0 验证了旧调用和新版 `exec` 参数都能解析，并进入 stdin 输入检查。新版通过 `-c approval_policy="never"` 禁止审批请求，保留 `--sandbox read-only`，由 `--output-schema` 和 `--output-last-message` 指定结构化输出。实际 CLI 在未登录时还会把部分错误放在 JSON 事件中，程序现在也读取这些事件。 [Codex CLI 0.173.0](https://github.com/openai/codex/releases/tag/rust-v0.173.0)
- 设置可指定 Codex 路径并显示实际路径、版本和登录状态。每次生成或重试前先执行 `--version` 和 `login status`。失败后可在纪要区展开「查看错误详情」。应用数据目录的 `codex.log` 记录脱敏命令、退出状态、stderr 尾部及 Codex 错误事件。诊断详情留在本机及当前会议界面。

## 中文样本对照

锁定中文时，Whisper 可使用带中文逗号和句号的示例提示。自动识别模式根据实际识别语言启用后处理。后处理默认开启，使用相邻词间超过 600 ms 的停顿和句尾语气词补句读，保留已有标点。两个开关可独立调整。

| 条件 | 样本和结果 |
| --- | --- |
| Whisper base 原始输出 | sherpa-onnx SenseVoice 中文公开样本，无提示输出「開放時間早上9點,墜下5點」 |
| 仅开启 Whisper 示例提示 | 同一音频和模型输出「开放时间早上九点,顺于下午五点。」。句号恢复，措辞也有变化 |
| 同一份识别结果仅开启后处理 | sherpa-onnx 四人中文样本前 11.5 秒，锁定中文并保留预置术语，Whisper 示例提示关闭。标点从 0 处增至 2 处，例如「非常累的时候会站在」变成「非常累的时候。会站在」。43 个转录单位的起止时间、时间戳精度和发言人归属逐项相同 |

短样本验证了标点增加及时间戳回归，长停顿有时会切在一个连续语义单位内。样本不含 Li 的研究缩略词，无法据此评估术语命中率。 [中文短样本出处](https://github.com/k2-fsa/sherpa-onnx/releases/tag/asr-models) · [四人中文样本出处](https://github.com/k2-fsa/sherpa-onnx/releases/tag/speaker-segmentation-models)

## 术语表与验证

- 设置预置 SSQ、ROS、HRV、SRT、MR、VR、Quest、恢复性、晕动症、聚散调节冲突和深度图。Whisper 将术语用作 initial prompt。现有的 Apple Silicon ASR 对比包将同一术语表注入 Qwen3-ASR 的 `context`。桌面端的 Whisper 与术语表快照一同保存转录，会议 JSON 导出的 `glossary` 使用该快照。 [mlx-qwen3-asr 0.4.4](https://pypi.org/project/mlx-qwen3-asr/0.4.4/)
- Rust 测试覆盖 fake-codex 缺失、未登录、超时和 schema 失败，以及日志脱敏、标点时间戳和归属回归、术语快照导出。macOS 工作流保留应用签名和麦克风 `com.apple.security.device.audio-input` entitlement 检查。 [macOS 工作流](https://github.com/takko9ei/bubo-meeting/actions/workflows/build-macos.yml?query=branch%3Afix%2Fsummary-diagnostics-and-punct)
- 待 Li 在 Mac 上从 Finder 启动签名包，确认设置所示路径和版本，并使用实际 ChatGPT 登录态生成纪要。随后用真实中文会议复核默认 turbo 的标点和 SSQ、ROS、SRT、HRV 的命中率。Qwen3 热词已接线，Apple Silicon 上的推理效果待复测。
