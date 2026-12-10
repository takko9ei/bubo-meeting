import { useRef, useState } from 'react'

export function DiagnosticDetails({ label, text }: { label: string; text: string }) {
  const report = useRef<HTMLPreElement>(null)
  const [feedback, setFeedback] = useState('')

  async function copy() {
    try {
      await navigator.clipboard.writeText(text)
      setFeedback('已复制')
    } catch {
      const selection = window.getSelection()
      if (report.current && selection) {
        const range = document.createRange()
        range.selectNodeContents(report.current)
        selection.removeAllRanges()
        selection.addRange(range)
        if (document.execCommand?.('copy')) {
          selection.removeAllRanges()
          setFeedback('已复制')
          return
        }
      }
      setFeedback('请按 ⌘C 复制已选中的文本')
    }
  }

  return <details className="summary-error-detail">
    <summary>{label}</summary>
    <button type="button" onClick={() => void copy()}>复制诊断文本</button>
    {feedback && <span role="status"> {feedback}</span>}
    <pre ref={report}>{text}</pre>
  </details>
}
