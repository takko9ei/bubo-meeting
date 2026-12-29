# Bubo Meeting 路线图与任务状态

## 已实现，持续验收

- Tauri 桌面端、SQLite 会议库、分片录音、WAV 导入和[中断恢复](verification/recording-recovery.md)。
- 本地 Whisper 转录、词级时间戳、术语表。录音快捷键标记、sherpa-onnx 自动分组和[会后逐段修正](verification/transcript-speaker-review.md)。
- [转录与分离分阶段保存](verification/independent-speech-stages.md)。转录已保存时，分离失败可单独重试。单个未整理的自动分组可按预计人数重新分离。
- 手动笔记、[纪要与转录引用](verification/meeting-notes-ux.md)、独立的[本场问答](verification/current-meeting-qa.md)、会议重命名、导出和删除。

## 仍待验证或开发

- [自动分组基准](verification/local-speaker-benchmark.md)仍有少分人的情况。补充独立单麦样本，分开验证自动估人数、提示人数、手动标记和交叠发言。保留未知归属，人数正确也需核验逐段归属。
- [Qwen3 与对齐器](verification/asr-compare-2026-12-09-p4.md)已有独立评测，尚未接入桌面运行路径。补齐同音频 Whisper 和 Granola 对照。
- 补齐会议库搜索、转录文字编辑和音频回放。实时转录和跨会议声纹不在本轮范围。
- 云端覆盖核心测试与模拟桌面交互。Apple Silicon 的 Finder 启动、麦克风权限、强制中断恢复、长会性能和实际登录态需在本机分别验收。
