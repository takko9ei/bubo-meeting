# ADR-001：桌面框架与录音层

日期：2026-12-09｜状态：已决定

## 决定

- 桌面框架：**Tauri 2**（Rust 后端 + React/TypeScript 前端）。
- 录音：Rust **CPAL** 采集，16 kHz 单声道 WAV **分片增量落盘**（每 5 秒一个分片文件 + 会议清单 JSON 记录分片序列），崩溃后可恢复至最后一个完整分片。
- macOS 构建走 GitHub Actions macOS runner；云端 Linux 只做核心逻辑与管线验证。

## 理由

- Tauri 2 复用既有流水线（nessie-pet 的 Tauri 2 + Actions 构建经验），且 Rust 侧可进程内集成 sherpa-onnx（ADR-003），避免 Python sidecar 的打包体积与签名成本。
- SwiftUI 原生体验更佳，但开发与云端验证成本高、且与 Rust 推理栈割裂；本项目决定性体验在转录与发言人修正，不在原生控件。
- Meetily（MIT，Tauri 路线）证明该形态可做会议助手；但其社区版无说话人分离、音频架构服务于线上会议，**独立开发、借鉴工程形态、不 Fork**。

## 风险与兜底

- CPAL 长录音可靠性与设备切换行为需原型验证（设备拔出、默认设备变更、采样率协商）。
- 全局快捷键（人工标注）需要 macOS 辅助功能权限，引导流程须明确说明并提供应用内快捷键兜底。
