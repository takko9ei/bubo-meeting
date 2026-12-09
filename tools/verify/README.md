# 本机验证脚本

Muse 云端无法直接在 Li 的 Mac 上跑命令，本机验证走「一键脚本」：脚本双击运行，结果写到桌面 `bubo-verify-results/`，Muse 取回分析。决策记录见 docs/decisions/ADR-006-local-verification.md。

| 脚本 | 用途 | 状态 |
|---|---|---|
| bubo-env-probe.command | 环境探针：macOS/芯片/内存/磁盘/工具链/Codex 登录状态/音频设备 | v0 就绪 |

脚本约束：只读检查为主，不自动安装任何东西；结果不含密钥与个人数据。
