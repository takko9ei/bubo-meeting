# ADR-002：语音识别引擎

日期：2026-12-09｜状态：已决定（主引擎待原型实测后锁定）

## 决定

- ASR 采用**引擎抽象接口**（输入：音频分片 + 语言策略 + 术语词表；输出：词级时间戳的转录段），首版实现两个引擎：
  - **主引擎：Qwen3-ASR-1.7B**（Apache-2.0），Apple Silicon 上经 MLX 推理（社区移植 mlx-qwen3-asr），词级时间戳用 **Qwen3-ForcedAligner-0.6B**。
  - **备选引擎：Whisper large-v3-turbo**（MIT），经 whisper.cpp（CoreML 加速），纯 C++ 集成无 Python 依赖。
- 转录前以 **Silero VAD** 分段（段长上限适配模型窗口），段级做幻觉兜底（静音段过滤、重复文本检测、低置信标记）。
- 语言策略：逐段自动检测，会议级可锁定语言；术语词表注入（引擎支持时用 prompt/热词，否则后处理替换表）。

## 理由

- 决定性场景是中日英混合线下会议：Qwen3-ASR 官方口径中文会议 CER 5.88 vs Whisper 19.11（WenetSpeech meeting），语码混合为其设计中心，ForcedAligner 原生覆盖中日英词级时间戳（官方误差 42.9ms）。
- Whisper 生态最成熟、whisper.cpp 集成最易，作为备选对冲社区 MLX 移植的维护风险。
- Parakeet 不支持中日文，排除；SenseVoice 权重为 FunASR License v1.1（非 OSI），不作主引擎。

## 风险与兜底

- Qwen3-ASR 官方无 Apple Silicon 支持，依赖社区移植：**原型阶段必须在目标机型上用自有测试集复现准确度与速度**，不达标则切换主备引擎（接口已隔离，切换成本低）。
- 音频-LLM 在静音/噪声段有幻觉风险：VAD 分段 + 段级检测兜底，验收含静音段误报率。
- mlx-qwen3-asr 仓库许可证引入前必查（调研标注未核实）；GGUF/transcribe.cpp 路径作跨平台兜底评估。
