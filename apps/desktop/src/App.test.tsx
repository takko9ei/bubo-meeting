import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import { App } from './App'
import type { Bootstrap, InputLevel, MeetingView, Progress, Recording } from './api'

const events = vi.hoisted(() => new Map<string, (event: { payload: unknown }) => void>())
vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
  Channel: class {
    constructor(public onmessage: (level: InputLevel) => void) {}
  },
}))
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async (name: string, callback: (event: { payload: unknown }) => void) => {
    events.set(name, callback)
    return () => events.delete(name)
  }),
}))

const meeting = { id: 17, title: '设计周会', created_at_ms: 1796781600000 }
const participant = { id: 42, name: '小林', shortcut: 1 }
const segment = { start_ms: 1250, end_ms: 3000, speaker: null, speaker_name: '未标记', text: '确认设计方案。', uncertain: true }
let view: MeetingView
let initial: Bootstrap

beforeEach(() => {
  view = {
    meeting, participants: [participant], segments: [], audio: { chunks: [], total_duration_ms: 0 },
    notes: [], diarization_intervals: [], speaker_mappings: {}, summary: null,
  }
  initial = { acknowledged: true, meetings: [meeting], recording: null, processing: null, importing: null, summary_enabled: true, codex_reason: null }
  vi.mocked(invoke).mockImplementation(async command => {
    if (command === 'bootstrap') return initial
    if (command === 'open_meeting') return view
    if (command === 'list_inputs') return [{ id: 'input', name: '测试麦克风', is_default: true }]
    return undefined
  })
})

afterEach(() => {
  cleanup()
  vi.clearAllMocks()
  events.clear()
})

describe('Bubo Meeting', () => {
  it('asks for privacy acknowledgment and waits for a transcript before generation', async () => {
    initial.acknowledged = false
    render(<App />)
    expect(await screen.findByText(/Codex 将转录文本和已保存的手动笔记发送/)).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: '了解并继续' }))
    expect(await screen.findByRole('heading', { name: '设计周会' })).toBeTruthy()
    expect(invoke).toHaveBeenCalledWith('accept_privacy')
    expect((screen.getByRole('button', { name: '生成纪要' }) as HTMLButtonElement).disabled).toBe(true)
  })

  it('confirms cloud processing, retries a pending summary, and displays citation checks', async () => {
    view.segments = [segment]
    initial.codex_reason = '找不到 Codex CLI，请安装后重试'
    let attempts = 0
    vi.mocked(invoke).mockImplementation(async command => {
      if (command === 'bootstrap') return initial
      if (command === 'open_meeting') return { ...view }
      if (command === 'list_inputs') return []
      if (command === 'generate_summary') {
        if (++attempts === 1) view.summary_error = 'Codex 额度已用完，请稍后重试'
        else {
          delete view.summary_error
          view.summary = {
            overview: [], topics: [], conclusions: [], actions: [], open_questions: [],
            viewpoints: [{
              text: '建议确认设计方案。', speaker: '小林',
              citations: [{ start_ms: 1250, end_ms: 3000, verified: false }],
            }],
          }
        }
      }
    })
    render(<App />)
    expect(await screen.findByText(/待生成 · 找不到 Codex/)).toBeTruthy()
    const dialog = document.querySelector('dialog')!
    dialog.showModal = () => dialog.setAttribute('open', '')
    dialog.close = () => dialog.removeAttribute('open')
    fireEvent.click(screen.getByRole('button', { name: '重试纪要' }))
    expect(within(screen.getByRole('dialog')).getByText(/音频不出本机/)).toBeTruthy()
    expect(invoke).not.toHaveBeenCalledWith('generate_summary', expect.anything())
    fireEvent.click(screen.getByRole('button', { name: '确认并生成' }))
    expect(await screen.findByText(/待生成 · Codex 额度已用完/)).toBeTruthy()
    await waitFor(() => expect((screen.getByRole('button', { name: '重试纪要' }) as HTMLButtonElement).disabled).toBe(false))
    fireEvent.click(screen.getByRole('button', { name: '重试纪要' }))
    fireEvent.click(screen.getByRole('button', { name: '确认并生成' }))
    expect(await screen.findByText(/引用未核实/)).toBeTruthy()
    expect(invoke).toHaveBeenCalledWith('generate_summary', { meeting: 17, consent: true })
    await waitFor(() => expect((screen.getByLabelText('启用 Codex 纪要') as HTMLInputElement).disabled).toBe(false))
    fireEvent.click(screen.getByLabelText('启用 Codex 纪要'))
    expect(await screen.findByText('纪要功能已关闭')).toBeTruthy()
    expect(invoke).toHaveBeenCalledWith('set_summary_enabled', { enabled: false })
  })

  it('starts recording and maps digits to the participant and unassigned while leaving text input editable', async () => {
    render(<App />)
    const start = await screen.findByRole('button', { name: '开始录音' })
    await waitFor(() => expect((start as HTMLButtonElement).disabled).toBe(false))
    fireEvent.click(start)
    expect(invoke).toHaveBeenCalledWith('start_recording', { meeting: 17, device: null })
    const recording: Recording = { meeting: 17, state: 'recording', elapsed_ms: 2500 }
    act(() => events.get('recording-state')?.({ payload: recording }))
    expect(await screen.findByText('正在录音')).toBeTruthy()
    expect(screen.getByLabelText('录音时长').textContent).toBe('00:00:02')

    fireEvent.keyDown(window, { key: '1' })
    fireEvent.keyDown(window, { key: '0' })
    fireEvent.keyDown(screen.getByRole('textbox', { name: '手动笔记' }), { key: '1' })
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === 'mark_speaker')).toEqual([
      ['mark_speaker', { meeting: 17, participant: 42 }],
      ['mark_speaker', { meeting: 17, participant: null }],
    ])
    fireEvent.click(screen.getByRole('button', { name: '暂停' }))
    expect(invoke).toHaveBeenCalledWith('control_recording', { meeting: 17, control: 'pause' })
  })

  it('starts processing imported audio and supports transcript reassignment and Markdown export', async () => {
    view.audio = { chunks: [{}], total_duration_ms: 5000 }
    render(<App />)
    fireEvent.change(await screen.findByLabelText('语言'), { target: { value: 'zh' } })
    fireEvent.change(screen.getByLabelText('预计人数'), { target: { value: '2' } })
    fireEvent.click(screen.getByRole('button', { name: '开始转录' }))
    expect(invoke).toHaveBeenCalledWith('start_pipeline', {
      meeting: 17, options: { language: { locked: 'zh' }, expected_speakers: 2, fresh: false },
    })
    const progress: Progress = { meeting: 17, stage: 'transcribing', percent: 42, message: null }
    events.get('pipeline-progress')?.({ payload: progress })
    expect(await screen.findByText('正在转录 · 42%')).toBeTruthy()
    view = { ...view, segments: [segment] }
    events.get('pipeline-progress')?.({ payload: { ...progress, stage: 'completed', percent: 100 } })
    const transcript = await screen.findByRole('region', { name: '转录稿' })
    expect(await within(transcript).findByText('确认设计方案。')).toBeTruthy()
    expect(within(transcript).getByText('不确定')).toBeTruthy()
    fireEvent.click(within(transcript).getByRole('button', { name: '改派 00:00:01 的发言人' }))
    fireEvent.change(within(transcript).getByLabelText('改派发言人'), { target: { value: '42' } })
    expect(invoke).toHaveBeenCalledWith('correct_segment', { meeting: 17, startMs: 1250, endMs: 3000, participant: 42 })
    const exportMenu = screen.getByLabelText('导出会议') as HTMLSelectElement
    await waitFor(() => expect(exportMenu.disabled).toBe(false))
    fireEvent.change(exportMenu, { target: { value: 'markdown' } })
    expect(invoke).toHaveBeenCalledWith('export_meeting', { meeting: 17, format: 'markdown' })
  })

  it('offers system settings when the default microphone fails to open or a running stream stays silent', async () => {
    const fallback = vi.mocked(invoke).getMockImplementation()!
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'list_inputs') return []
      if (command === 'start_recording') {
        throw { microphone: true, message: '无法启动麦克风输入流：CoreAudio OSStatus -50' }
      }
      return fallback(command, args)
    })
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: '开始录音' }))
    const alert = await screen.findByRole('alert')
    expect(within(alert).getByText('麦克风未授权或不可用')).toBeTruthy()
    expect(within(alert).getByText(/CoreAudio OSStatus -50/)).toBeTruthy()
    fireEvent.click(within(alert).getByRole('button', { name: '打开系统设置' }))
    expect(invoke).toHaveBeenCalledWith('open_microphone_settings')
    act(() => events.get('recording-error')?.({
      payload: { meeting: 17, microphone: true, message: '2 秒内没有输入样本或电平始终为零' },
    }))
    expect(within(alert).getByText(/2 秒内没有输入样本/)).toBeTruthy()
  })

  it('shows the selected microphone test levels, success and silence guidance', async () => {
    const fallback = vi.mocked(invoke).getMockImplementation()!
    let receiveLevel: ((level: InputLevel) => void) | undefined
    let passTest: (() => void) | undefined
    let failTest: ((error: unknown) => void) | undefined
    vi.mocked(invoke).mockImplementation((command, args) => {
      if (command === 'test_microphone') {
        receiveLevel = (args as { levels: { onmessage: (level: InputLevel) => void } }).levels.onmessage
        return new Promise((resolve, reject) => {
          passTest = () => resolve(undefined)
          failTest = reject
        })
      }
      return fallback(command, args)
    })
    render(<App />)
    const select = await screen.findByLabelText('输入设备')
    await screen.findByRole('option', { name: '测试麦克风 · 默认' })
    fireEvent.change(select, { target: { value: 'input' } })
    fireEvent.click(screen.getByRole('button', { name: '麦克风测试' }))
    expect(invoke).toHaveBeenCalledWith('test_microphone', { device: 'input', levels: expect.anything() })
    expect(screen.getByRole('status').textContent).toContain('3 秒')
    expect((screen.getByRole('button', { name: '开始录音' }) as HTMLButtonElement).disabled).toBe(true)
    act(() => receiveLevel?.({ elapsed_ms: 50, rms: 0.25, peak: 0.5 }))
    expect((screen.getByLabelText('麦克风电平') as HTMLMeterElement).value).toBe(0.25)
    act(() => passTest?.())
    expect(await screen.findByText('检测到麦克风信号')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: '麦克风测试' }))
    act(() => failTest?.({ microphone: true, message: '3 秒内没有输入样本或电平始终为零' }))
    expect(await screen.findByText('麦克风未授权或不可用')).toBeTruthy()
    expect(screen.getByRole('button', { name: '打开系统设置' })).toBeTruthy()
    expect(invoke).not.toHaveBeenCalledWith('start_recording', expect.anything())
  })
})
