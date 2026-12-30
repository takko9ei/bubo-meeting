import { Fragment, useCallback, useEffect, useRef, useState, type ReactNode, type RefObject } from 'react'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { listen } from '@tauri-apps/api/event'
import {
  api, ASR_MODELS, timestamp, type AsrModel, type AudioError, type Bootstrap, type InputDevice, type Level, type LiveSwitch,
  type Meeting, type MeetingView, type QuestionRequest, type Progress, type Recording, type SaveFormat, type SummaryStage,
} from './api'
import { Notes, type NoteEditor } from './Notes'
import { Participants, Transcript } from './MeetingDetails'
import { RecordingPanel } from './RecordingPanel'
import { Settings } from './Settings'
import { MeetingSummary } from './MeetingSummary'
import { MeetingQuestions } from './MeetingQuestions'
import { DeleteMeetingDialog, MeetingMenu, NameEditor } from './MeetingControls'

type SummaryJob = { meeting: number; started: number; stage: SummaryStage | null; cancelling: boolean }

const STAGES = {
  models: '准备本地模型', vad: '检测语音片段', transcribing: '正在转录', diarizing: '正在分离说话人',
  transcript_saved: '转录已保存', saving: '保存发言人归属', completed: '处理完成', cancelled: '已取消处理', failed: '处理失败',
}
const terminal = (progress: Progress) => ['completed', 'cancelled', 'failed'].includes(progress.stage)
const date = new Intl.DateTimeFormat('zh-CN', { dateStyle: 'medium' })

export function App() {
  const [bootstrap, setBootstrap] = useState<Bootstrap | null>(null)
  const [meetings, setMeetings] = useState<Meeting[]>([])
  const [selected, setSelected] = useState<number | null>(null)
  const [view, setView] = useState<MeetingView | null>(null)
  const [devices, setDevices] = useState<InputDevice[]>([])
  const [recording, setRecording] = useState<Recording | null>(null)
  const [switches, setSwitches] = useState<LiveSwitch[]>([])
  const nextSwitch = useRef(0)
  const [level, setLevel] = useState<Level | null>(null)
  const [progress, setProgress] = useState<Progress | null>(null)
  const [importing, setImporting] = useState<number | null>(null)
  const [summaryJob, setSummaryJob] = useState<SummaryJob | null>(null)
  const [questionMeeting, setQuestionMeeting] = useState<number | null>(null)
  const questionPending = useRef(false)
  const [pending, setPending] = useState(false)
  const [error, setError] = useState('')
  const [microphoneError, setMicrophoneError] = useState('')
  const [editing, setEditing] = useState<{ id: number; area: 'list' | 'detail' } | null>(null)
  const [menu, setMenu] = useState<{ id: number; x: number; y: number; exporting: boolean } | null>(null)
  const [deleting, setDeleting] = useState<{ meeting: Meeting; duration: number; trigger: HTMLElement } | null>(null)
  const [nextFocus, setNextFocus] = useState<number | 'new' | 'detail' | null>(null)
  const newButton = useRef<HTMLButtonElement>(null)
  const listButtons = useRef(new Map<number, HTMLButtonElement>())
  const detailRename = useRef<HTMLButtonElement>(null)
  const [showSettings, setShowSettings] = useState(false)
  const [reload, setReload] = useState(0)
  const [bootAttempt, setBootAttempt] = useState(0)
  const busyAction = useRef(false)
  const notes = useRef<NoteEditor>(null)
  const navigation = useRef(0)
  const refresh = useCallback(() => setReload(value => value + 1), [])
  const showError = useCallback((reason: unknown) => {
    if (reason && typeof reason === 'object' && 'message' in reason && typeof reason.message === 'string') {
      if ('microphone' in reason && reason.microphone === true) {
        setMicrophoneError(reason.message)
      } else {
        setError(reason.message)
      }
      return
    }
    setError(String(reason))
  }, [])

  useEffect(() => {
    let live = true
    // Install the window-scoped listener before bootstrap enables editing.
    // Tauri defers the native close for this listener. Never issue close() from
    // here: it would enter the same handler again.
    const nativeWindow = getCurrentWindow()
    let closing = false
    const subscriptions = [
      nativeWindow.onCloseRequested(async event => {
        event.preventDefault()
        if (!live || closing) return
        closing = true
        const editor = notes.current
        if (editor?.dirty()) {
          setShowSettings(false)
          const ready = await editor.prepareClose()
          if (!live || !ready || editor !== notes.current || editor.dirty()) {
            closing = false
            if (editor === notes.current) editor.focus()
            return
          }
        }
        // Don't accept new edits between the last acknowledgement and teardown.
        document.body.inert = true
        try {
          await nativeWindow.destroy()
        } catch {
          document.body.inert = false
          closing = false
          setError('窗口未能关闭，请重试。')
        }
      }),
      listen<Recording>('recording-state', ({ payload }) => {
        if (!live) return
        setRecording(payload.state === 'idle' ? null : payload)
        if (payload.state === 'idle') {
          setSwitches([])
          setLevel(null)
          refresh()
        }
      }),
      listen<Level>('recording-level', ({ payload }) => { if (live) setLevel(payload) }),
      listen<AudioError>('recording-error', ({ payload }) => { if (live) showError(payload) }),
      listen<Progress>('pipeline-progress', ({ payload }) => {
        if (!live) return
        setProgress(payload)
        if (terminal(payload) || payload.stage === 'transcript_saved') refresh()
      }),
    ]
    void Promise.all(subscriptions).then(() => api.bootstrap()).then(initial => {
      if (!live) return
      setBootstrap(initial)
      setMeetings(initial.meetings)
      setSelected(initial.recording?.meeting ?? initial.processing?.meeting ?? initial.importing ?? initial.meetings[0]?.id ?? null)
      setRecording(initial.recording)
      setSwitches(initial.recording_switches.map((mark, index) => ({ ...mark, id: -index - 1 })))
      setProgress(initial.processing)
      setImporting(initial.importing)
    }).catch(reason => { if (live) showError(reason) })
    return () => {
      live = false
      for (const subscription of subscriptions) void subscription.then(unlisten => unlisten(), () => {})
    }
  }, [bootAttempt, refresh, showError])

  useEffect(() => {
    if (selected === null) return
    let live = true
    void api.openMeeting(selected).then(data => {
      if (live) {
        setView(data)
        setMeetings(list => list.map(meeting => meeting.id === data.meeting.id ? data.meeting : meeting))
      }
    }).catch(reason => { if (live) showError(reason) })
    return () => { live = false }
  }, [selected, reload, showError])

  useEffect(() => {
    if (nextFocus === null) return
    if (nextFocus === 'new') newButton.current?.focus()
    else if (nextFocus === 'detail') detailRename.current?.focus()
    else listButtons.current.get(nextFocus)?.focus()
    setNextFocus(null)
  }, [nextFocus])

  const refreshDevices = useCallback(async () => {
    try { setDevices(await api.listInputs()) } catch (reason) { showError(reason) }
  }, [showError])
  const acknowledged = bootstrap?.acknowledged ?? false
  useEffect(() => {
    if (acknowledged) void refreshDevices()
  }, [acknowledged, refreshDevices])

  async function run(task: () => Promise<unknown>, refreshView = false) {
    if (busyAction.current) return false
    busyAction.current = true
    setPending(true)
    setError('')
    try {
      await task()
      if (refreshView) refresh()
      return true
    } catch (reason) {
      showError(reason)
      return false
    } finally {
      busyAction.current = false
      setPending(false)
    }
  }

  const runAudio = (task: () => Promise<unknown>) => run(() => {
    setMicrophoneError('')
    return task()
  })

  function generateSummary(meeting: number) {
    // Never silently send an older note or resume a cloud action after a failed save.
    if (notes.current?.meeting === meeting && notes.current.dirty()) {
      notes.current.focus()
      setError('本次未生成纪要。笔记保存后，请再次确认生成。')
      return Promise.resolve(false)
    }
    return run(async () => {
      setSummaryJob({ meeting, started: performance.now(), stage: null, cancelling: false })
      try {
        await api.generateSummary(meeting, stage => {
          setSummaryJob(job => job?.meeting === meeting ? { ...job, stage } : job)
        })
        setMeetings(await api.listMeetings())
      } finally {
        setSummaryJob(null)
      }
    }, true)
  }

  async function askQuestion(meeting: number, request: QuestionRequest) {
    if (questionPending.current) throw 'Codex 正在回答另一条问题，请稍后重试。'
    questionPending.current = true
    setQuestionMeeting(meeting)
    try {
      await api.askMeetingQuestion(meeting, request)
      refresh()
    } finally {
      questionPending.current = false
      setQuestionMeeting(null)
    }
  }

  async function cancelSummary(job: SummaryJob) {
    setSummaryJob({ ...job, cancelling: true })
    try {
      await api.cancelSummary(job.meeting)
    } catch (reason) {
      showError(reason)
      setSummaryJob(current => current?.started === job.started ? { ...current, cancelling: false } : current)
    }
  }

  const markSpeaker = useCallback(async (participant: number | null, at_ms: number, shortcut?: number) => {
    if (selected === null || recording?.meeting !== selected || recording.state !== 'recording') return
    const id = ++nextSwitch.current
    setSwitches(history => [...history, { id, participant, at_ms, shortcut }])
    try {
      const saved = await api.mark(selected, participant, shortcut)
      const resolved = saved.resolved
      if (resolved) {
        setView(current => current?.meeting.id === selected && !current.participants.some(person => person.id === resolved.id)
          ? { ...current, participants: [...current.participants, resolved] }
          : current)
      }
      setSwitches(history => history.map(mark => mark.id === id
        ? { ...mark, at_ms: saved.at_ms, participant: resolved?.id ?? participant, confirmed: true }
        : mark))
    } catch (reason) {
      setSwitches(history => history.filter(mark => mark.id !== id))
      showError(reason)
    }
  }, [selected, recording, showError])

  const open = view?.meeting.id === selected ? view : null
  const activeProcessing = progress !== null && !terminal(progress)
  const activityMeeting = recording?.meeting ?? (activeProcessing ? progress.meeting : importing)
  const busy = activityMeeting !== null
  const currentRecording = recording?.meeting === selected ? recording : null
  const menuMeeting = meetings.find(meeting => meeting.id === menu?.id)

  async function saveBeforeLeaving(editor: NoteEditor) {
    if (await editor.save()) return true
    setShowSettings(false)
    editor.focus()
    return false
  }

  function exportMeeting(id: number, format: SaveFormat) {
    void run(async () => {
      const editor = notes.current
      if (editor?.meeting === id && editor.dirty() && !await saveBeforeLeaving(editor)) return
      await api.exportMeeting(id, format)
    })
  }

  async function selectMeeting(id: number) {
    const request = ++navigation.current
    const editor = notes.current
    if (editor && editor.meeting !== id && editor.dirty() && !await saveBeforeLeaving(editor)) return false
    if (request !== navigation.current) return false
    if (id !== selected) setView(null)
    setError('')
    setMicrophoneError('')
    setSelected(id)
    setShowSettings(false)
    return true
  }

  function createMeeting() {
    void run(async () => {
      const request = ++navigation.current
      const editor = notes.current
      if (editor?.dirty() && !await saveBeforeLeaving(editor)) return
      if (request !== navigation.current) return
      const meeting = await api.createMeeting()
      setMeetings(list => [meeting, ...list])
      if (request !== navigation.current) return
      setEditing(null)
      if (await selectMeeting(meeting.id)) setNextFocus(meeting.id)
    })
  }

  function cancelRename() {
    if (editing) setNextFocus(editing.area === 'list' ? editing.id : 'detail')
    setEditing(null)
  }

  function saveTitle(id: number, name: string) {
    void run(async () => {
      const updated = await api.renameMeeting(id, name)
      setMeetings(list => list.map(meeting => meeting.id === id ? updated : meeting))
      setView(current => current?.meeting.id === id ? { ...current, meeting: updated } : current)
      cancelRename()
    }, true)
  }

  function closeMenu(restoreFocus: boolean) {
    if (restoreFocus && menu) listButtons.current.get(menu.id)?.focus()
    setMenu(null)
  }

  function requestDelete(meeting: Meeting, trigger: HTMLElement) {
    if (pending || activityMeeting === meeting.id) return
    void run(async () => {
      const duration = await api.meetingAudioDuration(meeting.id)
      setDeleting({ meeting, duration, trigger })
    })
  }

  function confirmDelete() {
    if (!deleting || activityMeeting === deleting.meeting.id) return
    const id = deleting.meeting.id
    void run(async () => {
      await api.deleteMeeting(id)
      const index = meetings.findIndex(meeting => meeting.id === id)
      const adjacent = meetings[index + 1] ?? meetings[index - 1]
      setMeetings(list => list.filter(meeting => meeting.id !== id))
      setSelected(current => current === id ? adjacent?.id ?? null : current)
      setEditing(current => current?.id === id ? null : current)
      setDeleting(null)
      setNextFocus(adjacent?.id ?? 'new')
    })
  }

  if (!bootstrap || !acknowledged) return <main className="welcome">
    <section className="welcome-body">
      <p className="wordmark">Bubo Meeting</p>
      {!bootstrap ? <>
        <h1>{error ? '无法打开会议' : '正在打开会议…'}</h1>
        {error && <><p role="alert">{error}</p><button type="button" onClick={() => { setError(''); setBootAttempt(value => value + 1) }}>重试</button></>}
      </> : <>
        <h1>在本机记录会议</h1>
        <p>录音、转录和说话人分离都在本机进行。首次处理时会联网下载语音模型。</p>
        <p>生成纪要前需要确认。Codex 将转录文本和已保存的手动笔记发送至云端推理，音频留在本机。</p>
        {error && <p role="alert">{error}</p>}
        <button type="button" className="primary" disabled={pending} onClick={() => run(async () => {
          await api.acceptPrivacy()
          setBootstrap({ ...bootstrap, acknowledged: true })
        })}>了解并继续</button>
      </>}
    </section>
  </main>

  return <div className="workspace">
    <aside className="sidebar" aria-label="会议列表">
      <p className="wordmark">Bubo Meeting</p>
      <button className="quiet settings-link" type="button" aria-current={showSettings ? 'page' : undefined}
        onClick={() => { setError(''); setShowSettings(true) }}>设置</button>
      <div className="sidebar-heading"><h2>会议</h2><button type="button" ref={newButton} className="new-button"
        onClick={createMeeting} disabled={pending}>＋ 新建</button></div>
      {meetings.length === 0 && <p className="muted sidebar-empty">暂无会议</p>}
      <nav aria-label="选择会议">{meetings.map(meeting => <div className="meeting-list-item" key={meeting.id}>
        {editing?.id === meeting.id && editing.area === 'list' ?
          <NameEditor label="会议列表中的会议名称" name={meeting.title} maxLength={160} pending={pending}
            onSave={name => saveTitle(meeting.id, name)} onCancel={cancelRename} /> :
          <button className="meeting-link" type="button" aria-haspopup="menu"
            aria-expanded={menu?.id === meeting.id}
            aria-current={meeting.id === selected && !showSettings ? 'page' : undefined}
            ref={button => { if (button) listButtons.current.set(meeting.id, button); else listButtons.current.delete(meeting.id) }}
            onClick={() => selectMeeting(meeting.id)}
            onDoubleClick={() => { if (!pending) setEditing({ id: meeting.id, area: 'list' }) }}
            onContextMenu={event => {
              event.preventDefault()
              setMenu({ id: meeting.id, x: event.clientX, y: event.clientY, exporting: false })
            }}
            onKeyDown={event => {
              if (event.nativeEvent.isComposing || event.ctrlKey || event.metaKey || event.altKey || event.repeat) return
              if (event.key === 'Delete' || event.key === 'Backspace') {
                event.preventDefault()
                requestDelete(meeting, event.currentTarget)
              } else if (event.key === 'ContextMenu' || (event.key === 'F10' && event.shiftKey)) {
                event.preventDefault()
                const bounds = event.currentTarget.getBoundingClientRect()
                setMenu({ id: meeting.id, x: bounds.left, y: bounds.bottom, exporting: false })
              }
            }}>
            <span className="meeting-link-title">{meeting.title}{activityMeeting === meeting.id && <span className="active-dot" aria-label="正在处理" />}</span>
            <time dateTime={new Date(meeting.created_at_ms).toISOString()}>{date.format(meeting.created_at_ms)}</time>
          </button>}
      </div>)}</nav>
    </aside>
    {menu && menuMeeting && <MeetingMenu key={menu.id} meeting={menuMeeting} x={menu.x} y={menu.y} exporting={menu.exporting}
      disabled={pending} deleteDisabled={activityMeeting === menu.id} onClose={closeMenu}
      onToggleExports={exporting => setMenu(current => current && { ...current, exporting })}
      onRename={() => { closeMenu(false); setEditing({ id: menu.id, area: 'list' }) }}
      onExport={format => { closeMenu(true); exportMeeting(menu.id, format) }}
      onDelete={() => {
        closeMenu(true)
        const trigger = listButtons.current.get(menu.id)
        if (trigger) requestDelete(menuMeeting, trigger)
      }} />}
    {deleting && <DeleteMeetingDialog meeting={deleting.meeting} duration={deleting.duration} pending={pending}
      error={error} onConfirm={confirmDelete} onCancel={() => {
        deleting.trigger.focus()
        setDeleting(null)
        setError('')
      }} />}
    <main className="main-pane">
      {error && <div className="error-banner" role="alert"><span>{error}</span><button type="button" className="quiet" onClick={() => setError('')}>关闭</button></div>}
      {microphoneError && <div className="error-banner microphone-error" role="alert">
        <div><strong>麦克风未授权或不可用</strong>
          <p>检查麦克风连接和系统权限后再试。</p>
          <details><summary>麦克风详情</summary><p>{microphoneError}</p></details>
        </div>
        <div className="microphone-error-actions">
          <button type="button" disabled={pending} onClick={() => run(api.openMicrophoneSettings)}>打开系统设置</button>
          <button type="button" className="quiet" onClick={() => setMicrophoneError('')}>关闭</button>
        </div>
      </div>}
      {showSettings && <Settings preferences={bootstrap.preferences} model={bootstrap.asr_model} pending={pending}
        onClose={() => setShowSettings(false)}
        onSave={preferences => run(async () => {
          const saved = await api.setPreferences(preferences)
          setBootstrap(current => current && { ...current, preferences: saved })
        })}
        onSetModel={model => run(async () => {
          await api.setAsrModel(model)
          setBootstrap(current => current && { ...current, asr_model: model })
        })} />}
      <div hidden={showSettings}>
        {open ? <MeetingPane key={open.meeting.id} view={open} onExport={exportMeeting} recording={currentRecording}
          level={level?.meeting === selected ? level : null} progress={progress?.meeting === selected ? progress : null}
          importing={importing === selected} asking={questionMeeting === selected} devices={devices} run={run} runAudio={runAudio} refreshDevices={refreshDevices}
          onMark={markSpeaker} switches={switches} busy={busy} pending={pending} asrModel={bootstrap.asr_model}
          shortcutsEnabled={!showSettings && !deleting && !menu}
          renameButton={detailRename}
          renaming={editing?.id === open.meeting.id && editing.area === 'detail'}
          onRename={() => setEditing({ id: open.meeting.id, area: 'detail' })}
          onSaveTitle={name => saveTitle(open.meeting.id, name)}
          onCancelRename={cancelRename}
          onImport={async () => {
            const id = open.meeting.id
            await run(async () => {
              setImporting(id)
              try { await api.importAudio(id) } finally { setImporting(null) }
            }, true)
          }}
          summary={<MeetingSummary view={open} enabled={bootstrap.summary_enabled}
            pending={pending} blocked={currentRecording !== null || (activeProcessing && progress.meeting === selected) || importing === selected || questionMeeting !== null}
            job={summaryJob?.meeting === selected ? summaryJob : null}
            onGenerate={() => generateSummary(open.meeting.id)}
            onCancel={() => summaryJob && void cancelSummary(summaryJob)}
            onToggle={enabled => run(async () => {
              await api.setSummaryEnabled(enabled)
              setBootstrap(current => current && { ...current, summary_enabled: enabled })
            })} />}
          questions={<MeetingQuestions view={open} asking={questionMeeting === selected}
            blocked={currentRecording !== null || (activeProcessing && progress.meeting === selected) ||
              importing === selected || summaryJob !== null || questionMeeting !== null}
            onAsk={request => askQuestion(open.meeting.id, request)} />}
          onDelete={trigger => requestDelete(open.meeting, trigger)} />
        : <section className="empty-meetings">
          <h1>{selected === null ? '会议记录' : '正在打开会议…'}</h1>
          {selected === null && <>
            <p className="muted">新建会议后，可以录音或导入已有录音。</p>
            <button type="button" className="primary" disabled={pending} onClick={createMeeting}>新建会议</button>
          </>}
          {selected !== null && error && <button type="button" onClick={refresh}>重新打开</button>}
        </section>}
      </div>
    </main>
    <aside id="meeting-side-notes" className="notes-pane" aria-label="笔记与发言人" tabIndex={-1} hidden={showSettings}>
      {open && <div className="meeting-aside" key={open.meeting.id}>
        <Notes view={open} ref={notes} />
        <Participants view={open} pending={pending} correctionsDisabled={pending || questionMeeting === selected || currentRecording !== null || (activeProcessing && progress.meeting === selected) || importing === selected} run={run} />
      </div>}
    </aside>
  </div>
}

function MeetingPane({
  view, onExport, recording, level, progress, importing, asking, devices, run, runAudio, refreshDevices, busy, pending, switches, onMark, onImport, onDelete,
  asrModel, shortcutsEnabled, renameButton, renaming, onRename, onSaveTitle, onCancelRename, summary, questions,
}: {
  view: MeetingView
  onExport: (id: number, format: SaveFormat) => void
  recording: Recording | null
  level: Level | null
  progress: Progress | null
  importing: boolean
  asking: boolean
  devices: InputDevice[]
  run: (task: () => Promise<unknown>, refresh?: boolean) => Promise<boolean>
  runAudio: (task: () => Promise<unknown>) => Promise<boolean>
  refreshDevices: () => Promise<void>
  busy: boolean
  pending: boolean
  switches: LiveSwitch[]
  onMark: (participant: number | null, at_ms: number, shortcut?: number) => Promise<void>
  onImport: () => Promise<void>
  onDelete: (trigger: HTMLElement) => void
  asrModel: AsrModel
  shortcutsEnabled: boolean
  renameButton: RefObject<HTMLButtonElement | null>
  renaming: boolean
  onRename: () => void
  onSaveTitle: (name: string) => void
  onCancelRename: () => void
  summary: ReactNode
  questions: ReactNode
}) {
  const [language, setLanguage] = useState('auto')
  const [speakers, setSpeakers] = useState('')
  const [fresh, setFresh] = useState(false)
  const [cancelling, setCancelling] = useState(false)
  const meeting = view.meeting.id
  const audio = view.audio.chunks.length > 0
  const working = progress !== null && !terminal(progress)
  const protectedMeeting = working || recording !== null || importing
  const speech = view.speech_status
  const singleGroup = view.segments.length > 0 && view.automatic_speakers.length === 1
  const groupsProtected = speech?.has_cluster_choices || speech?.diarization === 'protected' ||
    Object.keys(view.speaker_mappings).length > 0
  const refineGroup = speech?.has_saved_transcript && singleGroup && !groupsProtected
  const retrySeparation = speech?.has_saved_transcript && !groupsProtected &&
    (refineGroup || speech.diarization !== 'completed')
  const count = speakers ? Number(speakers) : null
  const validHint = count !== null && Number.isInteger(count) && count >= 2 && count <= 255
  const earlierTranscript = speech?.has_saved_transcript || view.segments.length > 0
  const asrMessage = {
    pending: '上次转录未完成',
    failed: '上次转录失败',
    cancelled: '上次转录已取消',
    completed: view.segments.length === 0 ? '转录已保存，但没有识别到可显示的语音' : '转录已保存',
  }
  const speakerMessage = {
    pending: '发言人分离未完成',
    failed: '发言人分离失败',
    cancelled: '发言人分离已取消',
    protected: '已保留你命名、指派或合并的发言人分组',
    completed: '发言人分离已完成',
  }
  const header = <header className="meeting-header">
      <time dateTime={new Date(view.meeting.created_at_ms).toISOString()}>{date.format(view.meeting.created_at_ms)}</time>
      {renaming ?
        <NameEditor label="会议标题" name={view.meeting.title} maxLength={160} pending={pending}
          onSave={onSaveTitle} onCancel={onCancelRename} /> :
        <h1 onDoubleClick={() => { if (!pending) onRename() }}>{view.meeting.title}</h1>}
      <div className="meeting-actions">
        <button type="button" className="quiet" ref={renameButton} disabled={pending || renaming} onClick={onRename}>重命名</button>
        <label className="sr-only" htmlFor="export-format">导出会议</label>
        <select id="export-format" value="" disabled={pending} onChange={event => {
          const format = event.target.value as SaveFormat
          if (format) onExport(meeting, format)
        }}>
          <option value="">导出</option><option value="markdown">Markdown</option><option value="txt">TXT</option><option value="json">JSON</option>
        </select>
        <button type="button" className="quiet" disabled={pending || protectedMeeting || asking} onClick={event => onDelete(event.currentTarget)}>删除会议</button>
        <a href="#meeting-side-notes" className="meeting-notes-link">笔记与发言人</a>
      </div>
  </header>

  const audioUnavailable = view.audio_health === 'unavailable'
  const mismatch = view.audio_health === 'transcript_mismatch'
  const audioControls = recording || (!audio && !audioUnavailable && !mismatch) ? <RecordingPanel recording={recording} level={level} devices={devices}
      participants={view.participants} switches={recording ? switches : []} blocked={busy && !recording} pending={pending} importing={importing}
      shortcutsEnabled={shortcutsEnabled}
      onRecord={device => runAudio(() => api.record(meeting, device))}
      onTest={(device, onLevel) => runAudio(() => api.testMicrophone(device, onLevel))}
      onControl={control => (control === 'resume' ? runAudio : run)(() => api.control(meeting, control))}
      onMark={onMark} onImport={onImport} onRefreshDevices={refreshDevices} />
    : mismatch && !working ? <section className="audio-actions" aria-label="录音恢复">
        <p role="status" className="job-error">无法核对完整录音，已暂停重新处理。</p>
        <p className="job-status">已保存的转录仍可查看和导出。请恢复原录音后重新打开会议，或新建会议导入其他音频。</p>
        {view.segments.length > 0 && <p className="job-status"><a href="#transcript-title">查看已保存的转录稿</a></p>}
      </section>
    : audioUnavailable ? <section className="audio-actions" aria-label="录音恢复">
        <p role="status">找不到可转录的录音开头，原音频文件仍保留在本机。</p>
        <p className="muted">要录音或导入另一段音频，请新建会议。</p>
      </section>
    : <section className="audio-actions" aria-label="转录与分离">
        <p className="audio-time"><span className="status-dot" />{view.audio_health === 'recovered' ? '已恢复录音' : '音频已保存'} <time>{timestamp(view.audio.total_duration_ms)}</time></p>
        {view.audio_health === 'recovered' && <p className="job-status">
          这段录音可能在保存时中断。可转录已恢复的部分，原音频文件保留在本机。
        </p>}
        {!working && singleGroup && <p className="job-status" id="single-group-hint">
          {groupsProtected ? '已保留手动整理的分组，可在转录稿中逐段修正。' : refineGroup
            ? '只分出 1 组。多人发言时，可填写预计人数（至少 2 人）。'
            : '分离得到 1 个发言人组。若现场有多人，可先在转录稿中修正归属。已知实际人数时，可填写「预计人数」后重新处理。'}
        </p>}
        {!working && view.segments.length > 0 &&
          <p className="job-status"><a href="#transcript-title">核对逐段发言人</a></p>}
        {working ? <div className="progress">
          <div role="status">{STAGES[progress.stage]} · {progress.percent}%</div>
          <progress value={progress.percent} max={100} aria-label="处理进度" />
          {progress.message && <details className="muted"><summary>进度详情</summary><p>{progress.message}</p></details>}
          <button type="button" disabled={pending || cancelling} onClick={async () => {
            setCancelling(true)
            if (!await run(() => api.cancel(meeting))) setCancelling(false)
          }}>{cancelling ? '正在取消…' : '取消处理'}</button>
        </div> : <>
          <details className="asr-details muted">
            <summary>处理详情</summary>
            <p>ASR 模型 · {ASR_MODELS[asrModel]}</p>
          </details>
          {speech && <div className="speech-status">
            <p>{asrMessage[speech.asr]}{speech.asr !== 'completed' && earlierTranscript && '，先前保存的转录仍可使用'}。</p>
            {speech.has_saved_transcript && <p>{speakerMessage[speech.diarization]}。</p>}
            {refineGroup ? <p className="muted">
              按人数分离只更新自动归属，原文、时间戳、人工修正、笔记和纪要不变。取消或失败会保留原分组。
            </p> : retrySeparation && <p className="muted">
              可以先阅读转录、修正发言人或保存笔记。只重试分离会使用已保存的转录，可能更新自动归属，并保留人工修正、笔记和已保存的纪要。
            </p>}
          </div>}
          {progress && <><p className={progress.stage === 'failed' ? 'job-error' : 'job-status'}
            role={progress.stage === 'failed' ? 'alert' : 'status'}>
            {STAGES[progress.stage]}{progress.stage === 'failed' && '，音频仍可重新处理。'}
          </p>{progress.message && <details className="muted"><summary>进度详情</summary><p>{progress.message}</p></details>}</>}
          <form className="process-form" onSubmit={event => {
            event.preventDefault()
            setCancelling(false)
            const submitter = (event.nativeEvent as SubmitEvent).submitter
            if (retrySeparation && submitter?.getAttribute('value') !== 'transcribe') {
              if (!refineGroup || validHint) void run(() => api.retryDiarization(meeting, count))
              return
            }
            void run(() => api.process(meeting, language, count, fresh))
          }}>
            <label>语言<select value={language} onChange={event => setLanguage(event.target.value)}>
              <option value="auto">自动检测</option><option value="zh">中文</option><option value="ja">日文</option><option value="en">英文</option>
            </select></label>
            <label>预计人数<input type="number" min={1} max={255} placeholder={refineGroup ? '至少 2' : '自动'}
              aria-describedby={refineGroup ? 'single-group-hint' : undefined}
              value={speakers} onChange={event => setSpeakers(event.target.value)} /></label>
            {retrySeparation && <button className="primary" type="submit" value="separation"
              disabled={pending || busy || (refineGroup && !validHint)}>
              {refineGroup ? '按人数分离' : '只重试分离'}
            </button>}
            <button className={retrySeparation ? 'quiet' : 'primary'} type="submit" value="transcribe" disabled={pending || busy}>
              {retrySeparation ? '重新转录' : progress?.stage === 'failed' || progress?.stage === 'cancelled' ? '重试处理' :
                earlierTranscript ? '重新处理' : '开始转录'}
            </button>
            {(view.segments.length > 0 || progress?.stage === 'failed' || progress?.stage === 'cancelled') &&
              <label className="checkbox"><input type="checkbox" checked={fresh} onChange={event => setFresh(event.target.checked)} />从头处理</label>}
          </form>
        </>}
    </section>
  return <div className="meeting-content">
    {header}
    {view.summary && !protectedMeeting
      ? [<Fragment key="summary">{summary}</Fragment>, <Fragment key="audio">{audioControls}</Fragment>]
      : [<Fragment key="audio">{audioControls}</Fragment>, <Fragment key="summary">{summary}</Fragment>]}
    {questions}
    <Transcript view={view} disabled={pending || protectedMeeting || asking} run={run} />
  </div>
}
