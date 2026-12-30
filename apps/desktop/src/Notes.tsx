import { useCallback, useEffect, useImperativeHandle, useRef, useState, type Ref } from 'react'
import { api, timestamp, type MeetingView } from './api'

export type NoteEditor = {
  meeting: number
  dirty: () => boolean
  save: () => Promise<boolean>
  prepareClose: () => Promise<boolean>
  focus: () => void
}

// The parent keys the editor by meeting. Refreshes of that same meeting must
// never reinitialize the buffer from a potentially older open_meeting response.
export function Notes({ view, ref }: { view: MeetingView; ref: Ref<NoteEditor> }) {
  const meeting = view.meeting.id
  const input = useRef<HTMLTextAreaElement>(null)
  const [text, setText] = useState(() => view.notes.filter(n => n.at_ms === null).map(n => n.text).join('\n\n'))
  const draft = useRef(text)
  const saved = useRef(text)
  const writing = useRef<Promise<boolean> | null>(null)
  const [status, setStatus] = useState<'idle' | 'dirty' | 'saving' | 'saved' | 'failed'>('idle')
  const [composing, setComposing] = useState(false)
  const inComposition = useRef(false)
  const [closeStatus, setCloseStatus] = useState<'idle' | 'saving' | 'cancelled' | 'composing'>('idle')
  const cancelClose = useRef(false)

  const save = useCallback(() => {
    if (inComposition.current) return Promise.resolve(false)
    if (writing.current) return writing.current
    if (draft.current === saved.current) return Promise.resolve(true)
    setStatus('saving')
    // One writer per editor. An older acknowledgement only commits its own
    // snapshot. Navigation and export wait for edits made during that write too.
    async function drain() {
      try {
        while (inComposition.current || draft.current !== saved.current) {
          if (inComposition.current) {
            setStatus('dirty')
            return false
          }
          const snapshot = draft.current
          await api.saveNotes(meeting, snapshot)
          saved.current = snapshot
        }
        setStatus('saved')
        return true
      } catch {
        setStatus(draft.current === saved.current ? 'idle' : 'failed')
        return false
      }
    }
    writing.current = drain().finally(() => { writing.current = null })
    return writing.current
  }, [meeting])

  useImperativeHandle(ref, () => ({
    meeting, save,
    async prepareClose() {
      if (inComposition.current) {
        setCloseStatus('composing')
        return false
      }
      cancelClose.current = false
      setCloseStatus('saving')
      const ready = await save()
      const proceed = ready && !cancelClose.current && !inComposition.current
      setCloseStatus(proceed ? 'idle' : inComposition.current ? 'composing' : 'cancelled')
      return proceed
    },
    dirty: () => inComposition.current || !!writing.current || saved.current !== draft.current,
    focus: () => input.current?.focus(),
  }), [meeting, save])

  useEffect(() => {
    if (status !== 'dirty' || composing) return
    const timer = window.setTimeout(() => void save(), 700)
    return () => window.clearTimeout(timer)
  }, [text, status, composing, save])

  useEffect(() => {
    function warn(event: BeforeUnloadEvent) {
      if (!writing.current && draft.current === saved.current) return
      event.preventDefault()
      event.returnValue = true
    }
    window.addEventListener('beforeunload', warn)
    return () => window.removeEventListener('beforeunload', warn)
  }, [])

  return <section aria-labelledby="notes-title">
    <h2 id="notes-title">手动笔记</h2>
    {view.notes.filter(note => note.at_ms !== null).map((note, index) =>
      <p className="timed-note" key={index}><time>{timestamp(note.at_ms!)}</time> {note.text}</p>)}
    <form onSubmit={event => { event.preventDefault(); void save() }}>
      <textarea ref={input} aria-label="手动笔记" aria-describedby="notes-status close-status" placeholder="记下要点、疑问和后续事项…"
        value={text} rows={7}
        onCompositionStart={() => { inComposition.current = true; setComposing(true) }}
        onCompositionEnd={() => {
          inComposition.current = false
          setComposing(false)
          setCloseStatus(current => current === 'composing' ? 'cancelled' : current)
        }}
        onKeyDown={event => {
          if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 's' && !event.nativeEvent.isComposing) {
            event.preventDefault()
            void save()
          }
        }}
        onChange={event => {
          const value = event.target.value
          setText(value)
          draft.current = value.trim() ? value : ''
          if (!writing.current) setCloseStatus('idle')
          if (!writing.current) setStatus(draft.current === saved.current ? 'idle' : 'dirty')
        }} />
      <div className="notes-footer">
        <span id="notes-status" role="status" className={status === 'failed' ? 'danger' : 'muted'}>
          {status === 'failed' ? '保存失败。草稿仅在当前窗口，请重试。' :
            status === 'saving' ? '正在保存…' : status === 'dirty' ? '尚未保存' :
              status === 'saved' ? '已保存到本机' : '自动保存到本机'}
        </span>
        <button disabled={composing || (status !== 'dirty' && status !== 'failed')}>
          {status === 'failed' ? '重试保存' : '保存笔记'}
        </button>
      </div>
      <div id="close-status" role="status" className="muted">
        {closeStatus === 'saving' && <>笔记保存后将关闭窗口。 <button type="button" onClick={() => {
          cancelClose.current = true
          setCloseStatus('cancelled')
          input.current?.focus()
        }}>取消关闭</button></>}
        {closeStatus === 'composing' && '已取消关闭。请先完成输入，再关闭窗口。'}
        {closeStatus === 'cancelled' && '已取消关闭。'}
      </div>
    </form>
  </section>
}
