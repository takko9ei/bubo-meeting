import { useState, type FormEvent } from 'react'
import { api, speakerLabel, timestamp, type MeetingView, type Participant } from './api'

type Run = (task: () => Promise<unknown>, refresh?: boolean) => Promise<boolean>
type ParticipantOption = { id: number; name: string }

function ParticipantOptions({ participants }: { participants: ParticipantOption[] }) {
  return participants.map(person => <option key={person.id} value={person.id}>{person.name}</option>)
}

function participantValue(value: string) {
  return value === 'none' ? null : Number(value)
}

export function Transcript({ view, disabled, run }: { view: MeetingView; disabled: boolean; run: Run }) {
  const [editing, setEditing] = useState<number | null>(null)
  return <section className="transcript" aria-labelledby="transcript-title">
    <h2 id="transcript-title">转录稿</h2>
    {view.segments.length === 0 && <p className="muted empty-transcript">
      {view.audio.chunks.length > 0 ? '处理完成后，转录稿会显示在这里。' : '录音或导入 WAV 后即可生成转录稿。'}
    </p>}
    {view.segments.map((segment, index) => <article className="turn" key={`${segment.start_ms}-${segment.end_ms}-${index}`}>
      <div className="turn-heading">
        <time>{timestamp(segment.start_ms)}</time>
        <button className="speaker-button" type="button" aria-label={`改派 ${timestamp(segment.start_ms)} 的发言人`}
          aria-expanded={editing === index} onClick={() => setEditing(editing === index ? null : index)} disabled={disabled}>
          {segment.speaker_name}<span aria-hidden="true">⌄</span>
        </button>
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
    </article>)}
  </section>
}

function ParticipantName({ person, meeting, disabled, run }: { person: Participant; meeting: number; disabled: boolean; run: Run }) {
  const [editing, setEditing] = useState(false)
  if (!editing) return <li className="participant-row">
    <span>{person.shortcut !== null && <kbd>{person.shortcut}</kbd>}{person.name}</span>
    <button className="quiet" type="button" disabled={disabled} onClick={() => setEditing(true)}>改名</button>
  </li>
  return <li><form className="inline-form" onSubmit={async event => {
    event.preventDefault()
    const name = String(new FormData(event.currentTarget).get('name')).trim()
    if (name && await run(() => api.renameParticipant(meeting, person.id, name), true)) setEditing(false)
  }}>
    <input name="name" aria-label="参会者姓名" defaultValue={person.name} required maxLength={100} />
    <button disabled={disabled}>保存</button>
    <button className="quiet" type="button" onClick={() => setEditing(false)}>取消</button>
  </form></li>
}

export function Participants({ view, pending, correctionsDisabled, run }: {
  view: MeetingView; pending: boolean; correctionsDisabled: boolean; run: Run
}) {
  const [mergeSource, setMergeSource] = useState('')
  const [mergeTarget, setMergeTarget] = useState('')
  const meeting = view.meeting.id
  const labels = [...new Set(view.diarization_intervals.map(interval => interval.speaker_label))].sort()
  const source = labels.includes(mergeSource) ? mergeSource : ''
  const target = labels.includes(mergeTarget) && mergeTarget !== source ? mergeTarget : ''

  return <section className="people" aria-labelledby="people-title">
    <h2 id="people-title">参会者</h2>
    {view.participants.length > 0 && <ul className="participant-list">
      {view.participants.map(person => <ParticipantName key={person.id} person={person} meeting={meeting} disabled={pending} run={run} />)}
    </ul>}
    <form className="inline-form" onSubmit={async event => {
      event.preventDefault()
      const form = event.currentTarget
      const name = String(new FormData(form).get('name')).trim()
      if (name && await run(() => api.addParticipant(meeting, name), true)) form.reset()
    }}>
      <input name="name" aria-label="新参会者姓名" placeholder="姓名" required maxLength={100} />
      <button disabled={pending}>添加</button>
    </form>
    {labels.length > 0 && <section className="speaker-mapping" aria-labelledby="mapping-title">
      <h3 id="mapping-title">自动说话人映射</h3>
      {labels.map(label => <label className="mapping-row" key={label}>
        <span>{speakerLabel(label)}</span>
        <select value={view.speaker_mappings[label] ?? 'none'} disabled={correctionsDisabled}
          onChange={event => run(() => api.mapSpeaker(meeting, label, participantValue(event.target.value)), true)}>
          <option value="none">未映射</option>
          <ParticipantOptions participants={view.participants} />
        </select>
      </label>)}
      {labels.length > 1 && <form className="merge-form" onSubmit={async event => {
        event.preventDefault()
        if (await run(() => api.mergeSpeakers(meeting, source, target), true)) {
          setMergeSource('')
          setMergeTarget('')
        }
      }}>
        <label>合并说话人
          <select value={source} onChange={event => setMergeSource(event.target.value)} disabled={correctionsDisabled}>
            <option value="">选择来源</option>
            {labels.map(label => <option key={label} value={label}>{speakerLabel(label)}</option>)}
          </select>
        </label>
        <label>并入
          <select value={target} onChange={event => setMergeTarget(event.target.value)} disabled={correctionsDisabled || !source}>
            <option value="">选择目标</option>
            {labels.filter(label => label !== source).map(label => <option key={label} value={label}>{speakerLabel(label)}</option>)}
          </select>
        </label>
        <button disabled={correctionsDisabled || !source || !target}>合并</button>
      </form>}
    </section>}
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
