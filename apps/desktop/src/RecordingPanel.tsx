import { useEffect, useRef, useState, type CSSProperties } from 'react'
import { type CaptureControl, type InputDevice, type InputLevel, type Level, type LiveSwitch, type Participant, type Recording, timestamp } from './api'

const EMPTY_LEVELS = Array<number>(36).fill(0)
const STATE_LABELS = { idle: '准备录音', recording: '正在录音', paused: '录音已暂停', finalizing: '正在保存录音' }
const DEFAULT_SLOTS = [1, 2, 3, 4, 5, 6, 7, 8, 9]
const NEUTRAL_COLOR = '#6c685c'

type Slot = { number: number | null; person?: Participant }

function switchTime(ms: number) {
  return ms < 3_600_000 ? timestamp(ms).slice(3) : timestamp(ms)
}

export function RecordingPanel({
  recording, level, devices, participants, switches, blocked, pending, importing, shortcutsEnabled,
  onRecord, onTest, onControl, onMark, onImport, onRefreshDevices,
}: {
  recording: Recording | null
  level: Level | null
  devices: InputDevice[]
  participants: Participant[]
  switches: LiveSwitch[]
  blocked: boolean
  pending: boolean
  importing: boolean
  shortcutsEnabled: boolean
  onRecord: (device: string | null) => Promise<boolean>
  onTest: (device: string | null, onLevel: (level: InputLevel) => void) => Promise<boolean>
  onControl: (control: CaptureControl) => Promise<boolean>
  onMark: (participant: number | null, at_ms: number, shortcut?: number) => Promise<void>
  onImport: () => void | Promise<void>
  onRefreshDevices: () => void | Promise<void>
}) {
  const [device, setDevice] = useState('')
  const [levels, setLevels] = useState(EMPTY_LEVELS)
  const [testState, setTestState] = useState<'testing' | 'passed' | null>(null)
  const [testLevel, setTestLevel] = useState<InputLevel | null>(null)
  const [starting, setStarting] = useState(false)
  const [stopping, setStopping] = useState(false)
  const action = useRef<'start' | 'stop' | null>(null)
  const [focused, setFocused] = useState(() => document.hasFocus())
  const [dismissedToast, setDismissedToast] = useState<number | null>(null)
  const timeline = useRef<HTMLOListElement>(null)
  const state = recording && stopping ? 'finalizing' : recording?.state ?? 'idle'
  const recordingNow = state === 'recording'
  const elapsed = state === 'idle' ? 0 : Math.max(recording?.elapsed_ms ?? 0, level?.elapsed_ms ?? 0)
  const latest = switches.at(-1)
  const confirmation = latest?.confirmed ? latest : null
  const showToast = confirmation && confirmation.id !== dismissedToast
  const selectedDevice = devices.some(input => input.id === device) ? device : ''

  useEffect(() => {
    if (!recording && action.current === 'stop') {
      action.current = null
      setStopping(false)
    }
  }, [recording])

  useEffect(() => {
    const focus = () => setFocused(true)
    const blur = () => setFocused(false)
    window.addEventListener('focus', focus)
    window.addEventListener('blur', blur)
    return () => {
      window.removeEventListener('focus', focus)
      window.removeEventListener('blur', blur)
    }
  }, [])

  useEffect(() => {
    if ((state !== 'recording' && state !== 'paused') || !shortcutsEnabled) return
    const onKey = (event: KeyboardEvent) => {
      if (event.repeat || event.defaultPrevented || event.isComposing || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return
      const target = event.target instanceof Element ? event.target : null
      if (target?.closest('input, textarea, select, [contenteditable]:not([contenteditable="false"]), dialog, [role="menu"]')) return
      if (event.key === ' ' && !pending && (!target?.closest('button') || target.closest('.shortcuts'))) {
        event.preventDefault()
        void onControl(recordingNow ? 'pause' : 'resume')
      } else if (recordingNow && event.key === '0') {
        event.preventDefault()
        void onMark(null, elapsed)
      } else if (recordingNow && /^[1-9]$/.test(event.key)) {
        const shortcut = Number(event.key)
        const person = participants.find(person => person.shortcut === shortcut)
        event.preventDefault()
        void onMark(person?.id ?? null, elapsed, person ? undefined : shortcut)
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [state, recordingNow, shortcutsEnabled, pending, participants, onControl, onMark, elapsed])

  useEffect(() => {
    if (level) setLevels(history => [...history.slice(1), level.peak])
  }, [level])

  useEffect(() => {
    if (!confirmation) return
    const timeout = window.setTimeout(() => setDismissedToast(confirmation.id), 2600)
    return () => window.clearTimeout(timeout)
  }, [confirmation])

  useEffect(() => {
    if (timeline.current) timeline.current.scrollTop = timeline.current.scrollHeight
  }, [latest?.id])

  const slots: Slot[] = [
    ...DEFAULT_SLOTS.map(number => ({ number, person: participants.find(person => person.shortcut === number) })),
    ...participants.filter(person => person.shortcut === null).map(person => ({ number: null, person })),
  ]
  const slotFor = (mark: LiveSwitch | undefined) => mark?.participant != null
    ? slots.find(slot => slot.person?.id === mark.participant)
      ?? slots.find(slot => slot.number === mark.shortcut)
    : slots.find(slot => slot.number === mark?.shortcut)
  const speakerLabel = (slot?: Slot) => slot?.number != null ? `发言人 ${slot.number}` : slot?.person?.name ?? '未标记'
  const speakerName = (slot?: Slot) => slot?.person?.name === speakerLabel(slot) ? '' : slot?.person?.name
  const speakerText = (slot: ReturnType<typeof slotFor>) => [speakerLabel(slot), speakerName(slot)].filter(Boolean).join(' · ')
  const currentSpeaker = slotFor(latest)
  const meterLevel = (recordingNow ? level : state === 'idle' ? testLevel : null)?.rms ?? 0

  async function testMicrophone() {
    setLevels(EMPTY_LEVELS)
    setTestLevel(null)
    setTestState('testing')
    const passed = await onTest(selectedDevice || null, input => {
      setTestLevel(input)
      setLevels(history => [...history.slice(1), input.peak])
    })
    setTestState(passed ? 'passed' : null)
  }

  async function startRecording() {
    if (action.current) return
    action.current = 'start'
    setStarting(true)
    setLevels(EMPTY_LEVELS)
    setTestLevel(null)
    setTestState(null)
    await onRecord(selectedDevice || null)
    action.current = null
    setStarting(false)
  }

  async function stopRecording() {
    if (action.current) return
    action.current = 'stop'
    setStopping(true)
    if (!await onControl('stop')) {
      action.current = null
      setStopping(false)
    }
  }

  if (state === 'idle') return <section className="audio-entry" aria-label="添加会议音频">
    <section aria-labelledby="record-entry-title">
      <h2 id="record-entry-title">录制会议</h2>
      <p className="muted">使用麦克风录音。开始前请取得参会者同意。</p>
      <button type="button" className="record-button" disabled={blocked || pending || starting} onClick={startRecording}>
        <span className="record-dot" aria-hidden="true" />{starting ? '正在打开麦克风…' : '开始录音'}
      </button>
      {starting && <p className="muted" role="status">如果系统询问，请允许使用麦克风。</p>}
      <details className="recording-device">
        <summary>麦克风设置与测试</summary>
        <div className="device-row">
          <label className="sr-only" htmlFor="input-device">输入设备</label>
          <select id="input-device" value={selectedDevice} onChange={event => setDevice(event.target.value)} disabled={blocked || pending}>
            <option value="">系统默认麦克风</option>
            {devices.map(input => <option key={input.id} value={input.id}>{input.name}{input.is_default ? ' · 默认' : ''}</option>)}
          </select>
          <button type="button" onClick={onRefreshDevices} disabled={blocked || pending}>刷新设备</button>
          <button type="button" disabled={blocked || pending} onClick={testMicrophone}>麦克风测试</button>
        </div>
        <label className="level-meter">
          麦克风电平 <meter min="0" max="1" value={meterLevel} aria-label="麦克风电平" />
        </label>
        {testState && <p className="muted" role="status">
          {testState === 'testing' ? '正在测试麦克风，请说话（3 秒）' : '检测到麦克风信号'}
        </p>}
      </details>
    </section>
    <section aria-labelledby="import-entry-title">
      <h2 id="import-entry-title">导入音频</h2>
      <p className="muted">从本机选择已有的 WAV 录音。</p>
      <button type="button" disabled={blocked || pending || starting} onClick={onImport}>选择 WAV 文件</button>
      {importing && <p className="muted" role="status">选择文件后，Bubo 会在本机保存一份录音。</p>}
    </section>
  </section>

  return <section className="recording-panel" aria-label="录音">
    <div className="recording-monitor">
      <p className="recording-state" role="status"><span className={recordingNow ? 'live-dot' : 'status-dot'} />{STATE_LABELS[state]}</p>
      <div className="timer" aria-label="录音时长">{timestamp(elapsed)}</div>
      <section className="current-speaker" aria-labelledby="current-speaker-label"
        style={{ '--speaker-color': currentSpeaker?.person?.color ?? NEUTRAL_COLOR } as CSSProperties}>
        <p id="current-speaker-label">当前发言人</p>
        <p key={latest?.id ?? 0} className={latest && latest.id > 0 ? 'speaker-value speaker-pulse' : 'speaker-value'}>
          <strong>{speakerLabel(currentSpeaker)}</strong>
          {speakerName(currentSpeaker) && <span>{speakerName(currentSpeaker)}</span>}
        </p>
      </section>
      <label className="level-meter">
        麦克风电平 <meter min="0" max="1" value={meterLevel} aria-label="麦克风电平" />
      </label>
    </div>
    <svg className="waveform" viewBox="0 0 360 58" aria-hidden="true">
      {levels.map((peak, index) => {
        const height = Math.max(1.5, Math.min(1, peak * 2.3) * 27)
        return <line key={index} x1={5 + index * 10} x2={5 + index * 10} y1={29 - height} y2={29 + height} />
      })}
    </svg>
    {state === 'finalizing' ? <p className="muted">正在保存最后一段音频。</p> : <div className="record-controls">
        <button type="button" onClick={() => onControl(recordingNow ? 'pause' : 'resume')} disabled={pending}>
          {recordingNow ? '暂停' : '继续录音'}
        </button>
        <button type="button" className="record-button" onClick={stopRecording} disabled={pending}>
          <span className="stop-square" />结束并保存
        </button>
    </div>}
    {state !== 'finalizing' && <>
      <div className="shortcuts" role="group" aria-label="发言人快捷键">
        <button type="button" disabled={!recordingNow} onClick={() => onMark(null, elapsed)}
          aria-keyshortcuts="0" aria-pressed={!currentSpeaker}><kbd>0</kbd>未标记</button>
        {slots.map(slot => <button type="button" key={slot.number ?? `participant-${slot.person?.id}`} disabled={!recordingNow}
          className={slot.person ? 'filled-slot' : 'empty-slot'}
          style={{ '--speaker-color': slot.person?.color ?? NEUTRAL_COLOR } as CSSProperties}
          onClick={() => onMark(slot.person?.id ?? null, elapsed, slot.person ? undefined : slot.number ?? undefined)}
          aria-keyshortcuts={slot.number?.toString()} aria-pressed={slot === currentSpeaker}>
          {slot.person
            ? <>{slot.number !== null && <kbd>{slot.number}</kbd>}{slot.person.name}</>
            : <>按 <kbd>{slot.number}</kbd> 添加</>}
        </button>)}
      </div>
      {recordingNow && !focused && <p className="muted">点击窗口后可用数字键切换</p>}
      <p className="switch-toast" role="status">
        {showToast && `${confirmation.participant === null ? '已清除发言人' : `已切换到${speakerText(slotFor(confirmation))}`} · ${switchTime(confirmation.at_ms)}`}
      </p>
      <section className="switch-history" aria-labelledby="switch-history-label">
        <h2 id="switch-history-label">标记时间线</h2>
        {switches.length ? <ol ref={timeline}>
          {switches.map(mark => <li key={mark.id}>
            <time>{switchTime(mark.at_ms)}</time><span>{speakerText(slotFor(mark))}</span>
          </li>)}
        </ol> : <p className="muted">还没有发言人标记</p>}
      </section>
      <p className="muted shortcut-help"><kbd>1–9</kbd> 切换发言人 · <kbd>0</kbd> 清除标记 · <kbd>空格</kbd> 暂停／继续</p>
    </>}
  </section>
}
