# FIX-3e 应用内自动探测 Codex 连接

Li 的 Mac 上，同一台机器的终端 `codex exec` 很快返回。应用通过版本和登录预检，记录显示未注入代理变量，约 62 秒后报告响应流断开。当前怀疑旧版调用中的 `--ignore-user-config` 或 `model_provider="openai"` 影响了实际连接。具体原因仍需在 Li 的 Mac 上验证。

## 根因判定方法

1. 从 Finder 启动新版，使用发生过断流的同一份转录稿生成纪要。对照设置页中的 Codex 路径、版本、参数组及来源。如果出现「正在尝试备用连接方式」，记下组号和最终结果。
2. 如果失败，展开「查看错误详情」，记录退出码、耗时、代理注入状态和各组 stdout 错误事件。错误事件保留原文，只遮蔽 Bearer 令牌、URL 查询串和连续至少 24 位的十六进制串。本地 `bubo-codex.log` 记录组名、阶段和耗时。
3. 同一轮内 Codex 二进制、登录状态、PATH 和代理环境一致。旧版完整组失败后，仅去掉 `--ignore-user-config` 就成功，说明用户配置的加载可能影响连接。如果下一组才成功，重点检查 `model_provider` 覆盖。建议用同一公开样本重复对照，以排除偶发断流。新版默认组一次成功只能确认该组合可用，无法区分旧版两个参数的影响。

## 参数组

各组共用 `exec --skip-git-repo-check --ephemeral --sandbox read-only -c approval_policy="never" --json --output-schema schema.json --output-last-message answer.json -`。最后的 `-` 从 stdin 读取提示词。下表列出各组在这套基础参数上追加的选项。

| 参数组 | 追加选项 |
| --- | --- |
| 旧版默认 `default` | `--ignore-user-config`、`--ignore-rules`、`-c model_provider="openai"`、关闭 shell_tool 和 web_search |
| ① `user_config` | `--ignore-rules`、`-c model_provider="openai"`、关闭 shell_tool 和 web_search |
| ② `respect_user_config`（应用默认） | `--ignore-rules`、`-c features.shell_tool=false`、`-c web_search="disabled"` |
| ③ `respect_user_rules` | `-c features.shell_tool=false`、`-c web_search="disabled"` |
| ④ `minimal` | 无 |

新安装从 ② 开始，尊重用户 `config.toml` 中的 provider 和 base_url。界面组号按实际尝试次数计数，所以新安装首次回退到 ③ 时显示「第 2 组」。已有桥接参数继续作为起始组，旧桥接值 `default_sandbox` 和 `default_provider` 仍按原定义执行，遇到断流后从 ② 继续。

应用在生成命令非零退出且 stdout JSON 错误事件报告断流，或生成命令超时且没有输出时，按顺序尝试剩余参数组。每组有独立的生成时限，默认 300 秒。已有输出后的格式校正仍受同一组时限约束。遇到登录、额度等明确的失败会直接反馈。成功的备用组按 Codex 路径及当时的桥接参数保存为「自动探测」，后续生成直接使用。失败的轮次保留原有设置。

设置 → Codex 纪要 →「重新探测连接方式」从应用默认组开始，使用公开英文样本走同一生成与校验流程。手动探测遇到其他非零退出或超时也会尝试备用组。高级诊断脚本 `bubo-codex-setup.command` 仍随 macOS 应用打包，一般无需运行。

## Li 实机验收

1. 从 PR #12 对应的成功 CI 下载 `Bubo-Meeting-macOS`，解压并安装新版，从 Finder 打开。直接在有转录稿的会议中点击「生成纪要」并确认。日常使用已登录的 Codex 和现有配置即可。
2. 确认纪要成功显示。如果应用尝试备用连接，应能看到组号提示，成功后设置页的纪要参数组应显示「自动探测」。再次生成可核对已保存的组是否直接使用。若最终失败，记录「查看错误详情」中的错误原文和组号。
3. 同时验收 FIX-4。新建会议显示本地日期时间占位名，首次纪要可补全标题，手动重命名后再次生成仍保留手动标题。用测试会议验证列表右键删除及确认后的相邻会议选中状态。在转录稿中给自动说话人指派已有发言人，再用一段测试录音逐个确认 `1` 到 `9` 均可标注对应的发言人槽。

fake Codex 测试覆盖默认组断流后第二组成功、重开应用后复用、完整回退顺序、全部失败时的错误详情，以及无输出超时后的设置页探测。Li 的实际账号、配置和网络仍待实机验收。
