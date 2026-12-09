# FIX-2 录音交互与 ASR 升级

## 改动清单

- 已合入 FIX-1（`b43f7f7`），交付包包括麦克风授权、输入诊断、系统设置入口和签名 entitlement 检查。
- 录音页固定显示当前发言人的编号、颜色、姓名和实时麦克风电平。数字键和点击发言人按钮使用同一切换逻辑，立即更新指示器、高亮按钮、触发脉冲并追加时间线。标记保存后显示短暂确认，时间线使用录音后端返回的时间戳。保存失败会撤回该条切换并显示错误。
- 新会议可直接使用 1、2、3 号发言人，首次使用空编号时创建一个可改名的参会者。0 清除发言人标记。窗口失焦时提示「点击窗口后可用数字键切换」，笔记等编辑控件仍可正常输入数字。
- 「设置 → ASR 模型」会保存本机选择。新启动的转录读取该选择。旧会议可用「重新处理」对现有音频重跑。更换模型时重新计算 ASR，符合条件的 VAD 与说话人分离缓存仍可复用。旧版 ASR 缓存归属 Whisper base。

## 模型和下载

| 选项 | 权重文件 | 下载体积 |
| --- | --- | ---: |
| Whisper large-v3-turbo（默认） | `ggml-large-v3-turbo-q5_0.bin` | 574,041,195 字节，约 547 MiB |
| Whisper base | `ggml-base.bin` | 147,951,465 字节，约 141 MiB |

所选模型在首次转录时按需下载到本地应用数据下的 `models/`。处理区显示下载百分比和尝试次数，网络或校验失败时自动重试，最多三次。仍失败时可点击「重试处理」。权重使用固定版本及 SHA‑256 校验，通过后才原子写入缓存，可在后续转录离线使用。升级保留已有 base 文件，设置可随时切回。 [官方 q5_0 权重及校验值](https://huggingface.co/ggerganov/whisper.cpp/blob/98aa99a0a9db05ae2342309f5096248665f7cba3/ggml-large-v3-turbo-q5_0.bin)

## Whisper 调用

- q5_0 由打包所固定的 whisper.cpp v1.8.3 加载。保留 CPU sidecar，显式设置 beam size 为 5，与该版本默认值一致。默认用 `--language auto` 逐段检测语言，转录表单也可锁定中文、日文或英文。 [whisper.cpp v1.8.3 CLI](https://github.com/ggml-org/whisper.cpp/blob/v1.8.3/examples/cli/cli.cpp)
- 沿用 Silero VAD 和每段最多 7 秒、相邻段重叠 300 ms 的切分。保持现有时间戳、跨段去重和说话人对齐策略。
- 保留仅在提供词表时传递 `--prompt` 的接口，桌面端此次照常使用空词表。固定提示可能使短片段偏向提示词，后续可用真实会议验证人名或术语提示的收益。

## 验证

- Linux 本地运行 `cargo test --locked --workspace --all-features`，通过。新增覆盖模型设置持久化、权重选择、下载流大小与 SHA‑256 校验、模型切换后的 ASR 缓存兼容。
- 前端 8 项测试和 `npm run build` 通过。覆盖按键和点击切换、指示器和时间线、失焦提示、录音电平及模型下载失败后的重试入口。
- macOS 应用打包、签名和 entitlement 校验见本分支的 Actions。 [macOS 构建记录](https://github.com/takko9ei/bubo-meeting/actions/workflows/build-macos.yml?query=branch%3Afix%2Frecording-feedback-and-asr)

## 待实机验证

- Li 复测 macOS 真机的数字键、切换动画、焦点提示和麦克风电平，以及真实中文会议的识别质量和转录耗时。
- Qwen3 对比仍待 ASR 验证包结果，本次不锁定主引擎。
