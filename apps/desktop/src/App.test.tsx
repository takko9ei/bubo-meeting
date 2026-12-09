import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import { App } from './App'
import type { Bootstrap, InputLevel, MeetingView, Progress, Recording, SummaryStage } from './api'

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
const participant = { id: 42, name: '小林', shortcut: 1, color: '#536a48' }
const secondParticipant = { id: 43, name: '发言人 2', shortcut: 2, color: '#997246' }
const segment = { start_ms: 1250, end_ms: 3000, speaker: null, speaker_name: '未标记', text: '确认设计方案。', uncertain: true }
let view: MeetingView
let initial: Bootstrap

beforeEach(() => {
  view = {
    meeting, participants: [participant], segments: [], audio: { chunks: [], total_duration_ms: 0 },
    notes: [], diarization_intervals: [], speaker_mappings: {}, summary: null, glossary: [],
  }
  initial = {
    acknowledged: true, meetings: [meeting], recording: null, recording_switches: [], processing: null, importing: null,
    summary_enabled: true, asr_model: 'large_v3_turbo',
    preferences: { codex_path: '', summary_timeout_secs: 300, chinese_prompt: true, restore_punctuation: true, glossary: ['SSQ', 'ROS'] },
  }
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'bootstrap') return initial
    if (command === 'open_meeting') return view
    if (command === 'codex_status') return { path: null, version: null, error: '找不到 Codex CLI' }
    if (command === 'set_preferences') return (args as { preferences: Bootstrap['preferences'] }).preferences
    if (command === 'list_inputs') return [{ id: 'input', name: '测试麦克风', is_default: true }]
    if (command === 'mark_speaker') return { at_ms: 3500, resolved: 'shortcut' in (args as object) ? secondParticipant : null }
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
    view.summary_error = '找不到 Codex CLI，请安装后重试'
    let attempts = 0
    vi.mocked(invoke).mockImplementation(async command => {
      if (command === 'bootstrap') return initial
      if (command === 'open_meeting') return { ...view }
      if (command === 'list_inputs') return []
      if (command === 'generate_summary') {
        if (++attempts === 1) {
          view.summary_error = 'Codex 额度已用完，请稍后重试'
          view.summary_error_detail = '退出码：1\nstdout 错误事件尾部（最多 5 条）\nturn.failed · ERROR: 用量已达上限\nstdout 尾部脱敏摘要（最后 5 行）\nitem.completed'
        } else {
          delete view.summary_error
          delete view.summary_error_detail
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
    const details = screen.getByText('查看错误详情').closest('details')!
    expect(details.open).toBe(false)
    fireEvent.click(within(details).getByText('查看错误详情'))
    expect(within(details).getByText(/退出码：1/)).toBeTruthy()
    expect(within(details).getByText(/turn.failed · ERROR: 用量已达上限/)).toBeTruthy()
    expect(within(details).getByText(/stdout 尾部脱敏摘要（最后 5 行）.*item.completed/)).toBeTruthy()
    await waitFor(() => expect((screen.getByRole('button', { name: '重试纪要' }) as HTMLButtonElement).disabled).toBe(false))
    fireEvent.click(screen.getByRole('button', { name: '重试纪要' }))
    fireEvent.click(screen.getByRole('button', { name: '确认并生成' }))
    expect(await screen.findByText(/引用未核实/)).toBeTruthy()
    expect(invoke).toHaveBeenCalledWith('generate_summary', { meeting: 17, consent: true, progress: expect.anything() })
    await waitFor(() => expect((screen.getByLabelText('启用 Codex 纪要') as HTMLInputElement).disabled).toBe(false))
    fireEvent.click(screen.getByLabelText('启用 Codex 纪要'))
    expect(await screen.findByText('纪要功能已关闭')).toBeTruthy()
    expect(invoke).toHaveBeenCalledWith('set_summary_enabled', { enabled: false })
  })

  it('shows summary stages across meeting navigation and waits for cancellation before allowing retry', async () => {
    view.segments = [segment]
    initial.meetings.push({ ...meeting, id: 18, title: '另一场会议' })
    let report: (stage: SummaryStage) => void
    let finish: () => void
    const fallback = vi.mocked(invoke).getMockImplementation()!
    vi.mocked(invoke).mockImplementation((command, args) => {
      if (command === 'open_meeting' && (args as { meeting: number }).meeting === 18) {
        return Promise.resolve({ ...view, meeting: initial.meetings[1] })
      }
      if (command === 'generate_summary') {
        report = (args as { progress: { onmessage: (stage: SummaryStage) => void } }).progress.onmessage
        return new Promise(resolve => {
          finish = () => {
            view = { ...view, summary_error: '已取消生成，可以重试' }
            resolve(undefined)
          }
        })
      }
      return fallback(command, args)
    })
    render(<App />)
    const start = await screen.findByRole('button', { name: '生成纪要' }) as HTMLButtonElement
    const dialog = document.querySelector('dialog')!
    dialog.showModal = () => dialog.setAttribute('open', '')
    dialog.close = () => dialog.removeAttribute('open')
    fireEvent.click(start)
    fireEvent.click(screen.getByRole('button', { name: '确认并生成' }))
    expect(start.disabled).toBe(true)
    expect(screen.getByText('预检中')).toBeTruthy()
    expect(screen.getByText(/已用时 00:00:00/)).toBeTruthy()
    act(() => report('waiting_for_model'))
    expect(screen.getByText('等待模型')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: /另一场会议/ }))
    await screen.findByRole('heading', { name: '另一场会议' })
    act(() => report('checking_citations'))
    fireEvent.click(screen.getByRole('button', { name: /设计周会/ }))
    expect(await screen.findByText('校验引用')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: '取消生成' }))
    expect(invoke).toHaveBeenCalledWith('cancel_summary', { meeting: 17 })
    expect(screen.getByText('正在取消生成…')).toBeTruthy()
    expect((screen.getByRole('button', { name: '生成纪要' }) as HTMLButtonElement).disabled).toBe(true)
    act(() => finish())
    expect(await screen.findByText('待生成 · 已取消生成，可以重试')).toBeTruthy()
    expect((screen.getByRole('button', { name: '重试纪要' }) as HTMLButtonElement).disabled).toBe(false)
  })

  it('shows Codex resolution and saves pronunciation and punctuation settings', async () => {
    let saved = initial.preferences
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'bootstrap') return initial
      if (command === 'open_meeting') return view
      if (command === 'list_inputs') return []
      if (command === 'codex_status') {
        return saved.codex_path
          ? { path: saved.codex_path, version: 'codex-cli 0.173.0', source: 'manual', summary_profile: 'user_config', error_code: null, error: null }
          : { path: null, version: null, source: null, summary_profile: null, error_code: 'CODEX_UNAVAILABLE', error: '找不到 Codex CLI，请安装后重试' }
      }
      if (command === 'set_preferences') {
        saved = (args as { preferences: Bootstrap['preferences'] }).preferences
        return saved
      }
    })
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: '设置' }))
    expect(await screen.findByText('未找到 Codex')).toBeTruthy()
    expect(screen.getByText('纪要参数组 默认参数 · 应用默认')).toBeTruthy()
    expect((screen.getByLabelText('术语表') as HTMLTextAreaElement).value).toBe('SSQ\nROS')
    expect((screen.getByLabelText('纪要生成总超时（秒）') as HTMLInputElement).value).toBe('300')
    fireEvent.change(screen.getByLabelText('Codex CLI 路径'), { target: { value: '/opt/test/bin/codex' } })
    fireEvent.change(screen.getByLabelText('纪要生成总超时（秒）'), { target: { value: '90' } })
    fireEvent.change(screen.getByLabelText('术语表'), { target: { value: ' HRV \n\nSRT' } })
    fireEvent.click(screen.getByLabelText(/中文 Whisper 标点提示/))
    fireEvent.click(screen.getByLabelText('转录后自动补全中文标点'))
    fireEvent.click(screen.getByRole('button', { name: '保存设置' }))
    expect(await screen.findByText('codex-cli 0.173.0')).toBeTruthy()
    expect(screen.getByText('/opt/test/bin/codex')).toBeTruthy()
    expect(screen.getByText('已连接')).toBeTruthy()
    expect(screen.getByText('来源 手动指定')).toBeTruthy()
    expect(screen.getByText('纪要参数组 允许用户配置 · 桥接脚本验证')).toBeTruthy()
    expect(saved).toEqual({
      codex_path: '/opt/test/bin/codex', summary_timeout_secs: 90,
      chinese_prompt: false, restore_punctuation: false, glossary: ['HRV', 'SRT'],
    })
  })

  it('shows live levels and marks from digits or clicks while leaving text input editable', async () => {
    render(<App />)
    const start = await screen.findByRole('button', { name: '开始录音' })
    await waitFor(() => expect((start as HTMLButtonElement).disabled).toBe(false))
    fireEvent.click(start)
    expect(invoke).toHaveBeenCalledWith('start_recording', { meeting: 17, device: null })
    const recording: Recording = { meeting: 17, state: 'recording', elapsed_ms: 2500 }
    act(() => events.get('recording-state')?.({ payload: recording }))
    expect(await screen.findByText('正在录音')).toBeTruthy()
    expect(screen.getByLabelText('录音时长').textContent).toBe('00:00:02')
    const indicator = screen.getByRole('region', { name: '当前发言人' })
    const history = screen.getByRole('region', { name: '标记时间线' })
    const chips = screen.getByRole('group', { name: '发言人快捷键' })
    expect(within(indicator).getByText('未标记')).toBeTruthy()
    act(() => events.get('recording-level')?.({ payload: { meeting: 17, elapsed_ms: 3000, rms: 0.25, peak: 0.5 } }))
    expect((screen.getByLabelText('麦克风电平') as HTMLMeterElement).value).toBe(0.25)

    fireEvent.keyDown(window, { key: '1' })
    expect(within(indicator).getByText('发言人 1')).toBeTruthy()
    expect(within(indicator).getByText('小林')).toBeTruthy()
    expect(indicator.querySelector('.speaker-pulse')).toBeTruthy()
    expect(within(chips).getByRole('button', { name: /小林/, pressed: true })).toBeTruthy()
    expect(within(history).getByText('发言人 1 · 小林')).toBeTruthy()
    expect(await screen.findByText('已切换到发言人 1 · 小林 · 00:03')).toBeTruthy()

    fireEvent.blur(window)
    expect(screen.getByText('点击窗口后可用数字键切换')).toBeTruthy()
    fireEvent.focus(window)
    expect(screen.queryByText('点击窗口后可用数字键切换')).toBeNull()
    fireEvent.click(within(chips).getByRole('button', { name: /发言人 2/ }))
    expect(within(indicator).getByText('发言人 2')).toBeTruthy()
    expect(within(chips).getByRole('button', { name: /发言人 2/, pressed: true })).toBeTruthy()
    expect(within(history).getAllByRole('listitem').map(item => item.textContent)).toEqual([
      '00:03发言人 1 · 小林', '00:03发言人 2',
    ])
    expect(await screen.findByText('已切换到发言人 2 · 00:03')).toBeTruthy()

    fireEvent.keyDown(window, { key: '0' })
    expect(within(indicator).getByText('未标记')).toBeTruthy()
    await screen.findByText('已清除发言人 · 00:03')
    fireEvent.keyDown(screen.getByRole('textbox', { name: '手动笔记' }), { key: '1' })
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === 'mark_speaker')).toEqual([
      ['mark_speaker', { meeting: 17, participant: 42 }],
      ['mark_speaker', { meeting: 17, participant: null, shortcut: 2 }],
      ['mark_speaker', { meeting: 17, participant: null }],
    ])
    fireEvent.click(screen.getByRole('button', { name: '暂停' }))
    expect(invoke).toHaveBeenCalledWith('control_recording', { meeting: 17, control: 'pause' })
  })

  it('restores the current mark and rolls back a switch that could not be saved', async () => {
    initial.recording = { meeting: 17, state: 'recording', elapsed_ms: 6000 }
    initial.recording_switches = [{ at_ms: 4000, participant: 42 }]
    const fallback = vi.mocked(invoke).getMockImplementation()!
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'mark_speaker') throw '保存发言人失败'
      return fallback(command, args)
    })
    render(<App />)
    const indicator = await screen.findByRole('region', { name: '当前发言人' })
    expect(within(indicator).getByText('小林')).toBeTruthy()
    fireEvent.keyDown(window, { key: '3' })
    expect(within(indicator).getByText('发言人 3')).toBeTruthy()
    expect((await screen.findByRole('alert')).textContent).toContain('保存发言人失败')
    expect(within(indicator).getByText('小林')).toBeTruthy()
    expect(within(screen.getByRole('region', { name: '标记时间线' })).getAllByRole('listitem')).toHaveLength(1)
  })

  it('changes the ASR model and exposes download progress and retry for an existing transcript', async () => {
    view.audio = { chunks: [{}], total_duration_ms: 5000 }
    view.segments = [segment]
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: '设置' }))
    const setting = screen.getByLabelText('ASR 模型') as HTMLSelectElement
    expect(setting.value).toBe('large_v3_turbo')
    fireEvent.change(setting, { target: { value: 'base' } })
    await waitFor(() => expect(setting.value).toBe('base'))
    expect(invoke).toHaveBeenCalledWith('set_asr_model', { model: 'base' })
    fireEvent.click(screen.getByRole('button', { name: '返回会议' }))
    expect(screen.getByText('ASR 模型 · Whisper base')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: '重新处理' }))
    const progress: Progress = { meeting: 17, stage: 'models', percent: 9, message: '下载 ggml-base.bin · 52% · 第 2/3 次' }
    act(() => events.get('pipeline-progress')?.({ payload: progress }))
    expect(within(screen.getByRole('region', { name: '转录与分离' })).getByRole('status').textContent).toContain('52% · 第 2/3 次')
    act(() => events.get('pipeline-progress')?.({ payload: { ...progress, stage: 'failed', message: '下载或校验模型 ggml-base.bin 失败' } }))
    expect(screen.getByRole('alert').textContent).toContain('下载或校验模型 ggml-base.bin 失败')
    const retry = screen.getByRole('button', { name: '重试处理' }) as HTMLButtonElement
    await waitFor(() => expect(retry.disabled).toBe(false))
    fireEvent.click(retry)
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === 'start_pipeline')).toHaveLength(2)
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
    expect(within(screen.getByRole('region', { name: '录音' })).getByRole('status').textContent).toContain('3 秒')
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
