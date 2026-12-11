import { useEffect, useId, useRef, useState, type ReactNode } from 'react'
import { DiagnosticDetails } from './DiagnosticDetails'
import { transcriptTurnId } from './MeetingDetails'
import { summaryStageLabel, timestamp, type MeetingView, type Summary, type SummaryItem, type SummaryStage } from './api'

function Elapsed({ started }: { started: number }) {
  const [elapsed, setElapsed] = useState(() => performance.now() - started)
  useEffect(() => {
    const timer = window.setInterval(() => setElapsed(performance.now() - started), 250)
    return () => window.clearInterval(timer)
  }, [started])
  return <span> · 已用时 {timestamp(elapsed)}</span>
}

function citationTime(ms: number) {
  const absolute = Math.abs(ms)
  return `${ms < 0 ? '−' : ''}${timestamp(absolute)}.${String(absolute % 1000).padStart(3, '0')}`
}

function shortCitationTime(ms: number) {
  const time = timestamp(Math.abs(ms))
  return (ms < 0 ? '−' : '') + (Math.abs(ms) < 3_600_000 ? time.slice(3) : time)
}

type Citation = SummaryItem['citations'][number]

function citationRange({ start_ms, end_ms }: Citation) {
  return `${citationTime(start_ms)}–${citationTime(end_ms)}`
}

function SummarySources({ item, view }: { item: SummaryItem; view: MeetingView }) {
  const [openIndex, setOpenIndex] = useState<number | null>(null)
  const panel = useId()
  if (!item.citations.length) return <span className="summary-no-source uncertain">引用未核实</span>

  const citation = openIndex === null ? undefined : item.citations[openIndex]
  const matches = citation && (citation.verified || item.speaker) && citation.start_ms >= 0 && citation.end_ms >= citation.start_ms
    ? view.segments.flatMap((turn, index) => {
      const overlaps = citation.start_ms === citation.end_ms
        ? turn.start_ms <= citation.start_ms && turn.end_ms > citation.start_ms
        : turn.start_ms < citation.end_ms && turn.end_ms > citation.start_ms
      return overlaps ? [{ turn, index }] : []
    })
    : []

  function jumpToTranscript(turnIndex: number) {
    const turn = document.getElementById(transcriptTurnId(view.meeting.id, turnIndex))
    turn?.focus({ preventScroll: true })
    turn?.scrollIntoView({ block: 'center' })
  }

  return <>
    {item.citations.map((source, index) => <button key={index} type="button"
      className={`summary-source ${source.verified ? '' : 'uncertain'}`}
      aria-expanded={index === openIndex} aria-controls={panel}
      aria-label={`${source.verified ? '查看转录来源' : '查看未核实的引用'} ${citationRange(source)}`}
      onClick={() => setOpenIndex(current => current === index ? null : index)}>
      {shortCitationTime(source.start_ms)}{!source.verified && ' ?'}
    </button>)}
    <div id={panel} className="summary-source-detail" hidden={!citation}>
      {citation && <>
        <div className="summary-source-meta">
          <span>{citationRange(citation)}</span>
          {!citation.verified && <span className="uncertain">引用未核实</span>}
        </div>
        {item.speaker && <p className="muted">纪要保存时记录的发言人：{item.speaker}</p>}
        {matches.length > 0 ? <>
          {!citation.verified && <p className="muted">下方仅显示同一时间的当前转录，纪要归属未核实。</p>}
          {matches.length > 1 && <p className="muted">此时间对应多段当前转录，单凭时间无法确定引用的是哪一段。</p>}
          {matches.map(({ turn, index }) => <div className="summary-excerpt" key={index}>
            <blockquote><strong>当前转录 · {turn.speaker === null ? '未知发言人' : turn.speaker_name}</strong>
              {(turn.uncertain || turn.speaker === null) && <span className="uncertain"> · 不确定</span>}
              {' · '}{turn.text}
            </blockquote>
            <button type="button" className="quiet summary-jump" onClick={() => jumpToTranscript(index)}
              aria-label={matches.length > 1 ? `跳到转录 ${timestamp(turn.start_ms)}` : undefined}>跳到转录</button>
          </div>)}
        </> : citation.verified && <p className="muted">当前转录稿中找不到对应片段。</p>}
      </>}
    </div>
  </>
}

function SummaryLine({ item, view }: { item: SummaryItem; view?: MeetingView }) {
  return <div className="summary-line">
    {item.speaker && <strong>{item.citations.some(citation => citation.verified) ? '' : '纪要记录：'}
      {item.speaker} · </strong>}{item.text}
    {view ? <SummarySources key={JSON.stringify(item)} item={item} view={view} /> :
      <div className="summary-exact-sources">
        {!item.citations.length && <span className="uncertain">引用未核实</span>}
        {item.citations.map((citation, index) => <span key={index} className={citation.verified ? 'muted' : 'uncertain'}>
          {citationRange(citation)}{!citation.verified && ' · 引用未核实'}
        </span>)}
      </div>}
  </div>
}

function SummarySection({ title, items, view }: { title: string; items: SummaryItem[]; view?: MeetingView }) {
  if (!items.length) return null
  return <section className="summary-section">
    <h3>{title}</h3>
    <ul>{items.map((item, index) => <li key={index}><SummaryLine item={item} view={view} /></li>)}</ul>
  </section>
}

function ActionSection({ title, actions, view }: { title: string; actions: Summary['actions']; view?: MeetingView }) {
  if (!actions.length) return null
  return <section className="summary-section">
    <h3>{title}</h3>
    <ul>{actions.map(({ item, owner, due }, index) => <li key={index}>
      <SummaryLine item={item} view={view} />
      <div className="summary-action-meta">
        <span>负责人 {owner ?? '未指定'}</span><span>截止 {due ?? '未指定'}</span>
      </div>
    </li>)}</ul>
  </section>
}

function summaryItemKey(item: SummaryItem) {
  const citations = item.citations.map(source => [source.start_ms, source.end_ms, source.verified]).sort()
  return JSON.stringify([item.text, item.speaker ?? null, citations])
}

function SummaryContent({ summary, view }: { summary: Summary; view: MeetingView }) {
  const seen = new Set<string>()
  const distinct = (items: SummaryItem[]) => items.filter(item => {
    const key = summaryItemKey(item)
    if (!item.text.trim() || seen.has(key)) return false
    seen.add(key)
    return true
  })
  const overview = distinct(summary.overview)
  const decisions = distinct(summary.conclusions)
  const discussion = distinct([...summary.topics, ...summary.viewpoints])
  const questions = distinct(summary.open_questions)
  const actions = summary.actions.filter(({ item, owner, due }) => {
    const key = JSON.stringify([summaryItemKey(item), owner, due])
    if (!item.text.trim() || seen.has(key)) return false
    seen.add(key)
    return true
  })
  const original = [summary.overview, summary.topics, summary.viewpoints, summary.conclusions, summary.actions, summary.open_questions]
  const hasContent = [overview, decisions, actions, discussion, questions].some(items => items.length)

  return <div className="summary-content">
    {view.summary_error && <p className="muted">上次生成的纪要</p>}
    {summary.codex_fallback_model && <p className="muted">使用备选模型 <code>{summary.codex_fallback_model}</code> 生成</p>}
    {summary.title && summary.title !== view.meeting.title && <h3 className="summary-name">{summary.title}</h3>}
    <section className="summary-reading" aria-label="纪要正文">
      {overview.length > 0 && <div className="summary-lead">
        {overview.map(item => <SummaryLine key={summaryItemKey(item)} item={item} view={view} />)}
      </div>}
      <SummarySection title="决定" items={decisions} view={view} />
      <ActionSection title="后续行动" actions={actions} view={view} />
      <SummarySection title="讨论要点" items={discussion} view={view} />
      <SummarySection title="待确认" items={questions} view={view} />
      {!hasContent && <p className="muted">这份纪要没有正文。</p>}
    </section>
    {original.some(items => items.length) && <details className="summary-breakdown">
      <summary>查看完整纪要</summary>
      <SummarySection title="概要" items={summary.overview} />
      <SummarySection title="议题" items={summary.topics} />
      <SummarySection title="观点" items={summary.viewpoints} />
      <SummarySection title="结论" items={summary.conclusions} />
      <ActionSection title="待办" actions={summary.actions} />
      <SummarySection title="未决问题" items={summary.open_questions} />
    </details>}
  </div>
}

export function MeetingSummary({ view, enabled, pending, blocked, job, onGenerate, onCancel, onToggle }: {
  view: MeetingView
  enabled: boolean
  pending: boolean
  job: { started: number; stage: SummaryStage | null; cancelling: boolean } | null
  onGenerate: () => Promise<boolean>
  onCancel: () => void
  blocked: boolean
  onToggle: (enabled: boolean) => Promise<boolean>
}) {
  const dialog = useRef<HTMLDialogElement>(null)
  const { summary, summary_error: error, summary_error_detail: detail } = view

  function generate() {
    dialog.current?.close()
    void onGenerate()
  }

  return <section className="summary" aria-labelledby="summary-title">
    <div className="summary-header">
      <h2 id="summary-title">纪要</h2>
      <div className="summary-tools">
        <label className="checkbox"><input type="checkbox" checked={enabled} disabled={pending}
          onChange={event => void onToggle(event.target.checked)} />启用 Codex 纪要</label>
        {enabled && <button type="button" disabled={pending || blocked || job !== null || !view.segments.length}
          onClick={() => dialog.current?.showModal()}>
          {error ? '重试纪要' : summary ? '重新生成纪要' : '生成纪要'}
        </button>}
        {job && <button type="button" disabled={job.stage === null || job.cancelling} onClick={onCancel}>取消生成</button>}
      </div>
    </div>
    <p className={error && enabled && !job ? 'job-error' : 'muted'}>
      <span role="status">
        {!enabled ? '纪要功能已关闭' : job ? job.cancelling ? '正在取消生成…' : summaryStageLabel(job.stage ?? 'preflight') :
          error ? `待生成 · ${error}` : summary ? '已生成' :
            view.segments.length ? '待生成' : '待生成 · 请先生成转录稿'}
      </span>
      {job && <Elapsed started={job.started} />}
    </p>
    {enabled && !job && error && detail && <DiagnosticDetails label="查看错误详情" text={detail} />}
    <dialog ref={dialog} className="summary-dialog" aria-labelledby="summary-consent-title">
      <h3 id="summary-consent-title">确认生成纪要</h3>
      <p>转录文本（含发言人和时间戳）及已保存的手动笔记将通过 Codex 发送至云端推理。如仅使用订阅额度，请先确认额度可用、没有可用的付费 credits，且自动充值已关闭。音频不出本机。</p>
      <div className="summary-dialog-actions">
        <button type="button" className="quiet" onClick={() => dialog.current?.close()}>取消</button>
        <button type="button" className="primary" disabled={!enabled || pending || blocked}
          onClick={generate}>确认并生成</button>
      </div>
    </dialog>
    {summary && <SummaryContent summary={summary} view={view} />}
  </section>
}
