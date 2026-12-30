# Bubo Meeting

面向线下会议的 macOS 桌面应用，处于 MVP 验收阶段。录音、转录和发言人分离在本机完成。首次处理需要下载模型。生成纪要或提问前会提示并要求确认云端文字推理，音频留在本机。

- 录音时可用 1–9 标记发言人，也可直接录音或导入 WAV，让应用生成匿名分组草稿。
- 在「转录与分离」点「核对逐段发言人」可修正归属。若只分出一组且知道实际有多人，可在支持的会议填写预计人数后点「按人数分离」。[适用条件与恢复规则](docs/verification/independent-speech-stages.md)
- 手动笔记、带来源的纪要与[本场问答](docs/verification/current-meeting-qa.md)分别保存。支持 Markdown、TXT 和 JSON 导出。

[路线图与验证范围](docs/roadmap.md) · [需求审查](docs/requirements-review.md) · [架构决策](docs/decisions/) · [构建与测试](.github/workflows/build-macos.yml)
