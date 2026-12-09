import { useEffect, useRef, useState, type CSSProperties } from 'react'
import { type CaptureControl, type InputDevice, type InputLevel, type Level, type LiveSwitch, type Participant, type Recording, timestamp } from './api'

const EMPTY_LEVELS = Array<number>(36).fill(0)
const STATE_LABELS = { idle: '准备录音', recording: '正在录音', paused: '录音已暂停', finalizing: '正在保存录音' }
const DEFAULT_SLOTS = [1, 2, 3]
const SLOT_COLORS = ['#536a48', '#997246', '#79658e']
const NEUTRAL_COLOR = '#6c685c'

function switchTime(ms: number) {
  return ms < 3_600_000 ? timestamp(ms).slice(3) : timestamp(ms)
}

export function RecordingPanel({
  recording, level, devices, participants, switches, blocked, pending, shortcutsEnabled,
  onRecord, onTest, onControl, onMark, onImport, onRefreshDevices,
}: {
  recording: Recording | null
  level: Level | null
  devices: InputDevice[]
  participants: Participant[]
  switches: LiveSwitch[]
  blocked: boolean
  pending: boolean
  shortcutsEnabled: boolean
  onRecord: (device: string | null) => void | Promise<void>
  onTest: (device: string | null, onLevel: (level: InputLevel) => void) => Promise<boolean>
  onControl: (control: CaptureControl) => void | Promise<void>
  onMark: (participant: number | null, at_ms: number, shortcut?: number) => Promise<void>
  onImport: () => void | Promise<void>
  onRefreshDevices: () => void | Promise<void>
}) {
  const [device, setDevice] = useState('')
  const [levels, setLevels] = useState(EMPTY_LEVELS)
  const [testState, setTestState] = useState<'testing' | 'passed' | null>(null)
  const [testLevel, setTestLevel] = useState<InputLevel | null>(null)
  const [focused, setFocused] = useState(() => document.hasFocus())
  const [dismissedToast, setDismissedToast] = useState<number | null>(null)
  const timeline = useRef<HTMLOListElement>(null)
  const state = recording?.state ?? 'idle'
  const recordingNow = state === 'recording'
  const elapsed = state === 'idle' ? 0 : Math.max(recording?.elapsed_ms ?? 0, level?.elapsed_ms ?? 0)
  const latest = switches.at(-1)
  const confirmation = latest?.confirmed ? latest : null
  const showToast = confirmation && confirmation.id !== dismissedToast
  const selectedDevice = devices.some(input => input.id === device) ? device : ''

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
    if (!recordingNow || !shortcutsEnabled) return
    const onKey = (event: KeyboardEvent) => {
      if (event.repeat || event.defaultPrevented || event.isComposing || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return
      if (event.target instanceof Element && event.target.closest('input, textarea, select, [contenteditable="true"]')) return
      if (event.key === '0') {
        event.preventDefault()
        void onMark(null, elapsed)
      } else if (/^[1-9]$/.test(event.key)) {
        const shortcut = Number(event.key)
        const person = participants.find(person => person.shortcut === shortcut)
        if (person || DEFAULT_SLOTS.includes(shortcut)) {
          event.preventDefault()
          void onMark(person?.id ?? null, elapsed, person ? undefined : shortcut)
        }
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [recordingNow, shortcutsEnabled, participants, onMark, elapsed])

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

  const slots = [
    ...participants.map((person, index) => ({
      participant: person.id as number | null, shortcut: person.shortcut, number: person.shortcut ?? index + 1,
      name: person.name, color: person.color,
    })),
    ...DEFAULT_SLOTS.filter(number => !participants.some(person => person.shortcut === number))
      .map(number => ({ participant: null, shortcut: number, number, name: '', color: SLOT_COLORS[number - 1] })),
  ].sort((a, b) => (a.shortcut ?? Infinity) - (b.shortcut ?? Infinity))
  const slotFor = (mark: LiveSwitch | undefined) => mark?.participant != null
    ? slots.find(slot => slot.participant === mark.participant)
      ?? slots.find(slot => mark.shortcut !== undefined && slot.shortcut === mark.shortcut)
    : slots.find(slot => mark?.shortcut !== undefined && slot.shortcut === mark.shortcut)
  const speakerLabel = (slot: ReturnType<typeof slotFor>) => slot ? `发言人 ${slot.number}` : '未标记'
  const speakerName = (slot: ReturnType<typeof slotFor>) => slot?.name === speakerLabel(slot) ? '' : slot?.name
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

  return <section className="recording-panel" aria-label="录音">
    <div className={state === 'idle' ? undefined : 'recording-monitor'}>
      <p className="recording-state"><span className={recordingNow ? 'live-dot' : 'status-dot'} />{STATE_LABELS[state]}</p>
      <div className="timer" aria-label="录音时长">{timestamp(elapsed)}</div>
      {state !== 'idle' && <section className="current-speaker" aria-labelledby="current-speaker-label"
        style={{ '--speaker-color': currentSpeaker?.color ?? NEUTRAL_COLOR } as CSSProperties}>
        <p id="current-speaker-label">当前发言人</p>
        <p key={latest?.id ?? 0} className={latest && latest.id > 0 ? 'speaker-value speaker-pulse' : 'speaker-value'}>
          <strong>{speakerLabel(currentSpeaker)}</strong>
          {speakerName(currentSpeaker) && <span>{speakerName(currentSpeaker)}</span>}
        </p>
      </section>}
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
    {state === 'idle' ? <>
      <div className="device-row">
        <label className="sr-only" htmlFor="input-device">输入设备</label>
        <select id="input-device" value={selectedDevice} onChange={event => setDevice(event.target.value)} disabled={blocked || pending}>
          <option value="">系统默认麦克风</option>
          {devices.map(input => <option key={input.id} value={input.id}>{input.name}{input.is_default ? ' · 默认' : ''}</option>)}
        </select>
        <button type="button" className="quiet" onClick={onRefreshDevices} disabled={blocked || pending}>刷新设备</button>
      </div>
      <div className="record-controls">
        <button type="button" className="record-button" disabled={blocked || pending}
          onClick={() => { setLevels(EMPTY_LEVELS); setTestLevel(null); setTestState(null); void onRecord(selectedDevice || null) }}>
          <span className="record-dot" />开始录音
        </button>
        <button type="button" disabled={blocked || pending} onClick={testMicrophone}>麦克风测试</button>
      </div>
      {testState && <p className="muted" role="status">
        {testState === 'testing' ? '正在测试麦克风，请说话（3 秒）' : '检测到麦克风信号'}
      </p>}
      <p className="muted">{devices.length ? '录音前请取得参会者同意。' : '未检测到麦克风。'}</p>
      <button type="button" className="quiet underlined" disabled={blocked || pending} onClick={onImport}>导入 WAV</button>
    </> : <div className="record-controls">
      {state !== 'finalizing' && <>
        <button type="button" onClick={() => onControl(recordingNow ? 'pause' : 'resume')} disabled={pending}>
          {recordingNow ? '暂停' : '继续录音'}
        </button>
        <button type="button" className="record-button" onClick={() => onControl('stop')} disabled={pending}>
          <span className="stop-square" />结束录音
        </button>
      </>}
    </div>}
    {state !== 'idle' && <>
      <div className="shortcuts" role="group" aria-label="发言人快捷键">
        <button type="button" disabled={!recordingNow} onClick={() => onMark(null, elapsed)}
          aria-keyshortcuts="0" aria-pressed={!currentSpeaker}><kbd>0</kbd>未标记</button>
        {slots.map(slot => <button type="button" key={slot.shortcut ?? `participant-${slot.participant}`} disabled={!recordingNow}
          style={{ '--speaker-color': slot.color } as CSSProperties}
          onClick={() => onMark(slot.participant, elapsed, slot.participant === null ? slot.number : undefined)}
          aria-keyshortcuts={slot.shortcut?.toString()} aria-pressed={slot === currentSpeaker}>
          {slot.shortcut !== null && <kbd>{slot.shortcut}</kbd>}{speakerName(slot) || speakerLabel(slot)}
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
    </>}
  </section>
}
