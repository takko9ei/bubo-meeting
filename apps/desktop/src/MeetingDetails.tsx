import { useEffect, useRef, useState, type CSSProperties, type FormEvent } from 'react'
import { api, timestamp, type AutomaticSpeaker, type MeetingView, type Participant, type Segment } from './api'
import { NameEditor } from './MeetingControls'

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

function ClusterChip({ cluster, person, view, disabled, run, onCorrect }: {
  cluster: AutomaticSpeaker
  person?: Participant
  view: MeetingView
  disabled: boolean
  run: Run
  onCorrect?: () => void
}) {
  const [action, setAction] = useState<'menu' | 'rename' | 'assign' | 'merge' | null>(null)
  const chip = useRef<HTMLDivElement>(null)
  const trigger = useRef<HTMLButtonElement>(null)
  const meeting = view.meeting.id
  const { label } = cluster
  const name = person?.name ?? cluster.name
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
      {action === 'menu' && <>
        <button type="button" onClick={() => setAction('rename')}>重命名为…</button>
        <button type="button" disabled={disabled || view.participants.length === 0}
          onClick={() => setAction('assign')}>指派给已有参会者</button>
        <button type="button" disabled={disabled || otherClusters.length === 0}
          onClick={() => setAction('merge')}>与另一说话人合并</button>
        {onCorrect && <button type="button" onClick={() => { close(); onCorrect() }}>仅改派本段</button>}
      </>}
      {action === 'rename' && <NameEditor label="发言人姓名" name={name} maxLength={100} pending={disabled}
        onSave={value => change(() => api.renameSpeaker(meeting, label, value))} onCancel={close} />}
      {action === 'assign' && <label>
        指派给已有参会者
        <select autoFocus value={person?.id ?? ''} disabled={disabled}
          onChange={event => {
            const participant = participantValue(event.target.value)
            void change(() => api.assignSpeaker(meeting, label, participant))
          }}>
          <option value="" disabled>选择参会者</option>
          {person && <option value="none">取消指派</option>}
          <ParticipantOptions participants={view.participants} />
        </select>
      </label>}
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
        <button type="submit" disabled={disabled}>合并</button>
        <button className="quiet" type="button" onClick={close}>取消</button>
      </form>}
    </div>}
  </div>
}

function resolvedSpeaker(view: MeetingView, speaker: Segment['speaker']) {
  return typeof speaker === 'string' ? view.speaker_mappings[speaker] ?? speaker : speaker
}

export const transcriptTurnId = (meeting: number, index: number) => `transcript-${meeting}-turn-${index}`

export function Transcript({ view, disabled, run }: { view: MeetingView; disabled: boolean; run: Run }) {
  const [editing, setEditing] = useState<number | null>(null)
  const people = new Map(view.participants.map(person => [person.id, person]))
  const clusters = new Map(view.automatic_speakers.map(cluster => [cluster.label, cluster]))
  return <section className="transcript" aria-labelledby="transcript-title">
    <h2 id="transcript-title">转录稿</h2>
    {view.segments.length === 0 && <p className="muted empty-transcript">
      {view.audio.chunks.length > 0 ? '处理完成后，转录稿会显示在这里。' : '录音或导入 WAV 后即可生成转录稿。'}
    </p>}
    {view.segments.map((segment, index) => {
      const speaker = resolvedSpeaker(view, segment.speaker)
      const person = typeof speaker === 'number' ? people.get(speaker) : undefined
      const cluster = typeof segment.speaker === 'string' ? clusters.get(segment.speaker) : undefined
      const toggleCorrection = () => setEditing(editing === index ? null : index)
      return <article id={transcriptTurnId(view.meeting.id, index)} className="turn" tabIndex={-1}
        aria-label={`转录片段 ${timestamp(segment.start_ms)}，${segment.speaker_name}`}
        key={`${segment.start_ms}-${segment.end_ms}-${index}`}>
        <div className="turn-heading">
          <time>{timestamp(segment.start_ms)}</time>
          {cluster ?
            <ClusterChip cluster={cluster} person={person} view={view} disabled={disabled} run={run} onCorrect={toggleCorrection} /> :
            <button className={`speaker-button ${person ? 'assigned-speaker' : ''}`} style={speakerStyle(person?.color)}
              type="button" aria-label={`改派 ${timestamp(segment.start_ms)} 的发言人`}
              aria-expanded={editing === index} onClick={toggleCorrection} disabled={disabled}>
              {segment.speaker_name}<span aria-hidden="true">⌄</span>
            </button>}
          {cluster && !person && <span className="assign-hint">点击指派</span>}
          {segment.uncertain && <span className="uncertain">不确定</span>}
        </div>
        {editing === index && <label className="segment-editor">
          改派发言人
          <select value="" disabled={disabled} onChange={async event => {
            const value = participantValue(event.target.value)
            if (await run(() => api.correctSegment(view.meeting.id, segment, value), true)) setEditing(null)
          }}>
            <option value="" disabled>选择参会者</option>
            <option value="none">未标记</option>
            <ParticipantOptions participants={view.participants} />
          </select>
        </label>}
        <p>{segment.text}</p>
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
      aria-label={`重命名 ${person.name}`} style={speakerStyle(person.color)} onClick={() => setEditing(true)}>
      {person.name}<span aria-hidden="true">⌄</span>
    </button>
}

export function Participants({ view, pending, correctionsDisabled, run }: {
  view: MeetingView; pending: boolean; correctionsDisabled: boolean; run: Run
}) {
  const meeting = view.meeting.id
  const unassigned = view.automatic_speakers.filter(cluster => view.speaker_mappings[cluster.label] == null)
  const counts = new Map<string | number, number>()
  for (const segment of view.segments) {
    const key = resolvedSpeaker(view, segment.speaker)
    if (key !== null) counts.set(key, (counts.get(key) ?? 0) + 1)
  }

  return <section className="people" aria-labelledby="people-title">
    <h2 id="people-title">发言人</h2>
    {(view.participants.length > 0 || unassigned.length > 0) && <ul className="participant-list">
      {view.participants.map(person => <li className="participant-row" key={person.id} style={speakerStyle(person.color)}>
        <span className="speaker-dot" aria-hidden="true" />
        <ParticipantName person={person} meeting={meeting} disabled={pending} run={run} />
        <span className="speaker-source">{person.source === 'auto' ? '自动' : '手动'}</span>
        <span className="segment-count">{counts.get(person.id) ?? 0} 段</span>
      </li>)}
      {unassigned.map(cluster => <li className="participant-row" key={cluster.label}>
        <span className="speaker-dot unassigned-dot" aria-hidden="true" />
        <ClusterChip cluster={cluster} view={view} disabled={correctionsDisabled} run={run} />
        <span className="speaker-source">自动</span>
        <span className="segment-count">{counts.get(cluster.label) ?? 0} 段</span>
      </li>)}
    </ul>}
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
