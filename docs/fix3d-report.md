# FIX-3d 纪要超时诊断

Li 在 macOS 上实测的 FIX-3b 调用运行到 300 秒后被 SIGKILL，stderr 为空。stdin 已由文件送到 EOF，stdout 和 stderr 写入临时文件，超时清理进程组正常。目前没有来自 Li Mac 的网络错误事件或参数对照结果，实际超时根因待验证。

## 根因判定方法

1. 在 Li 日常使用 Codex 的 Terminal 中运行 `bubo-codex-setup.command`，记录 Codex 版本、`代理变量已注入`、每组结果和通过的参数组。脚本仅用公开英文样本，每组的超时为 300 秒。
2. 从 Finder 打开同一构建，在设置中重新检查 Codex，核对实际路径、版本和纪要参数组来源。在获准的测试会议上重试，记录耗时、退出码、`stdout 错误事件尾部` 和 `stdout 尾部脱敏摘要`。只有代理存在标记时，仍需确认代理可达以及 `NO_PROXY` 是否使该请求绕过代理。
3. 用同一 CLI 版本、账号、公开样本和默认参数做代理有无对照。无代理重现超时且有代理时成功，可将缺少代理判定为该环境下的诱因。若两次均失败，优先结合错误事件判断网络、登录、模型或 schema 问题。如果保持代理环境不变、只改变第一组参数就恢复，进一步对照用户配置中的模型和推理强度。后续组累计移除多个配置，单次成功不足以确认某一个 flag 或默认推理强度就是根因。

stdout 错误事件尾部最多显示五条 `error`、`turn.failed` 或错误类型的 `item.completed`，即使这些事件早于最后五行也能保留。最后五行只显示已知事件类型和归纳后的错误消息。未识别的行用占位符表示，纪要正文、转录、主机地址、令牌及代理值不会进入这两段摘要。脱敏结果沿用本地会议错误详情的存储和显示路径，两段摘要均不写入 `bubo-codex.log`，也不进入导出。

## 环境捕获

- 应用从登录 shell `-lc` 捕获 `PATH`，以及 `HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY`、`NO_PROXY`、`http_proxy`、`https_proxy`、`all_proxy`、`no_proxy`。存在的空值也会保留。仅在交互式终端里导出的变量可通过终端运行桥接脚本捕获。
- 桥接脚本使用当前终端环境。找不到可执行的 Codex 时，使用与应用相同的登录 shell 采集脚本。`--version`、`login status`、纪要分段和合并调用均使用解析后的 PATH 和代理变量。`OPENAI_API_KEY`、`CODEX_API_KEY`、`OPENAI_BASE_URL` 仍从子进程环境移除。
- `codex-runtime.json` 和 `codex-bridge.json` 原子写入，文件权限为 `0600`。旧版仅包含 PATH 的缓存会重新采集，旧桥接配置仍可读取。日志对代理只记录 `代理变量已注入：是/否`。

## 参数逐组排除

应用与桥接脚本共用 `crates/bubo-core/src/codex/summary-args.json`。桥接脚本与应用用同名 `schema.json`、`input.txt` 和 `answer.json`，再通过 stdin 发送公开样本。从默认组开始，失败后按下表累计移除参数，第一组通过退出码、纪要格式和概要引用检查后停止。

| 参数组 | 本轮移除 |
| --- | --- |
| `default` | 使用全部默认参数 |
| `user_config` | `--ignore-user-config` |
| `default_sandbox` | `--sandbox read-only` |
| `default_provider` | `-c model_provider="openai"` |

脚本将成功组写入 `summary_profile`。所有组失败或登录未通过时，该字段为 `null`，应用继续使用默认组。自动模式优先使用通过桥接冒烟的可执行文件及环境。手动指定的可执行文件优先于桥接路径，若指向同一 Codex 文件则可使用已验证参数组。设置页只读显示当前组和来源。`--ignore-rules`、`approval_policy="never"`、`features.shell_tool=false` 和 `web_search="disabled"` 在各组中保留。

## 验证状态

- Linux 上的 Rust 测试覆盖代理缺失时超时、代理注入后成功、旧运行时缓存行为、参数切换以及超时和非零退出时的脱敏错误详情。前端测试覆盖错误详情和设置页来源。
- GitHub Actions 的 macOS 打包任务对应用包内桥接脚本运行 fake Codex，检查完整参数、逐组排除、stdin、代理捕获和桥接文件权限。运行结果见 PR 的 Checks。
- 待 Li Mac 实测 Finder 和 Terminal 之间的代理差异、真实 Codex 的参数对照，以及原会议的 300 秒超时是否复现。fake Codex 验证注入与诊断机制，无法确认真实网络、账号、模型或推理强度在原故障中的作用。
