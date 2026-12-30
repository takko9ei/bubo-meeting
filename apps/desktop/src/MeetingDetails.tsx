import { useEffect, useRef, useState, type CSSProperties, type FormEvent } from 'react'
import { api, timestamp, type AutomaticSpeaker, type MeetingView, type Participant, type Segment } from './api'
import { NameEditor } from './MeetingControls'
import { transcriptTurnId } from './transcriptSources'

type Run = (task: () => Promise<unknown>, refresh?: boolean) => Promise<boolean>

function ParticipantOptions({ participants }: { participants: Participant[] }) {
  return participants.map(person => <option key={person.id} value={person.id}>{person.name}</option>)
}

function participantValue(value: string) {
  return value === 'none' ? null : Number(value)
}

function speakerStyle(color?: string) {
  return { '--speaker-color': color ?? 'var(--muted)' } as CSSProperties
}

function ClusterChip({ cluster, person, view, disabled, run }: {
  cluster: AutomaticSpeaker
  person?: Participant
  view: MeetingView
  disabled: boolean
  run: Run
}) {
  const [action, setAction] = useState<'menu' | 'rename' | 'assign' | 'merge' | null>(null)
  const chip = useRef<HTMLDivElement>(null)
  const trigger = useRef<HTMLButtonElement>(null)
  const meeting = view.meeting.id
  const { label } = cluster
  const name = person ? `${cluster.name} · ${person.name}` : cluster.name
  const otherClusters = view.automatic_speakers.filter(other => other.label !== label)

  useEffect(() => {
    if (!action) return
    function outside(event: PointerEvent) {
      if (event.target instanceof Node && !chip.current?.contains(event.target)) setAction(null)
    }
    document.addEventListener('pointerdown', outside)
    return () => document.removeEventListener('pointerdown', outside)
  }, [action])

  function close() {
    setAction(null)
    trigger.current?.focus()
  }

  async function change(task: () => Promise<unknown>) {
    if (await run(task, true)) close()
  }

  return <div className="cluster-chip" ref={chip} onKeyDown={event => {
    if (action && event.key === 'Escape' && !event.nativeEvent.isComposing) {
      event.preventDefault()
      close()
    }
  }} onBlur={event => {
    if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget)) setAction(null)
  }}>
    <button type="button" ref={trigger} className={`speaker-button ${person ? 'assigned-speaker' : 'anonymous-speaker'}`}
      style={speakerStyle(person?.color)} aria-expanded={action !== null} disabled={disabled}
      onClick={() => setAction(action ? null : 'menu')}>
      {name}<span aria-hidden="true">⌄</span>
    </button>
    {action && <div className="speaker-popover">
      <p className="speaker-scope">本次会议 · 此分组的所有段</p>
      {action === 'menu' && <>
        {!person && <button type="button" onClick={() => setAction('rename')}>为此分组命名…</button>}
        <button type="button" disabled={disabled || view.participants.length === 0}
          onClick={() => setAction('assign')}>将此分组指派给…</button>
        <button type="button" disabled={disabled || otherClusters.length === 0}
          onClick={() => setAction('merge')}>合并到另一个分组…</button>
      </>}
      {action === 'rename' && <NameEditor label="发言人姓名" name={cluster.name} maxLength={100} pending={disabled}
        onSave={value => change(() => api.renameSpeaker(meeting, label, value))} onCancel={close} />}
      {action === 'assign' && <form onSubmit={event => {
        event.preventDefault()
        const value = String(new FormData(event.currentTarget).get('participant'))
        if (value) void change(() => api.assignSpeaker(meeting, label, participantValue(value)))
      }}>
        <label>指派此分组
          <select autoFocus name="participant" defaultValue={person?.id ?? ''} required disabled={disabled}>
            <option value="" disabled>选择参会者</option>
            {person && <option value="none">取消指派</option>}
            <ParticipantOptions participants={view.participants} />
          </select>
        </label>
        <button type="submit" disabled={disabled}>保存指派</button>
        <button className="quiet" type="button" onClick={close}>取消</button>
      </form>}
      {action === 'merge' && <form onSubmit={event => {
        event.preventDefault()
        const target = String(new FormData(event.currentTarget).get('target'))
        if (target) void change(() => api.mergeSpeakers(meeting, label, target))
      }}>
        <label>合并到
          <select autoFocus name="target" defaultValue="" required disabled={disabled}>
            <option value="" disabled>选择说话人</option>
            {otherClusters.map(other => {
              const assigned = view.participants.find(person => person.id === view.speaker_mappings[other.label])
              return <option key={other.label} value={other.label}>
                {assigned ? `${assigned.name}（${other.name}）` : other.name}
              </option>
            })}
          </select>
        </label>
        <button type="submit" disabled={disabled}>合并此分组</button>
        <button className="quiet" type="button" onClick={close}>取消</button>
      </form>}
    </div>}
  </div>
}

function resolvedSpeaker(view: MeetingView, speaker: Segment['speaker']) {
  return typeof speaker === 'string' ? view.speaker_mappings[speaker] ?? speaker : speaker
}

function SegmentEditor({ id, view, segment, disabled, run, close }: {
  id: string; view: MeetingView; segment: Segment; disabled: boolean; run: Run; close: (saved: boolean) => void
}) {
  const people = view.participants
  const [creating, setCreating] = useState(!people.length)
  const [name, setName] = useState('')
  const [choice, setChoice] = useState(people.length ? '' : 'none')
  const [failed, setFailed] = useState(false)
  const trimmed = name.trim()
  const duplicate = creating && people.some(person => person.name.trim() === trimmed)
  const ready = creating ? !!trimmed && !duplicate : choice === 'none' || people.some(person => String(person.id) === choice)
  const field = id + '-field'

  useEffect(() => {
    if (failed && !disabled) document.getElementById(field)?.focus()
  }, [disabled, failed, field])

  async function save(event: FormEvent) {
    event.preventDefault()
    if (!ready || disabled) return
    setFailed(false)
    const saved = await run(() => creating
      ? api.nameSegment(view.meeting.id, segment, trimmed)
      : api.correctSegment(view.meeting.id, segment, participantValue(choice)), true)
    if (saved) close(true)
    else setFailed(true)
  }

  return <form className="segment-editor" id={id} onSubmit={save} onKeyDown={event => {
    if (event.key === 'Escape' && !event.nativeEvent.isComposing && !disabled) {
      event.preventDefault()
      close(false)
    }
  }}>
    <div className="segment-field-heading">
      <label htmlFor={field}>{creating ? '这一段的新发言人' : '这一段的发言人'}</label>
      <button className="quiet" type="button" disabled={disabled} onClick={() => {
        setFailed(false)
        setCreating(!creating)
      }}>{creating ? (people.length ? '从名单选择' : '设为未知') : '添加新发言人'}</button>
    </div>
    <div className="segment-field-row">
      {creating
        ? <input autoFocus id={field} value={name} placeholder="输入姓名或称呼" required maxLength={100}
            autoComplete="off" disabled={disabled} aria-invalid={duplicate} aria-describedby={id + '-hint'}
            onChange={event => setName(event.target.value)} />
        : <select autoFocus id={field} value={choice} required disabled={disabled} onChange={event => setChoice(event.target.value)}>
            <option value="" disabled>选择发言人</option>
            <option value="none">设为未知</option>
            <ParticipantOptions participants={people} />
          </select>}
      <button className="primary" type="submit" disabled={disabled || !ready}>保存这一段</button>
      <button type="button" className="quiet" disabled={disabled} onClick={() => close(false)}>取消</button>
    </div>
    {creating && <span id={id + '-hint'} role="status" className={duplicate ? 'danger' : 'muted'}>
      {duplicate ? '名单里已有同名发言人。请从名单选择，或换个称呼。' : '姓名会加入本场名单。撤销只恢复这一段的归属。'}
    </span>}
    {failed && <span role="alert" className="danger">未能保存。请核对后重试。</span>}
  </form>
}

export function Transcript({ view, disabled, run }: { view: MeetingView; disabled: boolean; run: Run }) {
  const [editing, setEditing] = useState<number | null>(null)
  const trigger = useRef<HTMLButtonElement | null>(null)
  const heading = useRef<HTMLHeadingElement>(null)
  const [feedback, setFeedback] = useState('')
  const people = new Map(view.participants.map(person => [person.id, person]))
  const undo = view.speaker_undo
  const overlappingSegments = new Set<number>()
  const ordered = view.segments.map((segment, index) => ({ segment, index }))
    .sort((left, right) => left.segment.start_ms - right.segment.start_ms)
  let previousEnd = 0
  ordered.forEach(({ segment, index }, position) => {
    if (previousEnd > segment.start_ms || (ordered[position + 1]?.segment.start_ms ?? Infinity) < segment.end_ms) {
      overlappingSegments.add(index)
    }
    previousEnd = Math.max(previousEnd, segment.end_ms)
  })

  function closeCorrection(saved: boolean) {
    setEditing(null)
    if (saved) {
      heading.current?.focus({ preventScroll: true })
      setFeedback('已保存这一段的发言人。')
    } else {
      trigger.current?.focus()
    }
  }

  return <section className="transcript" aria-labelledby="transcript-title">
    <header className="transcript-heading">
      <h2 id="transcript-title" tabIndex={-1} ref={heading}>转录稿</h2>
      {view.segments.length > 0 && <a href="#people-title">管理整场发言人</a>}
    </header>
    {view.segments.length > 0 && <p id="speaker-review-scope" className="muted transcript-review-help">
      逐段修正会保存并在重开后保留。最近一次逐段修正可在本次打开应用期间撤销。
    </p>}
    {(feedback || undo) && <div className="speaker-edit-status">
      <span role="status">{feedback || (undo && `最近修正 · ${timestamp(undo.start_ms)}`)}</span>
      {undo && <button type="button" className="quiet" disabled={disabled} aria-describedby="speaker-review-scope" onClick={async () => {
        if (await run(() => api.undoSegmentCorrection(view.meeting.id), true)) {
          heading.current?.focus({ preventScroll: true })
          setFeedback('已恢复这一段原来的发言人。')
        }
      }}>撤销最近一次逐段修正</button>}
    </div>}
    {view.segments.length === 0 && <p className="muted empty-transcript">
      {view.audio.chunks.length > 0 ? '处理完成后，转录稿会显示在这里。' : '录音或导入 WAV 后即可生成转录稿。'}
    </p>}
    {view.segments.map((segment, index) => {
      const speaker = resolvedSpeaker(view, segment.speaker)
      const person = typeof speaker === 'number' ? people.get(speaker) : undefined
      const name = person?.name ?? (segment.speaker === null ? '未知发言人' : segment.speaker_name)
      const overlapping = overlappingSegments.has(index)
      const time = timestamp(segment.start_ms)
      const editorId = `${transcriptTurnId(view.meeting.id, index)}-editor`
      return <article id={transcriptTurnId(view.meeting.id, index)} className="turn" tabIndex={-1}
        aria-label={`转录片段 ${time}，${name}`} key={`${segment.start_ms}-${segment.end_ms}-${index}`}>
        <div className="turn-heading">
          <time>{time}</time>
          <span className={`turn-speaker ${person ? 'named-speaker' : ''}`} style={speakerStyle(person?.color)}>
            {name}
          </span>
          {(segment.uncertain || segment.speaker === null) && <span className="uncertain">不确定</span>}
          {!overlapping && <button className="quiet segment-trigger" type="button" aria-label={`只改这一段的发言人 ${time}`}
            aria-expanded={editing === index} aria-controls={editing === index ? editorId : undefined} disabled={disabled}
            onClick={event => {
              trigger.current = event.currentTarget
              setEditing(editing === index ? null : index)
            }}>只改这一段</button>}
        </div>
        <p>{segment.text}</p>
        {overlapping && <small className="muted">时间与邻段重叠。为保护邻段的归属，暂不能逐段修正。可在手动笔记记录疑问。</small>}
        {editing === index && !overlapping && <SegmentEditor id={editorId} view={view}
          segment={segment} disabled={disabled} run={run} close={closeCorrection} />}
      </article>
    })}
  </section>
}

function ParticipantName({ person, meeting, disabled, run }: { person: Participant; meeting: number; disabled: boolean; run: Run }) {
  const [editing, setEditing] = useState(false)
  return editing ?
    <NameEditor label="发言人姓名" name={person.name} maxLength={100} pending={disabled}
      onSave={async name => {
        if (await run(() => api.renameParticipant(meeting, person.id, name), true)) setEditing(false)
      }} onCancel={() => setEditing(false)} /> :
    <button className="speaker-button participant-name" type="button" disabled={disabled}
      aria-label={`在本次会议重命名 ${person.name}`} style={speakerStyle(person.color)} onClick={() => setEditing(true)}>
      {person.name}<span aria-hidden="true">⌄</span>
    </button>
}

export function Participants({ view, pending, correctionsDisabled, run }: {
  view: MeetingView; pending: boolean; correctionsDisabled: boolean; run: Run
}) {
  const meeting = view.meeting.id
  const counts = new Map<string | number, number>()
  const clusterCounts = new Map<string, number>()
  for (const segment of view.segments) {
    const key = resolvedSpeaker(view, segment.speaker)
    if (key !== null) counts.set(key, (counts.get(key) ?? 0) + 1)
    if (typeof segment.speaker === 'string') clusterCounts.set(segment.speaker, (clusterCounts.get(segment.speaker) ?? 0) + 1)
  }

  return <section className="people" aria-labelledby="people-title">
    <h2 id="people-title" tabIndex={-1}>本次会议的发言人</h2>
    {view.participants.length > 0 && <ul className="participant-list">
      {view.participants.map(person => <li className="participant-row" key={person.id} style={speakerStyle(person.color)}>
        <span className="speaker-dot" aria-hidden="true" />
        <ParticipantName person={person} meeting={meeting} disabled={pending} run={run} />
        <span className="speaker-source">{person.source === 'auto' ? '自动' : '手动'}</span>
        <span className="segment-count">{counts.get(person.id) ?? 0} 段</span>
      </li>)}
    </ul>}
    {view.automatic_speakers.length > 0 && <details className="automatic-speaker-groups">
      <summary>自动分组</summary>
      <ul className="participant-list">
        {view.automatic_speakers.map(cluster => <li className="participant-row" key={cluster.label}>
          <span className="speaker-dot unassigned-dot" aria-hidden="true" />
          <ClusterChip cluster={cluster} person={view.participants.find(person => person.id === view.speaker_mappings[cluster.label])}
            view={view} disabled={correctionsDisabled} run={run} />
          <span className="segment-count">{clusterCounts.get(cluster.label) ?? 0} 段</span>
        </li>)}
      </ul>
    </details>}
    <form className="inline-form" onSubmit={async event => {
      event.preventDefault()
      const form = event.currentTarget
      const name = String(new FormData(form).get('name')).trim()
      if (name && await run(() => api.addParticipant(meeting, name), true)) form.reset()
    }}>
      <input name="name" aria-label="新发言人姓名" placeholder="姓名" required maxLength={100} />
      <button disabled={pending}>添加</button>
    </form>
  </section>
}

export function Notes({ view, pending, run }: { view: MeetingView; pending: boolean; run: Run }) {
  const [saved, setSaved] = useState(view.notes.filter(note => note.at_ms === null).map(note => note.text).join('\n\n'))
  const [text, setText] = useState(saved)
  const dirty = text.trim() !== '' ? text !== saved : saved !== ''
  async function save(event: FormEvent) {
    event.preventDefault()
    const next = text.trim() ? text : ''
    if (dirty && await run(() => api.saveNotes(view.meeting.id, next), true)) setSaved(next)
  }
  return <section aria-labelledby="notes-title">
    <h2 id="notes-title">手动笔记</h2>
    {view.notes.filter(note => note.at_ms !== null).map((note, index) =>
      <p className="timed-note" key={index}><time>{timestamp(note.at_ms!)}</time> {note.text}</p>)}
    <form onSubmit={save}>
      <textarea aria-label="手动笔记" placeholder="记下要点、疑问和后续事项…" value={text}
        onChange={event => setText(event.target.value)} rows={7} />
      <div className="notes-footer">
        {dirty && <span className="muted">有未保存的笔记</span>}
        <button disabled={pending || !dirty}>保存笔记</button>
      </div>
    </form>
  </section>
}
