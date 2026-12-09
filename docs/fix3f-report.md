# FIX-3f Codex 纪要断流诊断

## 证据链

- 2026-12-09 22:30，Li 在同一台 Mac 上用 FIX-3e 实测。应用的 `RespectUserConfig`、`RespectUserRules`、`Minimal` 都在 46–51 秒内失败。版本和 ChatGPT 登录预检均通过，应用显示未注入代理变量。
- 三组在重连至 5/5 后均返回 `turn.failed`，退出码 1。错误为 `stream disconnected before completion: An error occurred while processing your request`，每次带有服务端 request ID。服务端已经收到请求，request ID 可用于关联这次断流。
- Li 在同机终端直接运行 `codex exec` 立即成功。FIX-3e 的三组共用 JSON 事件模式、输出 schema、临时文件 stdin 和临时 cwd。三组均无模型或 provider 命令行覆盖。具体断流触发条件仍待 Li 的 Mac 自检。

## 候选差异

| 差异 | 当前结论 | 应用如何对照和选择 |
| --- | --- | --- |
| `--output-schema` | 待 Mac 自检。模拟进程验证了保留该参数失败、去掉后成功的路径。 | 在同一份完整提示词内加入相同 JSON Schema，分别保留和去掉 CLI 参数。候选成功后执行正式生成、解析并核对引用，验证通过才保存内嵌 schema 模式。 |
| `--json` | 待 Mac 自检。模拟进程已覆盖普通模式和组合恢复。 | 短提示词失败时先单独去掉 `--json`，再用完整提示词验证候选。普通模式读取 CLI 的 `--output-last-message` 文件并本地解析。 |
| 提示词传递 | 已排除应用侧 pipe 提前关闭这一机制。FIX-3e 的 stdin 已接临时文件。位置参数能否改变结果待 Mac 自检。 | 保持提示词和其余参数一致，对照文件 stdin 与位置参数。两种路径均传同一份 UTF-8 正文。 |
| cwd | 已排除 FIX-3e 把应用包当作 cwd。当前调用每次使用系统临时目录。应用数据目录下的空 cwd 能否改变结果待 Mac 自检。 | 在应用数据目录的 `codex-work` 下为每次调用创建空目录，输入和输出仍放在独立临时目录。 |
| 登录 shell 环境 | 待 Mac 自检。现有版本已从登录 shell 捕获 PATH，但桥接配置或终端启动文件可导致有效 PATH 不同。 | 复用 shell 捕获路径，用交互式登录 shell 对照 PATH、`SSL_CERT_FILE`、`SSL_CERT_DIR`、`NODE_EXTRA_CA_CERTS`、`CURL_CA_BUNDLE`、`REQUESTS_CA_BUNDLE`。仅应用捕获到的 PATH 和证书键。报告只列键名和代理键有无。 |
| 模型及 provider 覆盖 | 对实测三组已排除命令行覆盖。默认组没有 `-m`、`-c model=` 或 `-c model_provider=`。用户配置和实际服务端路由仍待 Mac 自检。 | 对仍带旧覆盖的桥接组测试移除覆盖。报告逐项列出其余 `-c`，包括现有审批和工具选项。 |

每次正式调用及自检使用同一个子进程启动器。`bubo-codex.log` 和错误详情包括 argv、有效环境键名、cwd、HOME、CODEX_HOME、stdin 方式、选项、提示词字节数、所含转写的字符数、退出码和耗时。JSON 模式记录前 50 个事件类型及观测到第一个 `agent_message` 的时间，即使它出现在第 50 条之后。日志明确标记从未出现以及普通模式无法观测的情况。报告保留窄脱敏的 CLI 错误和 request ID，位置参数以 `<prompt: N bytes>` 代替。通常与应用数据库同目录可找到日志，macOS 默认位于 `~/Library/Application Support/com.takko9ei.bubo-meeting/`。

## 在 Li 的 Mac 上运行自检

1. 安装 FIX-3f，从 Finder 打开，使用之前失败的会议重新生成纪要。现有连接组失败后，应用会在已获生成授权的流程内自检。短提示词成功时，会复测失败调用所用提示词的前 2000 个 Unicode 字符。短提示词失败时，会分别测试去掉 `--json` 和切换输入方式。
2. 随后应用使用完整提示词做对照。单项无效时尝试组合，找到可用组合后分半撤回改动以缩小范围。完整纪要流程通过后才保存配置。界面会提示已自动选定连接设置。每次自检调用限时最多 65 秒，并受设置中的超时限制，自检总时限 12 分钟。会议中可取消。
3. 若仍失败，从纪要区展开「查看错误详情」并点「复制诊断文本」。若已恢复，可在「设置 → Codex 纪要 → 查看连接自检报告」复制最近一轮报告。将报告与终端那条成功命令的非敏感参数一并贴回。
4. 若无需发送会议内容，可在设置页点「重新探测连接方式」。这会使用固定公开样本，完成后可复制报告。自动自检仍可覆盖真实会议输入与公开样本之间的差别。

## 验证范围

本地模拟进程覆盖 argv 和凭证脱敏、首 50 条事件及后续首条回答的时刻、两条自检主分支、内嵌 schema、普通模式与参数组合、引用校验和设置复用。与 Li 的实际终端及应用环境的对照仍需在她的 Mac 上完成。

功能提交留在 `fix/meeting-ux-speakers`。实施期间，PR #12 已在 FIX-3e 提交 `3e63ee7` 合并。FIX-3f 的 CI 和 macOS 签名包通过该分支的 `P2 desktop` 工作流手动运行。
