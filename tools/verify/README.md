# 本机验证脚本

Muse 云端无法直接在 Li 的 Mac 上跑命令，本机验证走「一键脚本」：脚本双击运行，结果写到桌面 `bubo-verify-results/`，Muse 取回分析。决策记录见 docs/decisions/ADR-006-local-verification.md。

| 脚本 | 用途 | 状态 |
|---|---|---|
| bubo-env-probe.command | 环境探针：macOS/芯片/内存/磁盘/工具链/Codex 登录状态/音频设备 | v1 就绪 |

ASR 对比包含隔离的 Python venv 和模型下载。把 Actions 的 `bubo-asr-compare.zip` 解压后双击包内脚本。样本、回传文件及指标口径见 [ASR 对比说明](asr-compare/README.md)。
