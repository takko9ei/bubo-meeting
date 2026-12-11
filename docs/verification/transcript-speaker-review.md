# 逐段复核发言人

基线为合并 PR #15 的 `083d2286f2ab33e92176b9f0e54dc83342e29bc6`。

## 两条发言人链路

- 人工标记由录音快捷键写入本场会议的时间点，结束后生成发言区间。词级归属优先使用人工标记。没有人工覆盖的词可以使用本地分离结果。
- 没做任何人工标记的会议也运行 sherpa-onnx 分离。各匿名组只在本场会议内有效。无法唯一归属时仍显示「未知发言人」和「不确定」。转录、导出和新生成的纪要读取同一份投影。发给纪要的文字会标明归属不确定，无归属的行不提供发言人名字。
- 「只改这一段」仅保存所选转录段的归属，包括明确设为未知。整场管理保留参会者重命名、自动组整组命名、指派和合并。保存逐段修正不会生成纪要。历史观点仍显示保存时的名字，展开引用可另看当前转录。两段覆盖同一时间时会同时列出，逐段编辑暂时停用，避免时间范围修改波及另一段。
- 逐段修正保存在 SQLite，关闭后再打开仍生效。应用本次运行可撤销最近一次逐段修正，恢复具体归属及原覆盖区间，包括显式未知和回到原始自动归属的区别。切换或刷新会议保留最近一次修正的撤销入口，新一次逐段修正会替换该入口。若重新转录等操作令原状态无法复原，撤销事务会回滚。会话结束后清除撤销记录。

折叠的「处理详情」保留 ASR 型号。界面参考了 [Apple 的展开控件](https://developer.apple.com/design/human-interface-guidelines/disclosure-controls)、[Apple 的撤销反馈](https://developer.apple.com/design/human-interface-guidelines/undo-and-redo) 和 [Otter 的逐段改派](https://help.otter.ai/hc/en-us/articles/21666002439575-Retag-and-update-a-speaker-tag)。

## 云端验证与 Mac 验收

- 真实本地引擎使用 Linux x64、whisper.cpp v1.8.3、Whisper base、仓库固定版本的 Silero 和 sherpa-onnx 模型。FFmpeg flite 的 `slt`、`rms` 两种合成声音交替朗读四句虚构会议话术，拼成 30.25 秒单声道 16 kHz WAV，SHA256 `4fb1fc4a14c5f9d98d999ce22c3d11992cb59a0a108f77b1a84a40f3f78d48ea`。用 `cargo run --locked -p bubo-core --features speech --example import_wav -- WAV APPDATA OUT.md en [预计人数]` 走现有导入、分离、转录、SQLite 与导出入口。两个进程都没有人工标记，均产生 83 个转录单位和 4 个分离区间。自动估人数合并成一组。预计人数指定为 2 时得到 A、B、A、B，与合成轮次一致。这一段数字拼接的音频没有实地麦克风噪声或抢话，不能推算真实会议准确率。
- 对 [sherpa-onnx 的公开中文多发言人 WAV](https://github.com/k2-fsa/sherpa-onnx/releases/download/speaker-segmentation-models/0-four-speakers-zh.wav) 运行仓库的 `pipeline_core diarize`，产生 10 个区间、3 个匿名组。仅验证引擎可执行，未计算 DER，文件名写明四人也不能用来认定本次分离准确。
- 在云端用单元测试检查人工标记、纯自动归属和无归属如何排列到纪要输入，未调用 Codex 模型。可用 `cargo test --locked -p bubo-core --all-features` 和 `npm --prefix apps/desktop test` 复核。用本地 Vite 启动后执行 `node tools/verify/preview-meeting-notes.mjs <输出目录> --speakers`，可在 Chromium 608 和 1280 像素宽度复核真实 React 界面、模拟 IPC、Tab 焦点与 Escape。该截图不代表 Finder 或原生 WebView 已验收。
- Mac 先用合成或两位明确同意的测试发言人，各交替说两轮简单内容。录一场不按发言人快捷键，验证自动分离、未知归属、逐段修正与撤销、重新打开仍保留已保存修正。若自动估人数少分，另用「预计人数」复核并记录两次结果。再录一场使用 1/2 快捷键，确认标记进入转录并保持人工优先。使用现有云端文字提示和订阅额度，在两场各生成一次纪要，核对发言人、引用和原始时间。云端验收记录与 Li 的 Mac 结果分别保留。

## 后续验收范围

- 分离失败隔离的恢复规则及 Mac 验收见 [转录与发言人分离的故障恢复](independent-speech-stages.md)。
- 自动分离质量待验收。此合成样例在无人数提示时合为一组。保留人工和明确提示人数的流程，增加有代表性的单麦样例后再判断自动人数的可靠性。
- 当前会议问答：单独入口和可独立保存问答，不覆盖默认纪要。只引用当前会议转录，能跳到来源。证据不足应明确说明。每次询问前显示云端只发送必要文字、无音频上传、无需额外付费。
