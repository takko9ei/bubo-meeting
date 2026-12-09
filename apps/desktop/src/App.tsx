import { useCallback, useEffect, useRef, useState } from 'react'
import { listen } from '@tauri-apps/api/event'
import {
  api, ASR_MODELS, timestamp, type AsrModel, type AudioError, type Bootstrap, type InputDevice, type Level, type LiveSwitch,
  type Meeting, type MeetingView, type Progress, type Recording, type SaveFormat, type SummaryStage,
} from './api'
import { Notes, Participants, Transcript } from './MeetingDetails'
import { RecordingPanel } from './RecordingPanel'
import { Settings } from './Settings'
import { MeetingSummary } from './MeetingSummary'

type SummaryJob = { meeting: number; started: number; stage: SummaryStage | null; cancelling: boolean }

const STAGES = {
  models: '准备本地模型', vad: '检测语音片段', transcribing: '正在转录', diarizing: '正在分离说话人',
  saving: '保存转录稿', completed: '处理完成', cancelled: '已取消处理', failed: '处理失败',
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
  const [pending, setPending] = useState(false)
  const [error, setError] = useState('')
  const [microphoneError, setMicrophoneError] = useState('')
  const [creating, setCreating] = useState(false)
  const [showSettings, setShowSettings] = useState(false)
  const [reload, setReload] = useState(0)
  const [bootAttempt, setBootAttempt] = useState(0)
  const busyAction = useRef(false)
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
    const subscriptions = [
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
        if (terminal(payload)) refresh()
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
      if (live) setView(data)
    }).catch(reason => { if (live) showError(reason) })
    return () => { live = false }
  }, [selected, reload, showError])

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
    return run(async () => {
      setSummaryJob({ meeting, started: performance.now(), stage: null, cancelling: false })
      try {
        await api.generateSummary(meeting, stage => {
          setSummaryJob(job => job?.meeting === meeting ? { ...job, stage } : job)
        })
      } finally {
        setSummaryJob(null)
      }
    }, true)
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
      <div className="sidebar-heading"><h2>会议</h2><button type="button" className="new-button" onClick={() => setCreating(show => !show)}
        aria-expanded={creating} disabled={pending}>＋ 新建</button></div>
      {creating && <form className="new-meeting" onSubmit={event => {
        event.preventDefault()
        const name = String(new FormData(event.currentTarget).get('name')).trim()
        if (!name) return
        void run(async () => {
          const meeting = await api.createMeeting(name)
          setMeetings(list => [meeting, ...list])
          setSelected(meeting.id)
          setShowSettings(false)
          setCreating(false)
        })
      }}>
        <input name="name" aria-label="会议名称" placeholder="会议名称" required maxLength={160} />
        <div><button className="primary" disabled={pending}>创建</button>
          <button className="quiet" type="button" onClick={() => setCreating(false)}>取消</button></div>
      </form>}
      {meetings.length === 0 && <p className="muted sidebar-empty">暂无会议</p>}
      <nav aria-label="选择会议">{meetings.map(meeting => <button className="meeting-link" key={meeting.id}
        type="button" aria-current={meeting.id === selected && !showSettings ? 'page' : undefined} onClick={() => {
          setError('')
          setMicrophoneError('')
          setSelected(meeting.id)
          setShowSettings(false)
        }}>
        <span className="meeting-link-title">{meeting.title}{activityMeeting === meeting.id && <span className="active-dot" aria-label="正在处理" />}</span>
        <time dateTime={new Date(meeting.created_at_ms).toISOString()}>{date.format(meeting.created_at_ms)}</time>
      </button>)}</nav>
    </aside>
    <main className="main-pane">
      {error && <div className="error-banner" role="alert"><span>{error}</span><button type="button" className="quiet" onClick={() => setError('')}>关闭</button></div>}
      {microphoneError && <div className="error-banner microphone-error" role="alert">
        <div><strong>麦克风未授权或不可用</strong><p>{microphoneError}</p></div>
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
        {open ? <MeetingPane key={open.meeting.id} view={open} recording={currentRecording}
          level={level?.meeting === selected ? level : null} progress={progress?.meeting === selected ? progress : null}
          importing={importing === selected} devices={devices} run={run} runAudio={runAudio} refreshDevices={refreshDevices}
          onMark={markSpeaker} switches={switches} busy={busy} pending={pending} asrModel={bootstrap.asr_model}
          shortcutsEnabled={!showSettings}
          onImport={async () => {
            const id = open.meeting.id
            await run(async () => {
              setImporting(id)
              try { await api.importAudio(id) } finally { setImporting(null) }
            }, true)
          }}
          onDelete={() => run(async () => {
            const id = open.meeting.id
            await api.deleteMeeting(id)
            const next = meetings.filter(meeting => meeting.id !== id)
            setMeetings(next)
            setSelected(current => current === id ? next[0]?.id ?? null : current)
          })} />
        : <section className="empty-meetings">
          <h1>{selected === null ? '会议记录' : '正在打开会议…'}</h1>
          {selected === null && <button type="button" className="primary" onClick={() => setCreating(true)}>新建会议</button>}
          {selected !== null && error && <button type="button" onClick={refresh}>重新打开</button>}
        </section>}
      </div>
    </main>
    <aside className="notes-pane" aria-label="笔记与参会者">
      {open && <div className="meeting-aside" hidden={showSettings} key={open.meeting.id}>
        <Notes view={open} pending={pending} run={run} />
        <MeetingSummary view={open} enabled={bootstrap.summary_enabled}
          pending={pending} blocked={currentRecording !== null || (activeProcessing && progress.meeting === selected) || importing === selected}
          job={summaryJob?.meeting === selected ? summaryJob : null}
          onGenerate={() => generateSummary(open.meeting.id)}
          onCancel={() => summaryJob && void cancelSummary(summaryJob)}
          onToggle={enabled => run(async () => {
            await api.setSummaryEnabled(enabled)
            setBootstrap(current => current && { ...current, summary_enabled: enabled })
          })} />
        <Participants view={open} pending={pending} correctionsDisabled={pending || currentRecording !== null || (activeProcessing && progress.meeting === selected) || importing === selected} run={run} />
      </div>}
    </aside>
  </div>
}

function MeetingPane({
  view, recording, level, progress, importing, devices, run, runAudio, refreshDevices, busy, pending, switches, onMark, onImport, onDelete,
  asrModel, shortcutsEnabled,
}: {
  view: MeetingView
  recording: Recording | null
  level: Level | null
  progress: Progress | null
  importing: boolean
  devices: InputDevice[]
  run: (task: () => Promise<unknown>, refresh?: boolean) => Promise<boolean>
  runAudio: (task: () => Promise<unknown>) => Promise<boolean>
  refreshDevices: () => Promise<void>
  busy: boolean
  pending: boolean
  switches: LiveSwitch[]
  onMark: (participant: number | null, at_ms: number, shortcut?: number) => Promise<void>
  onImport: () => Promise<void>
  onDelete: () => Promise<boolean>
  asrModel: AsrModel
  shortcutsEnabled: boolean
}) {
  const [language, setLanguage] = useState('auto')
  const [speakers, setSpeakers] = useState('')
  const [fresh, setFresh] = useState(false)
  const [confirmDelete, setConfirmDelete] = useState(false)
  const [cancelling, setCancelling] = useState(false)
  const meeting = view.meeting.id
  const audio = view.audio.chunks.length > 0
  const working = progress !== null && !terminal(progress)
  const protectedMeeting = working || recording !== null || importing
  return <div className="meeting-content">
    <header className="meeting-header">
      <time dateTime={new Date(view.meeting.created_at_ms).toISOString()}>{date.format(view.meeting.created_at_ms)}</time>
      <h1>{view.meeting.title}</h1>
      <div className="meeting-actions">
        <label className="sr-only" htmlFor="export-format">导出会议</label>
        <select id="export-format" value="" disabled={pending} onChange={event => {
          const format = event.target.value as SaveFormat
          if (format) void run(() => api.exportMeeting(meeting, format))
        }}>
          <option value="">导出</option><option value="markdown">Markdown</option><option value="txt">TXT</option><option value="json">JSON</option>
        </select>
        <button type="button" className="quiet" disabled={pending || protectedMeeting} onClick={() => setConfirmDelete(show => !show)}>删除会议</button>
      </div>
      {confirmDelete && <div className="delete-confirm" role="group" aria-label="确认删除">
        <p>删除会议及其本地录音、转录稿和笔记？</p>
        <button className="danger" type="button" disabled={pending || protectedMeeting} onClick={() => onDelete()}>确认删除</button>
        <button type="button" className="quiet" onClick={() => setConfirmDelete(false)}>取消</button>
      </div>}
    </header>
    {recording || (!audio && !importing) ? <RecordingPanel recording={recording} level={level} devices={devices}
      participants={view.participants} switches={recording ? switches : []} blocked={busy && !recording} pending={pending}
      shortcutsEnabled={shortcutsEnabled}
      onRecord={async device => { await runAudio(() => api.record(meeting, device)) }}
      onTest={(device, onLevel) => runAudio(() => api.testMicrophone(device, onLevel))}
      onControl={async control => {
        await (control === 'resume' ? runAudio : run)(() => api.control(meeting, control))
      }}
      onMark={onMark} onImport={onImport} onRefreshDevices={refreshDevices} />
    : importing ? <p className="job-status" role="status">正在导入 WAV…</p>
    : <section className="audio-actions" aria-label="转录与分离">
        <p className="audio-time"><span className="status-dot" />音频已保存 <time>{timestamp(view.audio.total_duration_ms)}</time></p>
        {working ? <div className="progress">
          <div role="status">{STAGES[progress.stage]} · {progress.percent}%{progress.message && ` · ${progress.message}`}</div>
          <progress value={progress.percent} max={100} aria-label="处理进度" />
          <button type="button" disabled={pending || cancelling} onClick={async () => {
            setCancelling(true)
            if (!await run(() => api.cancel(meeting))) setCancelling(false)
          }}>{cancelling ? '正在取消…' : '取消处理'}</button>
        </div> : <>
          <p className="muted transcription-model">ASR 模型 · {ASR_MODELS[asrModel]}</p>
          {progress && <p className={progress.stage === 'failed' ? 'job-error' : 'job-status'}
            role={progress.stage === 'failed' ? 'alert' : 'status'}>
            {STAGES[progress.stage]}{progress.message && ` · ${progress.message}`}
          </p>}
          <form className="process-form" onSubmit={event => {
            event.preventDefault()
            setCancelling(false)
            void run(() => api.process(meeting, language, speakers ? Number(speakers) : null, fresh))
          }}>
            <label>语言<select value={language} onChange={event => setLanguage(event.target.value)}>
              <option value="auto">自动检测</option><option value="zh">中文</option><option value="ja">日文</option><option value="en">英文</option>
            </select></label>
            <label>预计人数<input type="number" min={1} max={255} placeholder="自动" value={speakers} onChange={event => setSpeakers(event.target.value)} /></label>
            <button className="primary" disabled={pending || busy}>
              {progress?.stage === 'failed' || progress?.stage === 'cancelled' ? '重试处理' : view.segments.length ? '重新处理' : '开始转录'}
            </button>
            {(view.segments.length > 0 || progress?.stage === 'failed' || progress?.stage === 'cancelled') &&
              <label className="checkbox"><input type="checkbox" checked={fresh} onChange={event => setFresh(event.target.checked)} />从头处理</label>}
          </form>
        </>}
    </section>}
    <Transcript view={view} disabled={pending || protectedMeeting} run={run} />
  </div>
}
