# FIX-3b Codex 开箱即用

## 探测与调用

启用纪要会在后台检查 Codex。首次启动且纪要已启用时也会自动检查。设置页打开、保存设置或点「重新检查」时会重新探测。

1. 手动路径优先，支持绝对路径和 `~/`。手动路径失效时，设置会显示该路径不可用。
2. 自动探测先运行 `/bin/zsh -lc`，在同一次调用中获取 `command -v codex` 和 PATH，限时 5 秒。随后检查 `~/.local/bin`、`/opt/homebrew/bin`、`/usr/local/bin`、npm prefix 的 `bin`、`~/.npm-global/bin`、`~/.codex/bin`、`~/.codex` 和 `~/.volta/bin`，最后检查应用和系统 PATH。
3. 自动探测未找到可执行文件或版本自检失败时采用有效的 `codex-bridge.json`。应用启动时发现桥接文件会重新检查，自动探测成功时优先选用自动配置。找到 Codex 后如果只是未登录，设置页会直接提示 `codex login`。
4. Bubo 用 `codex --version` 验证 CLI，再原子保存绝对路径、执行 PATH、版本和来源到 `codex-runtime.json`。后续生成直接加载有效配置，用相同环境快速检查版本和 `codex login status`。两项检查各限 5 秒，失败时直接将分类原因写入会议的纪要状态。只有用户已确认云端推理且预检通过时才发送转录资料。

macOS 上的配置和日志在 `~/Library/Application Support/com.takko9ei.bubo-meeting/`。

## 与 jp-es-assistant 的对应

参考 jp-es-assistant `b9f6efa` 的 `native-host/install-macos.sh` 和 `native-host/host.cjs`。安装器记录终端 PATH 来补足 Finder 环境。Bubo 的主流程自动捕获登录 shell PATH，兜底脚本则捕获终端的 PATH 并写入桥接 JSON。终端中可以运行 `tools/setup/bubo-codex-setup.command`，也可双击应用包 `Contents/Resources/codex-setup` 下的同名脚本。脚本用应用相同的提示词、输出 schema 和 Codex 执行参数发送一段公开英文样本，并检查返回 JSON 和概要引用。

登录分类沿用 jp-es 的 `not logged in`、`missing API key` 和 `codex login` 提示。纪要支持 `CODEX_UNAVAILABLE`、`NOT_LOGGED_IN`、`TIMEOUT`、`SCHEMA_INVALID`、`OUTPUT_TOO_LARGE`、`NONZERO_EXIT`，并保留原有的额度和输入提示。纪要文件沿用 12 KiB 上限，CLI 的 stdout 和 stderr 各限 4 MiB。

`bubo-codex.log` 只保存时间、阶段、分类、退出码、版本和白名单映射后的 ERROR/WARN。纪要区「查看错误详情」显示本次失败分类和失败时的日志尾部。任意 CLI 文本、命令行、转录、笔记和纪要均不写入此日志。

## 验证

- Linux `cargo test --locked` 覆盖探测顺序、缓存复用、桥接优先级、未登录、缺失、超时、schema 错误、输出上限和脱敏日志。
- macOS CI 运行核心测试、签名应用包构建，以及使用 fake-codex 执行包内脚本并检查桥接配置。
- 待 Li 在 Mac 上从 Finder 启动签名应用，验证当前 Codex 安装与 ChatGPT 登录状态，生成真实纪要，并在需要时双击桥接脚本验证真实云端冒烟。
