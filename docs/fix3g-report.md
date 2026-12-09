# FIX-3g 纪要断流诊断

## 实机证据

Li 于 2026-12-09 23:10 在 Mac 上运行 FIX-3f。应用调用 Homebrew 的 `/opt/homebrew/bin/codex` 0.173.0，使用文件 stdin、JSON 事件、输出 schema 和系统临时 cwd。提示词为 4017 字节，内含 424 个转录字符。没有代理变量或 `CODEX_HOME`，`HOME` 为 `/Users/litk`。命令没有传入 `-m`，当次模型名未记录。

| 参数组 | 结果 |
| --- | --- |
| RespectUserConfig | 约 41 秒内从重连 3/5 到 5/5，最后 `turn.failed`，断流错误附 request ID |
| RespectUserRules | CLI 报告从 WebSocket 降级到 HTTPS，随后报模型容量不足，进程等到 300 秒被终止 |
| Minimal | 只收到 `thread.started → turn.started`，此后 300 秒无事件，进程被终止 |

三组都未出现首个 `agent_message`。同机终端的 `codex exec` 成功，VM 上 npm 版 0.172.0 使用同一 ChatGPT 登录也多次成功。应用与终端是否选了同一模型、是否从同一个绝对路径启动、是否走相同的传输流程，仍需在 Li 的 Mac 上核对。

## 模型与传输层

- **已证实**，第二组同时出现了 CLI 的传输降级告警和模型容量错误。告警的先后顺序无法确定两者之间的因果关系。第一组的断流和第三组的静默也各有独立证据。
- **源码已证实**，0.173.0 的 `wire_api = "responses"` 并不指定传输方式。内置 `openai` 开启 WebSocket，provider 合并逻辑只允许覆盖其模型目录 URL。旧 `responses_websockets` 和 `responses_websockets_v2` 功能开关均已标记为移除。自定义 provider 使用 HTTPS 端点且已启用 WebSocket 时，应用可以对照 `-c model_providers.<provider>.supports_websockets=false`。默认 ChatGPT 登录路径使用静默检测和 CLI 告警观测。 [Provider 合并](https://github.com/openai/codex/blob/rust-v0.173.0/codex-rs/model-provider-info/src/lib.rs) · [WebSocket 选择](https://github.com/openai/codex/blob/rust-v0.173.0/codex-rs/core/src/client.rs) · [功能开关](https://github.com/openai/codex/blob/rust-v0.173.0/codex-rs/features/src/lib.rs) · [传输降级告警](https://github.com/openai/codex/blob/rust-v0.173.0/codex-rs/core/src/responses_retry.rs)
- 自动模式先使用用户配置中的模型和 provider，按配置档案和命令行的优先级记录名称。配置未指定模型时，JSON 启动事件没有模型字段，报告显示由 CLI 选择。普通模式从 CLI 启动摘要读取选中的模型，报告同时记录 CLI 明确发出的模型重路由。设置中指定模型后，所有调用使用该模型。 [Codex exec 的 JSON 事件](https://github.com/openai/codex/blob/rust-v0.173.0/codex-rs/exec/src/event_processor_with_jsonl_output.rs) · [普通输出的启动摘要](https://github.com/openai/codex/blob/rust-v0.173.0/codex-rs/exec/src/event_processor_with_human_output.rs)
- 自动模式看到 `at capacity` 或连续断流时，按 `gpt-6.2-sol → gpt-6.1-sol → gpt-6-luna` 尝试备选模型，跳过首选模型。候选来自 0.173.0 内置目录。应用在当前登录和 provider 下发送最多 10 秒的 OK 探针，成功才发送完整提示词。探针失败或被重路由会记录并跳过。实际通过完整校验的备选模型随纪要保存并显示，后续生成仍从用户首选模型开始。可用性、恢复效果和根因归属待 Mac 实测。 [0.173.0 模型目录](https://github.com/openai/codex/blob/rust-v0.173.0/codex-rs/models-manager/models.json)

## 自检顺序与预算

正常生成首组最多 120 秒。遇到容量、超时、CLI 执行或格式失败时直接进入自检，正式生成与自动自检共用最多 300 秒的总预算。设置可以缩短总预算。登录、额度和取消错误会结束重试。设置页手动自检只使用固定公开样本，独立总预算为 12 分钟。

1. 用原 argv 发送短提示词，保留实际输出 schema、事件模式、stdin 和 cwd。
2. 去掉 `--output-schema`，把相同 schema 内嵌在提示词。
3. 去掉 `--json`，从 `--output-last-message` 读取结果。
4. 容量不足或连续断流时，依次运行备选模型探针。
5. 自定义 provider 支持时，对照默认 WebSocket 与强制 HTTPS。
6. 改用位置参数传提示词。
7. 将 cwd 改为应用数据目录下独立的空子目录，输入和输出文件仍位于独立临时目录。

每组上限 65 秒，覆盖短探针和随后完整提示词的验证。候选只有在完整流程生成合法 JSON 且概要至少含一条核实过的引用时才采用。自动自检可以直接使用验证通过的纪要。通过测试的备选模型记录在纪要及报告中。

JSON 模式从 `turn.started` 起监控事件。连续 45 秒无新事件时终止进程组并切换。普通模式以 stdout 或 stderr 的新输出作为活动信号。报告包含每组耗时、可观测事件序列、末尾最多五条 CLI 错误、WebSocket→HTTPS 告警有无、模型/provider、二进制绝对路径及该二进制 `--version` 的结果。日志仅保留脱敏元数据。

## 验证与 Mac 对照

模拟 CLI 覆盖容量分类、挂起前提前识别容量错误、断流触发回退、探针失败跳过、自检顺序、静默终止和完整引用校验。Mac 包由 PR #13 的 `P2 desktop` 工作流上传为 `Bubo-Meeting-macOS`，输出文件是 `Bubo-Meeting-macOS.zip`。

在 Li 的 Mac 上，从 Finder 启动包，在终端执行 `which codex` 和 `codex --version`，与设置页或自检报告的绝对路径和版本对照。路径有差异时可在设置页输入终端路径。随后运行公开样本自检和此前失败的会议，确认实际生效模型、出现容量告警时的候选模型可用性，以及恢复组合和验证结果。模型容量、传输降级、输出模式和启动环境的相对影响仍待这个对照。
