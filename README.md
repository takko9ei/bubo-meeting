# Bubo Meeting

本地优先的 AI 会议笔记软件（macOS）：本地录音与语音识别、人工标注与自动分离两种发言人识别、AI 会议纪要。音频不出本机，零额外服务支出。

> 状态：立项阶段（2026-12-09）。需求审查见 [docs/requirements-review.md](docs/requirements-review.md)，技术决策见 [docs/decisions/](docs/decisions/)，路线图见 [docs/roadmap.md](docs/roadmap.md)。

## 核心能力（规划）

- **本地转录**：免费本地 ASR 模型，中/日/英及混合语言，词级时间戳
- **发言人双模式**：人工快捷键标注（高确定性）/ 自动说话人分离（免操作草稿），均可会后修正
- **AI 纪要**：经本机 Codex CLI 生成（使用现有 ChatGPT 订阅额度；纪要生成涉及云端推理，应用内会明确告知）
- **笔记体验**：会中手动笔记 + AI 纪要融合，原始转录始终保留可回溯
- **本地数据**：SQLite 存储，Markdown/TXT/JSON 导出，完整数据删除

## 开发

由 Muse（产品/技术负责人）指挥 Codex 开发。构建与验证状态见 docs/roadmap.md。
