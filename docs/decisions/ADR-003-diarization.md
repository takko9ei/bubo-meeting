# ADR-003：自动说话人分离

日期：2026-12-09｜状态：已决定

## 决定

- 自动分离采用 **sherpa-onnx 官方 Rust crate 进程内集成**：pyannote segmentation-3.0 ONNX 模型 + 3D-Speaker ERes2Net 说话人嵌入 + 聚类，CPU 运行，全部本地。
- 分离输出为带置信标记的说话人区间；与 ASR 词级时间戳按重叠时长归属到词，归属不确定的词/段显式标记「不确定」。
- pyannote community-1 仅作质量参照（原型期对比 DER），不作首版集成目标。

## 理由

- sherpa-onnx（Apache-2.0）+ segmentation-3.0 ONNX（MIT）许可证干净、可随应用分发；Rust 进程内集成避免 Python sidecar 的体积、启动与签名成本。
- pyannote 官方管线权重 gated（需 HF 账号与逐个接受条款），预置分发的合规性存疑，不适合「开箱即用」的个人工具。
- 现实预期：单远场麦克风会议 DER 约 20%（pyannote 官方基准 AMI array 19.9%、AliMeeting 20.3%），sherpa-onnx 阈值聚类预期再低一档。因此产品定位：自动模式 = 草稿 + 扎实的会后修正（重命名/合并/拆分/逐段改派）；人工模式 = 高确定性主路径。两者共用同一数据模型（ADR-005）。

## 风险与兜底

- 聚类阈值对人数估计敏感：提供「预计人数」可选输入与会后合并/拆分修正；原型期在自有测试集上调阈值并报告 DER。
- 重叠发言区间单独标记，不强行归属。
