# FIX-1 macOS 麦克风权限修复

## 根因证据

- Li 实机点击「开始录音」后未看到系统授权弹窗。前端录音按钮调用 `start_recording`，Tauri 已注册该命令，后端经 CPAL 的 CoreAudio 后端创建输入流并调用 `stream.play()`。原录音入口的前端测试也覆盖了该调用链的 IPC 参数。 [PR #3](https://github.com/takko9ei/bubo-meeting/pull/3)
- 复核 PR #3 的 `14cae1a` 构建 ZIP，`Info.plist` 含 `NSMicrophoneUsageDescription`。主程序 Mach-O 签名的 CodeDirectory flags 为 `0x10002`，即 ad-hoc 签名和 hardened runtime。签名槽为 `0x0`、`0x2`、`0x10000`，未发现 XML 或 DER entitlements。Apple 要求 hardened runtime 应用为 Core Audio 麦克风访问声明 `com.apple.security.device.audio-input`。缺失该权限是与实机现象吻合的打包缺陷。 [原 macOS 产物](https://github.com/takko9ei/bubo-meeting/actions/runs/48243376490/artifacts/16254928671) · [Apple Audio Input Entitlement](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.device.audio-input)

## 修复

- Tauri 使用 `entitlements.plist` 对应用签入 `com.apple.security.device.audio-input = true`。macOS CI 提取应用签名内的 entitlement 并检查布尔值。 [Tauri 2 打包规范](https://v2.tauri.app/distribute/macos-application-bundle/#entitlements)
- 开始录音与麦克风测试在打开输入前检查 macOS 授权状态。首次使用由 AVFoundation 显式发起授权，采集计时从输入流启动后开始。 [Apple 授权流程](https://developer.apple.com/documentation/bundleresources/requesting-authorization-for-media-capture-on-macos)
- 打开设备、启动流、收到输入错误或启动后两秒持续零电平时，界面显示「麦克风未授权或不可用」和诊断详情。「打开系统设置」进入 macOS 麦克风隐私页。零电平提示出现后录音仍会继续，以便保留随后收到的音频。
- 「麦克风测试」使用所选输入设备采集三秒，经与录音相同的电平计算每 50 ms 更新波形，PCM 仅在内存中处理。测试无信号或输入失败时显示同一诊断横幅。

## 验证

macOS Actions 结果及签名摘录待本 PR 构建完成后补入。

## 待实机验证

需要 Li 在 macOS 复测首次使用弹窗、允许后录音与三秒测试的电平、拒绝授权后的错误横幅及「打开系统设置」跳转。CI 负责校验打包签名。
