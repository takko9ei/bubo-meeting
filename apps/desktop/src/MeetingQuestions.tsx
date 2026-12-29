import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from 'react'
import { timestamp, type MeetingQuestion, type MeetingView, type QuestionRequest, type Segment, type SelectedPassage } from './api'
import { focusTranscriptTurn, resolveQuestionSource, samePassage } from './transcriptSources'

const MAX_PASSAGES = 12
const MAX_BYTES = 12 * 1024

function newRequestId() {
  const hex = Array.from(crypto.getRandomValues(new Uint8Array(16)), byte => byte.toString(16).padStart(2, '0')).join('')
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`
}

function Citation({ source, view }: { source: Segment; view: MeetingView }) {
  const current = resolveQuestionSource(view.segments, source)
  return <div className="question-source-meta">
    {current.status === 'stale' ? <span className="muted">转录已更新 · 历史引用</span> :
      <button className="quiet summary-jump" type="button" onClick={() => focusTranscriptTurn(view.meeting.id, current.index)}
        aria-label={`跳到转录 ${timestamp(source.start_ms)}`}>跳到转录 · {timestamp(source.start_ms)}</button>}
    {current.status === 'verified' && <span className="muted">{current.speaker}</span>}
    {current.status === 'ambiguous' && <span className="muted">发言人归属不确定</span>}
    {current.status === 'changed' && <span className="muted">发言人归属已更新</span>}
  </div>
}

function SavedAnswer({ entry, view }: { entry: MeetingQuestion; view: MeetingView }) {
  const { status, sources, conflicting } = entry.answer
  const points = status === 'answered' ? (entry.answer.points ?? []).flatMap(point => {
    const source = sources[point.source_index]
    return source ? [{ text: point.text, source }] : []
  }) : []
  const fallback = conflicting ? '所选转录对日期有不同说法，无法确认最终日期。' :
    status === 'insufficient' ? '所选转录里没有足够依据回答这个问题。' : '相关转录原文'
  const quotes = sources.length > 0 && <ol className="question-evidence">
    {sources.map((source, index) => <li key={index}>
      <blockquote>{source.text}</blockquote>
      <Citation source={source} view={view} />
    </li>)}
  </ol>

  return <li className="question-entry">
    <h3>{entry.question}</h3>
    {points.length > 0 ? <>
      <ul className="question-points" aria-label="整理结果">
        {points.map(({ text, source }, index) => <li key={index}>
          <p>{text}</p>
          <Citation source={source} view={view} />
        </li>)}
      </ul>
      <details className="question-full-quotes">
        <summary>查看完整引用</summary>
        {quotes}
      </details>
    </> : <>
      <p>{fallback}</p>
      {quotes}
    </>}
  </li>
}

export function MeetingQuestions({ view, asking, blocked, onAsk }: {
  view: MeetingView
  asking: boolean
  blocked: boolean
  onAsk: (request: QuestionRequest) => Promise<void>
}) {
  const [question, setQuestion] = useState('')
  const [query, setQuery] = useState('')
  const [selection, setSelection] = useState<SelectedPassage[]>([])
  const [selectionChanged, setSelectionChanged] = useState(false)
  const [consent, setConsent] = useState(false)
  const [error, setError] = useState('')
  const [feedback, setFeedback] = useState('')
  const requestId = useRef<string | null>(null)
  const inFlight = useRef(false)
  const history = view.questions ?? []
  // A new transcript may reuse an index or drop it entirely. Never transfer a check
  // to different text, even for the render before the draft is reconciled.
  const selected = useMemo(() => selection.filter(source => {
    const turn = view.segments[source.index]
    return turn && samePassage(source, turn)
  }), [selection, view.segments])
  const stale = selected.length !== selection.length
  const bytes = new TextEncoder().encode(selected.map(source => source.text).join('')).byteLength
  const overLimit = bytes > MAX_BYTES
  const matches = view.segments.flatMap((turn, index) =>
    !query.trim() || turn.text.toLocaleLowerCase().includes(query.trim().toLocaleLowerCase()) ||
      timestamp(turn.start_ms).includes(query.trim()) || selected.some(source => source.index === index)
      ? [{ turn, index }] : [])

  const resetConsent = useCallback(() => {
    requestId.current = null
    setConsent(false)
    setError('')
    setFeedback('')
  }, [])

  useEffect(() => {
    if (!stale) return
    setSelection(selected)
    setSelectionChanged(true)
    setQuery('')
    resetConsent()
  }, [stale, selected, resetConsent])

  async function ask(event: FormEvent) {
    event.preventDefault()
    if (inFlight.current || blocked || !consent || stale || overLimit || !selected.length || !question.trim()) return
    inFlight.current = true
    setSelectionChanged(false)
    setError('')
    setFeedback('')
    setConsent(false)
    requestId.current ??= newRequestId()
    try {
      await onAsk({ request_id: requestId.current, question: question.trim(), passages: selected, consent: true })
      setQuestion('')
      setSelection([])
      setQuery('')
      setFeedback('回答已保存。')
      requestId.current = null
    } catch (reason) {
      setError(typeof reason === 'string' ? reason : '问答未完成，请重试。')
    } finally {
      inFlight.current = false
    }
  }

  return <section className="meeting-questions" aria-labelledby="meeting-questions-title">
    <details open={history.length ? true : undefined}>
      <summary id="meeting-questions-title">问这场会议</summary>
      {view.segments.length === 0 ? <p className="muted">有转录稿后即可提问。</p> :
        <form onSubmit={ask}>
          <label className="question-field">问题
            <textarea value={question} rows={2} maxLength={400}
              placeholder="会上关于周五是怎么讲的？整理一下"
              disabled={asking} onChange={event => { setQuestion(event.target.value); resetConsent() }} />
          </label>
          {selectionChanged && <p className="question-selection-notice muted" role="status" id="question-selection-notice">
            转录已更新。已取消勾选变动的片段，请核对选段后重新确认发送。
          </p>}
          <details className="question-passage-picker" onKeyDown={event => {
            if (event.key !== 'Escape' || event.nativeEvent.isComposing || !event.currentTarget.open) return
            event.preventDefault()
            const picker = event.currentTarget
            picker.open = false
            picker.querySelector('summary')?.focus()
          }}>
            <summary aria-describedby={selectionChanged ? 'question-selection-notice' : undefined}>
              {selectionChanged ? '核对转录片段' : '选择转录片段'}{selected.length ? ` · 已选 ${selected.length} 段` : ''}
            </summary>
            <label className="question-field">查找本场转录
              <input type="search" value={query} onChange={event => setQuery(event.target.value)} />
            </label>
            <p className="muted">按 Esc 收起选段并返回标题。</p>
            <fieldset className="question-passages" disabled={asking}>
              <legend className="sr-only">发送给 Codex 的片段</legend>
              {matches.length === 0 && <p className="muted">没有匹配的片段。</p>}
              {matches.map(({ turn, index }) => {
                const checked = selected.some(source => source.index === index)
                return <label key={index}>
                  <input type="checkbox" checked={checked} disabled={!checked && selected.length >= MAX_PASSAGES}
                    onChange={() => {
                      setSelectionChanged(false)
                      setSelection(checked ? selected.filter(source => source.index !== index) :
                        [...selected, { index, start_ms: turn.start_ms, end_ms: turn.end_ms, text: turn.text }])
                      resetConsent()
                    }} />
                  <span><time>{timestamp(turn.start_ms)}</time> {turn.text}</span>
                </label>
              })}
            </fieldset>
          </details>
          {overLimit && <p className="job-error">所选片段超过 12 KiB，请减少后再发送。</p>}
          <label className="question-consent">
            <input type="checkbox" checked={consent && !stale}
              disabled={asking || stale || overLimit || !question.trim() || !selected.length}
              onChange={event => setConsent(event.target.checked)} />
            <span>同意将本次问题和已选转录文字发送给 Codex 的 ChatGPT 云端推理。音频和其他会议资料留在本机。</span>
          </label>
          <div className="question-actions">
            <button type="submit" disabled={asking || blocked || !consent || stale || overLimit ||
              !selected.length || !question.trim()}>{error ? '重试问题' : '发送问题'}</button>
            {(asking || feedback) && <span role="status" className="muted">{asking ? '正在查找会议依据…' : feedback}</span>}
          </div>
          {error && <p className="job-error" role="alert">{error}</p>}
        </form>}
      {history.length > 0 && <ol className="question-history">
        {history.map(entry => <SavedAnswer key={entry.id} entry={entry} view={view} />)}
      </ol>}
    </details>
  </section>
}
