import { useEffect, useState } from 'react'
import { type CaptureControl, type InputDevice, type InputLevel, type Level, type Participant, type Recording, timestamp } from './api'

const EMPTY_LEVELS = Array<number>(36).fill(0)
const STATE_LABELS = { idle: '准备录音', recording: '正在录音', paused: '录音已暂停', finalizing: '正在保存录音' }

export function RecordingPanel({
  recording, level, devices, participants, marked, blocked, pending, onRecord, onTest, onControl, onMark, onImport, onRefreshDevices,
}: {
  recording: Recording | null
  level: Level | null
  devices: InputDevice[]
  participants: Participant[]
  marked: number | null
  blocked: boolean
  pending: boolean
  onRecord: (device: string | null) => void | Promise<void>
  onTest: (device: string | null, onLevel: (level: InputLevel) => void) => Promise<boolean>
  onControl: (control: CaptureControl) => void | Promise<void>
  onMark: (participant: number | null) => Promise<void>
  onImport: () => void | Promise<void>
  onRefreshDevices: () => void | Promise<void>
}) {
  const [device, setDevice] = useState('')
  const [levels, setLevels] = useState(EMPTY_LEVELS)
  const [testState, setTestState] = useState<'testing' | 'passed' | null>(null)
  const [testLevel, setTestLevel] = useState<InputLevel | null>(null)
  const state = recording?.state ?? 'idle'
  const recordingNow = state === 'recording'
  const selectedDevice = devices.some(input => input.id === device) ? device : ''
  useEffect(() => {
    if (!recordingNow) return
    const onKey = (event: KeyboardEvent) => {
      if (event.repeat || event.defaultPrevented || event.isComposing || event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return
      if (event.target instanceof Element && event.target.closest('input, textarea, select, [contenteditable="true"]')) return
      if (event.key === '0') {
        event.preventDefault()
        void onMark(null)
      } else if (/^[1-9]$/.test(event.key)) {
        const person = participants.find(person => person.shortcut === Number(event.key))
        if (person) {
          event.preventDefault()
          void onMark(person.id)
        }
      }
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [recordingNow, participants, onMark])

  useEffect(() => {
    if (level) setLevels(history => [...history.slice(1), level.peak])
  }, [level])

  const elapsed = state === 'idle' ? 0 : Math.max(recording?.elapsed_ms ?? 0, level?.elapsed_ms ?? 0)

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
    <p className="recording-state"><span className={recordingNow ? 'live-dot' : 'status-dot'} />{STATE_LABELS[state]}</p>
    <div className="timer" aria-label="录音时长">{timestamp(elapsed)}</div>
    <svg className="waveform" viewBox="0 0 360 58" aria-hidden="true">
      {levels.map((peak, index) => {
        const height = Math.max(1.5, Math.min(1, peak * 2.3) * 27)
        return <line key={index} x1={5 + index * 10} x2={5 + index * 10} y1={29 - height} y2={29 + height} />
      })}
    </svg>
    <meter className="sr-only" min="0" max="1" value={(testState === 'testing' ? testLevel : level)?.rms ?? 0} aria-label="麦克风电平" />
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
          onClick={() => { setLevels(EMPTY_LEVELS); setTestState(null); void onRecord(selectedDevice || null) }}>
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
    <div className="shortcuts" aria-label="发言人快捷键">
      <button type="button" disabled={!recordingNow} onClick={() => onMark(null)} aria-pressed={marked === null}><kbd>0</kbd>未标记</button>
      {participants.filter(person => person.shortcut !== null).map(person =>
        <button type="button" key={person.id} disabled={!recordingNow} onClick={() => onMark(person.id)} aria-pressed={marked === person.id}>
          <kbd>{person.shortcut}</kbd>{person.name}
        </button>
      )}
    </div>
  </section>
}
