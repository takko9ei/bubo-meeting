import { useRef, useState, type ReactNode } from 'react'
import { timestamp, type MeetingView, type SummaryItem } from './api'

function citationTime(ms: number) {
  const absolute = Math.abs(ms)
  return `${ms < 0 ? '−' : ''}${timestamp(absolute)}.${String(absolute % 1000).padStart(3, '0')}`
}

function SummaryEntry({ item, children }: { item: SummaryItem; children?: ReactNode }) {
  return <li>
    {item.speaker && <strong>{item.speaker} · </strong>}{item.text}
    {children}
    <div className="summary-citations">
      {item.citations.length === 0 && <span className="uncertain">引用未核实</span>}
      {item.citations.map((citation, index) => <span key={index}
        className={citation.verified ? 'muted' : 'uncertain'}>
        <time>{citationTime(citation.start_ms)}</time>–<time>{citationTime(citation.end_ms)}</time>
        {!citation.verified && ' · 引用未核实'}
      </span>)}
    </div>
  </li>
}

function SummarySection({ title, items }: { title: string; items: SummaryItem[] }) {
  if (items.length === 0) return null
  return <>
    <h3>{title}</h3>
    <ul>{items.map((item, index) => <SummaryEntry key={index} item={item} />)}</ul>
  </>
}

export function MeetingSummary({ view, enabled, pending, blocked, onGenerate, onToggle }: {
  view: MeetingView
  enabled: boolean
  pending: boolean
  onGenerate: () => Promise<boolean>
  blocked: boolean
  onToggle: (enabled: boolean) => Promise<boolean>
}) {
  const dialog = useRef<HTMLDialogElement>(null)
  const [generating, setGenerating] = useState(false)
  const { summary, summary_error: error, summary_error_detail: detail } = view

  async function generate() {
    dialog.current?.close()
    setGenerating(true)
    try { await onGenerate() } finally { setGenerating(false) }
  }

  return <section className="summary" aria-labelledby="summary-title">
    <h2 id="summary-title">纪要</h2>
    <label className="checkbox"><input type="checkbox" checked={enabled} disabled={pending}
      onChange={event => void onToggle(event.target.checked)} />启用 Codex 纪要</label>
    <p className={error && enabled ? 'job-error' : 'muted'} role="status">
      {!enabled ? '纪要功能已关闭' : generating ? '正在检查 Codex 并生成纪要…' :
        error ? `待生成 · ${error}` : summary ? '已生成' :
          view.segments.length ? '待生成' : '待生成 · 请先生成转录稿'}
    </p>
    {enabled && !generating && error && detail && <details className="summary-error-detail">
      <summary>查看错误详情</summary>
      <pre>{detail}</pre>
    </details>}
    {enabled && <button type="button" disabled={pending || blocked || !view.segments.length}
      onClick={() => dialog.current?.showModal()}>
      {error ? '重试纪要' : summary ? '重新生成纪要' : '生成纪要'}
    </button>}
    <dialog ref={dialog} className="summary-dialog" aria-labelledby="summary-consent-title">
      <h3 id="summary-consent-title">确认生成纪要</h3>
      <p>转录文本（含发言人和时间戳）及已保存的手动笔记将通过 Codex 发送至云端推理。音频不出本机。</p>
      <div className="summary-dialog-actions">
        <button type="button" className="quiet" autoFocus onClick={() => dialog.current?.close()}>取消</button>
        <button type="button" className="primary" disabled={!enabled || pending || blocked}
          onClick={() => void generate()}>确认并生成</button>
      </div>
    </dialog>
    {summary && <div className="summary-content">
      {error && <p className="muted">上次生成的纪要</p>}
      <SummarySection title="概要" items={summary.overview} />
      <SummarySection title="议题" items={summary.topics} />
      <SummarySection title="观点" items={summary.viewpoints} />
      <SummarySection title="结论" items={summary.conclusions} />
      {summary.actions.length > 0 && <>
        <h3>待办</h3>
        <ul>{summary.actions.map(({ item, owner, due }, index) => <SummaryEntry key={index} item={item}>
          <div className="muted">负责人 {owner ?? '未指定'} · 截止 {due ?? '未指定'}</div>
        </SummaryEntry>)}</ul>
      </>}
      <SummarySection title="未决问题" items={summary.open_questions} />
    </div>}
  </section>
}
