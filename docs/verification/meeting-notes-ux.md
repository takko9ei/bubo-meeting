# 纪要阅读、发言人整理和会议内问答

## 这一轮

默认在会议正文先读概要，再看决定、后续行动、讨论要点和待确认事项。同一句文字只有在发言人和时间引用（含核实状态）也相同时才折叠重复项。不同来源和措辞仍分开显示。待办按自己的负责人和截止日期区分。完整纪要保留原分类、原条目和毫秒级范围。原有导出仍读取保存的纪要。

来源以行内时间按钮呈现。展开可看精确范围及当前转录片段，也可跳到该片段。没有可对应转录的来源保留时间范围。未核实的引用保留标记并限制定位。设计采用先读重点、按需展开细节的做法，也参考了合成纪要如何突出决议和问题。行内来源按钮保留键盘焦点与 24 像素最小尺寸。 [NN/g 渐进披露](https://www.nngroup.com/articles/progressive-disclosure/) · [Granola 增强笔记](https://www.granola.ai/blog/get-the-best-from-granola) · [W3C 最小点击尺寸](https://www.w3.org/WAI/WCAG22/Understanding/target-size-minimum.html)

## 下一轮 · 转录中的发言人整理

1. 从一段转录进入改派，默认选项写明「只改这一段」。修改后显示可撤销操作，撤销时同一说话人的其他片段保持原状。验收样本中应有三段同名发言，只改中间一段并撤销。
2. 将「重命名说话人」和「合并全部」放在独立操作。提交前显示本会议会受影响的段数。验收覆盖取消、合并、重开会议后查看归属。
3. 保留可见的「不确定」状态，显示人工修正和自动聚类的区别。验收中改派不训练跨会议声纹，第二个合成会议的标签保持原样。 [Otter 单段重新标记](https://help.otter.ai/hc/en-us/articles/21666002439575-Retag-and-update-a-speaker-tag) · [Otter 发言人管理](https://help.otter.ai/hc/en-us/articles/40586357592471-Speaker-Management)

## 再下一轮 · 当前会议问答

1. 当前会议提供独立「问答」区域。提问如「会上关于某某内容是怎么讲的，整理了我看看」，答案可单独保存和重开，默认纪要内容在提问、重试和删除答案时保持原样。
2. 每条有依据的答案可打开同一会议的转录片段。用一个有证据、一个没有证据的问题验证。无依据时显示「这场会议里找不到相关依据」。
3. 每次提交前明确本次会发送当前会议的相关文字、不会发送音频，并说明 Codex 额度与可能的 credits 使用。拒绝提交时没有云端请求。 [Granola 当前会议问答和转录引用](https://www.granola.ai/blog/chat-with-meetings-search-analyze-ai-2026)

## 复现浏览器截图

在仓库根目录运行开发服务，再在另一个终端运行预览脚本。需使用 Chromium 和 Playwright Core。脚本加载正常 App 的组件和样式，在浏览器内替换本机 IPC，使用合成的中文展览会议。截图分别为桌面默认阅读和窄屏已展开来源。运行还核对页宽、纪要重复数、键盘展开及跳到转录后的焦点。Chromium 截图用于核对布局，macOS 原生窗口需另验收。

```sh
npm --prefix apps/desktop ci
npm --prefix apps/desktop run dev -- --host 127.0.0.1
```

```sh
npm install --prefix /tmp/bubo-notes-visual --no-save playwright-core@1.65.2
BUBO_PLAYWRIGHT_MODULE=/tmp/bubo-notes-visual/node_modules/playwright-core/index.mjs \
  BUBO_CHROMIUM=/usr/bin/chromium \
  node tools/verify/preview-meeting-notes.mjs /tmp/bubo-notes-preview
```
