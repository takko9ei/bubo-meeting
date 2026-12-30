import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import { App } from './App'
import type { Bootstrap, InputLevel, Meeting, MeetingView, Participant, Progress, QuestionRequest, Recording, SummaryItem, SummaryStage } from './api'

const events = vi.hoisted(() => new Map<string, (event: { payload: unknown }) => void>())
HTMLDialogElement.prototype.showModal = function () { this.setAttribute('open', '') }
HTMLDialogElement.prototype.close = function () { this.removeAttribute('open') }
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

const meeting: Meeting = { id: 17, title: '设计周会', created_at_ms: 1796781600000, title_source: 'manual' }
const participant: Participant = { id: 42, name: '小林', shortcut: 1, color: '#536a48', source: 'manual' }
const secondParticipant: Participant = { id: 43, name: '发言人 2', shortcut: 2, color: '#997246', source: 'manual' }
const segment = { start_ms: 1250, end_ms: 3000, speaker: null, speaker_name: '未标记', text: '确认设计方案。', uncertain: true }
const verifiedSource = { start_ms: 1250, end_ms: 3000, verified: true }
let view: MeetingView
let initial: Bootstrap

beforeEach(() => {
  // Keep Tauri's real Window.onCloseRequested implementation, including its
  // automatic destroy if the handler ever omits preventDefault().
  vi.stubGlobal('__TAURI_EVENT_PLUGIN_INTERNALS__', { unregisterListener() {} })
  vi.stubGlobal('__TAURI_INTERNALS__', {
    metadata: { currentWindow: { label: 'main' } },
    transformCallback: (callback: unknown) => callback,
    invoke: async (cmd: string, args: { event: string; handler: (event: { payload: unknown }) => void }) => {
      if (cmd === 'plugin:event|listen') { events.set(args.event, args.handler); return 1 }
      if (cmd !== 'plugin:event|unlisten') return invoke(cmd, args)
    },
  })
  view = {
    meeting, participants: [participant], segments: [], audio: { chunks: [], total_duration_ms: 0 },
    notes: [], automatic_speakers: [], speaker_mappings: {}, summary: null, glossary: [],
  }
  initial = {
    acknowledged: true, meetings: [meeting], recording: null, recording_switches: [], processing: null, importing: null,
    summary_enabled: true, asr_model: 'large_v3_turbo',
    preferences: { codex_path: '', codex_model: '', summary_timeout_secs: 300, chinese_prompt: true, restore_punctuation: true, glossary: ['SSQ', 'ROS'] },
  }
  vi.mocked(invoke).mockImplementation(async (command, args) => {
    if (command === 'bootstrap') return initial
    if (command === 'open_meeting') return view
    if (command === 'list_meetings') return initial.meetings
    if (command === 'codex_status') return { path: null, version: null, error: '找不到 Codex CLI' }
    if (command === 'set_preferences') return (args as { preferences: Bootstrap['preferences'] }).preferences
    if (command === 'list_inputs') return [{ id: 'input', name: '测试麦克风', is_default: true }]
    if (command === 'mark_speaker') return { at_ms: 3500, resolved: 'shortcut' in (args as object) ? secondParticipant : null }
    return undefined
  })
})

afterEach(async () => {
  cleanup()
  // Allow the subscription promises to run Tauri's unlisten before teardown.
  await Promise.resolve()
  document.body.inert = false
  vi.unstubAllGlobals()
  vi.clearAllMocks()
  events.clear()
})

const requestClose = () => events.get('tauri://close-requested')!({ payload: null })
const destroyed = () => vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === 'plugin:window|destroy')

describe('Bubo Meeting', () => {
  it('flushes before debounce, coalesces close requests and waits for the latest revision', async () => {
    const fallback = vi.mocked(invoke).getMockImplementation()!
    const writes: (() => void)[] = []
    vi.mocked(invoke).mockImplementation(async (cmd, args) => {
      if (cmd === 'save_notes') return new Promise<void>(done => writes.push(done))
      return fallback(cmd, args)
    })
    render(<App />)
    const field = await screen.findByRole('textbox', { name: '手动笔记' })
    fireEvent.change(field, { target: { value: '甲初稿' } })
    act(() => { requestClose(); requestClose() })
    expect(writes).toHaveLength(1)
    fireEvent.change(field, { target: { value: '甲：金曜は候補' } })
    await act(async () => writes[0]())
    expect(destroyed()).toHaveLength(0)
    expect(invoke).toHaveBeenCalledWith('save_notes', { meeting: 17, text: '甲：金曜は候補' })
    await act(async () => writes[1]())
    await act(async () => requestClose())
    expect(destroyed()).toEqual([['plugin:window|destroy', { label: 'main' }]])
  })

  it('keeps the draft on failed close and never resumes closing on manual retry', async () => {
    render(<App />)
    const field = await screen.findByRole('textbox', { name: '手动笔记' }) as HTMLTextAreaElement
    fireEvent.change(field, { target: { value: '甲未保存' } })
    vi.mocked(invoke).mockRejectedValueOnce(new Error('disk full'))
    await act(async () => requestClose())
    expect(screen.getByText('已取消关闭。')).toBeTruthy()
    expect(field.value).toBe('甲未保存')
    expect(document.activeElement).toBe(field)
    fireEvent.click(screen.getByRole('button', { name: '重试保存' }))
    await screen.findByText('已保存到本机')
    expect(destroyed()).toHaveLength(0)
    vi.mocked(invoke).mockRejectedValueOnce(new Error('destroy failed'))
    await act(async () => requestClose())
    expect(document.body.inert).toBe(false)
    expect(screen.getByText(/窗口未能关闭/)).toBeTruthy()
    await act(async () => requestClose())
    expect(destroyed()).toHaveLength(2)
  })

  it('cancels close during composition or a pending manual save without aborting the write', async () => {
    render(<App />)
    const field = await screen.findByRole('textbox', { name: '手动笔记' })
    fireEvent.compositionStart(field)
    fireEvent.change(field, { target: { value: 'きん' } })
    await act(async () => requestClose())
    expect(screen.getByText(/请先完成输入/)).toBeTruthy()
    expect(invoke).not.toHaveBeenCalledWith('save_notes', expect.anything())
    fireEvent.compositionEnd(field)
    fireEvent.change(field, { target: { value: '金曜' } })
    let finish = () => {}
    vi.mocked(invoke).mockReturnValueOnce(new Promise<void>(done => { finish = done }))
    fireEvent.keyDown(field, { key: 's', metaKey: true })
    act(() => { requestClose() })
    fireEvent.click(screen.getByRole('button', { name: '取消关闭' }))
    await act(async () => finish())
    expect(screen.getByText('已保存到本机')).toBeTruthy()
    expect(destroyed()).toHaveLength(0)
    await act(async () => requestClose())
    expect(destroyed()).toHaveLength(1)
    expect(vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === 'save_notes')).toHaveLength(1)
  })

  it('autosaves only settled text after input method composition and a typing pause', async () => {
    render(<App />)
    const field = await screen.findByRole('textbox', { name: '手动笔记' })
    vi.useFakeTimers()
    try {
      fireEvent.compositionStart(field)
      fireEvent.change(field, { target: { value: 'きん' } })
      await act(() => vi.advanceTimersByTimeAsync(1000))
      fireEvent.compositionEnd(field)
      fireEvent.change(field, { target: { value: '金曜' } })
      await act(() => vi.advanceTimersByTimeAsync(500))
      fireEvent.change(field, { target: { value: '金曜は候補' } })
      await act(() => vi.advanceTimersByTimeAsync(500))
      expect(invoke).not.toHaveBeenCalledWith('save_notes', expect.anything())
      await act(() => vi.advanceTimersByTimeAsync(200))
      expect(invoke).toHaveBeenCalledWith('save_notes', { meeting: 17, text: '金曜は候補' })
      expect(screen.getByText('已保存到本机')).toBeTruthy()
    } finally {
      vi.useRealTimers()
    }
  })

  it('serializes manual notes before switching and preserves newer edits across stale refreshes', async () => {
    const other = { ...meeting, id: 18, title: '第二场定例会' }
    initial.meetings.push(other)
    const saved = new Map([[17, '原笔记'], [18, '別の会議']])
    const fallback = vi.mocked(invoke).getMockImplementation()!
    const complete: (() => void)[] = []
    vi.mocked(invoke).mockImplementation(async (cmd, args) => {
      const { meeting: id, text } = (args ?? {}) as { meeting: number; text: string }
      if (cmd === 'open_meeting') return { ...view, meeting: id === 17 ? meeting : other, notes: [{ at_ms: null, text: saved.get(id) }] }
      if (cmd === 'save_notes') {
        await new Promise<void>(resolve => complete.push(resolve))
        saved.set(id, text)
        return
      }
      return fallback(cmd, args)
    })
    render(<App />)
    const field = await screen.findByDisplayValue('原笔记') as HTMLTextAreaElement
    fireEvent.change(field, { target: { value: '甲初稿' } })
    fireEvent.keyDown(field, { key: 's', metaKey: true })
    expect(screen.getByText('正在保存…')).toBeTruthy()
    fireEvent.change(field, { target: { value: '甲更新：金曜は候補' } })
    await act(async () => events.get('pipeline-progress')?.({ payload: { meeting: 17, stage: 'completed', percent: 100 } }))
    expect(field.value).toBe('甲更新：金曜は候補')
    fireEvent.click(screen.getByRole('button', { name: /第二场定例会/ }))
    expect(complete).toHaveLength(1)
    await act(async () => complete[0]())
    expect(complete).toHaveLength(2)
    expect(field.value).toBe('甲更新：金曜は候補')
    expect(saved.get(17)).toBe('甲初稿')
    await act(async () => complete[1]())
    expect(await screen.findByDisplayValue('別の会議')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: /设计周会/ }))
    expect(await screen.findByDisplayValue('甲更新：金曜は候補')).toBeTruthy()
    expect(saved.get(18)).toBe('別の会議')
    expect(vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === 'save_notes').map(([, args]) => args))
      .toEqual([{ meeting: 17, text: '甲初稿' }, { meeting: 17, text: '甲更新：金曜は候補' }])
  })

  it('stops navigation, creation, export and summary on unsaved notes, then retries locally', async () => {
    initial.meetings.push({ ...meeting, id: 18, title: '第二场定例会' })
    view.segments = [segment]
    let fail = true
    const fallback = vi.mocked(invoke).getMockImplementation()!
    vi.mocked(invoke).mockImplementation(async (cmd, args) => {
      if (cmd === 'save_notes' && fail) throw new Error('注入写入失败')
      return fallback(cmd, args)
    })
    render(<App />)
    const field = await screen.findByRole('textbox', { name: '手动笔记' }) as HTMLTextAreaElement
    fireEvent.change(field, { target: { value: '未保存的甲场草稿' } })
    fireEvent.click(screen.getByRole('button', { name: /第二场定例会/ }))
    expect(await screen.findByText(/草稿仅在当前窗口/)).toBeTruthy()
    expect(document.activeElement).toBe(field)
    expect(window.dispatchEvent(new Event('beforeunload', { cancelable: true }))).toBe(false)
    await act(async () => fireEvent.click(screen.getByRole('button', { name: /新建/ })))
    const format = screen.getByLabelText('导出会议')
    await act(async () => fireEvent.change(format, { target: { value: 'markdown' } }))
    fireEvent.click(screen.getByRole('button', { name: '生成纪要' }))
    fireEvent.click(screen.getByRole('button', { name: '确认并生成' }))
    expect(field.value).toBe('未保存的甲场草稿')
    expect(invoke).not.toHaveBeenCalledWith('open_meeting', { meeting: 18 })
    expect(invoke).not.toHaveBeenCalledWith('create_meeting')
    expect(invoke).not.toHaveBeenCalledWith('export_meeting', expect.anything())
    expect(invoke).not.toHaveBeenCalledWith('generate_summary', expect.anything())
    fail = false
    fireEvent.click(screen.getByRole('button', { name: '重试保存' }))
    expect(await screen.findByText('已保存到本机')).toBeTruthy()
    expect(window.dispatchEvent(new Event('beforeunload', { cancelable: true }))).toBe(true)
    await act(async () => fireEvent.change(format, { target: { value: 'txt' } }))
    expect(invoke).toHaveBeenCalledWith('export_meeting', { meeting: 17, format: 'txt' })
    expect(invoke).not.toHaveBeenCalledWith('generate_summary', expect.anything())
  })

  it('keeps opening, importing and saving mutually exclusive in the recording entry', async () => {
    const fallback = vi.mocked(invoke).getMockImplementation()!
    let finishStart = () => {}
    let cancelImport = () => {}
    vi.mocked(invoke).mockImplementation((command, args) => {
      if (command === 'start_recording') return new Promise(resolve => { finishStart = () => resolve(undefined) })
      if (command === 'import_audio') return new Promise(resolve => { cancelImport = () => resolve(false) })
      return fallback(command, args)
    })
    render(<App />)
    const start = await screen.findByRole('button', { name: '开始录音' })
    const load = screen.getByRole('button', { name: '选择 WAV 文件' }) as HTMLButtonElement
    fireEvent.click(load)
    fireEvent.click(load)
    fireEvent.click(start)
    expect(screen.getByText(/选择文件后/)).toBeTruthy()
    expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === 'import_audio')).toHaveLength(1)
    expect(invoke).not.toHaveBeenCalledWith('start_recording', expect.anything())
    await act(async () => cancelImport())
    expect(load.disabled).toBe(false)

    fireEvent.click(start)
    fireEvent.click(start)
    expect(await screen.findByText('正在打开麦克风…')).toBeTruthy()
    expect(load.disabled).toBe(true)
    expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === 'start_recording')).toHaveLength(1)
    await act(async () => {
      events.get('recording-state')?.({ payload: { meeting: 17, state: 'recording', elapsed_ms: 6000 } })
      finishStart()
    })
    const stop = screen.getByRole('button', { name: '结束并保存' })
    fireEvent.click(stop)
    fireEvent.click(stop)
    expect(await screen.findByText('正在保存录音')).toBeTruthy()
    expect(vi.mocked(invoke).mock.calls.filter(([name]) => name === 'control_recording')).toHaveLength(1)
    expect(screen.queryByRole('button', { name: '开始录音' })).toBeNull()

    view = { ...view, audio: { chunks: [{}], total_duration_ms: 6000 }, audio_health: 'saved' }
    await act(async () => events.get('recording-state')?.({ payload: { meeting: 17, state: 'idle', elapsed_ms: 6000 } }))
    expect(await screen.findByText('音频已保存')).toBeTruthy()
  })

  it.each([0, 5000])('keeps a saved document accessible when only %i ms of its audio can be read', async duration => {
    const speech = { asr: 'completed', diarization: 'failed', has_saved_transcript: true, has_cluster_choices: false } as const
    view = { ...view, audio_health: 'transcript_mismatch',
      audio: { chunks: duration ? [{}] : [], total_duration_ms: duration },
      segments: [{ ...segment, start_ms: 7500, end_ms: 8500, text: '末段决定保留原文。' }],
      notes: [{ at_ms: null, text: '原笔记' }],
      speech_status: speech,
      summary: { overview: [{ text: '已保存的纪要', citations: [] }], topics: [], viewpoints: [], conclusions: [], actions: [], open_questions: [] },
    }
    render(<App />)
    const recovery = await screen.findByRole('region', { name: '录音恢复' })
    expect(within(recovery).getByRole('status').textContent).toContain('无法核对完整录音')
    expect(within(recovery).getByRole('link').getAttribute('href')).toBe('#transcript-title')
    expect(within(screen.getByRole('region', { name: '转录稿' })).getByText('末段决定保留原文。')).toBeTruthy()
    expect(screen.getByDisplayValue('原笔记')).toBeTruthy()
    expect(screen.getByRole('region', { name: '纪要正文' }).textContent).toContain('已保存的纪要')
    expect(screen.queryByText('音频已保存')).toBeNull()
    expect(screen.queryByRole('button', { name: /开始录音|选择 WAV 文件|重新处理|开始转录|重新转录|只重试分离/ })).toBeNull()
    fireEvent.change(screen.getByRole('combobox', { name: '导出会议' }), { target: { value: 'json' } })
    await waitFor(() => expect(invoke).toHaveBeenCalledWith('export_meeting', { meeting: 17, format: 'json' }))
  })

  it('offers processing of the recovered recording and protects unreadable existing files', async () => {
    view = { ...view, audio: { chunks: [{}], total_duration_ms: 5000 }, audio_health: 'recovered' }
    const app = render(<App />)
    expect(await screen.findByText('已恢复录音')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: '开始转录' }))
    expect(invoke).toHaveBeenCalledWith('start_pipeline', { meeting: 17, options: {
      language: 'auto', expected_speakers: null, fresh: false,
    } })
    app.unmount()

    view = { ...view, audio: { chunks: [], total_duration_ms: 0 }, audio_health: 'unavailable' }
    render(<App />)
    expect(await screen.findByText(/原音频文件仍保留/)).toBeTruthy()
    expect(screen.queryByRole('button', { name: '开始录音' })).toBeNull()
    expect(screen.queryByRole('button', { name: '选择 WAV 文件' })).toBeNull()
    expect(screen.queryByRole('button', { name: '开始转录' })).toBeNull()
  })

  it('explains a single automatic group and keeps the expected count empty', async () => {
    view = { ...view,
      audio: { total_duration_ms: 9000, chunks: [{}] },
      automatic_speakers: [{ label: 'speaker_00', name: '说话人 A' }],
      segments: [{ ...segment, speaker: 'speaker_00', speaker_name: '说话人 A' }],
    }
    render(<App />)
    const audio = await screen.findByRole('region', { name: '转录与分离' })
    expect(within(audio).getByText(/分离得到 1 个发言人组/)).toBeTruthy()
    expect(within(audio).getByText(/填写「预计人数」后重新处理/)).toBeTruthy()
    const count = within(audio).getByRole('spinbutton', { name: '预计人数' }) as HTMLInputElement
    expect(count.value).toBe('')
    fireEvent.click(within(audio).getByRole('button', { name: '重新处理' }))
    expect(invoke).toHaveBeenCalledWith('start_pipeline', { meeting: 17,
      options: { language: 'auto', expected_speakers: null, fresh: false },
    })
  })

  it('regroups one saved draft only with a valid count, without falling back to ASR', async () => {
    view = { ...view,
      audio: { total_duration_ms: 9000, chunks: [{}] },
      automatic_speakers: [{ label: 'speaker_00', name: '说话人 A' }],
      segments: [{ ...segment, speaker: 'speaker_00', speaker_name: '说话人 A' }],
      speech_status: { asr: 'completed', diarization: 'completed', has_saved_transcript: true, has_cluster_choices: false },
    }
    render(<App />)
    const panel = await screen.findByRole('region', { name: '转录与分离' })
    const count = within(panel).getByLabelText('预计人数') as HTMLInputElement
    const regroup = within(panel).getByRole('button', { name: '按人数分离' }) as HTMLButtonElement
    expect(count.value).toBe('')
    for (const value of ['', '1', '2.5', '256']) {
      fireEvent.change(count, { target: { value } })
      expect(regroup.disabled).toBe(true)
      fireEvent.submit(count.form!)
    }
    expect(invoke).not.toHaveBeenCalledWith('retry_diarization', expect.anything())
    fireEvent.change(count, { target: { value: '2' } })
    expect(regroup.disabled).toBe(false)
    fireEvent.click(regroup)
    expect(invoke).toHaveBeenCalledWith('retry_diarization', { meeting: 17, expectedSpeakers: 2 })
    expect(invoke).not.toHaveBeenCalledWith('start_pipeline', expect.anything())
    view = { ...view, speech_status: { ...view.speech_status!, diarization: 'cancelled' } }
    act(() => events.get('pipeline-progress')?.({ payload: { meeting: 17, stage: 'cancelled', percent: 100, message: null } }))
    expect(await within(panel).findByText('发言人分离已取消。')).toBeTruthy()
    expect(within(screen.getByRole('region', { name: '转录稿' })).getByText(segment.text)).toBeTruthy()
    expect(within(panel).getByRole('button', { name: '按人数分离' })).toBeTruthy()
    fireEvent.click(within(panel).getByRole('button', { name: '重新转录' }))
    expect(invoke).toHaveBeenCalledWith('start_pipeline', { meeting: 17,
      options: { language: 'auto', expected_speakers: 2, fresh: false },
    })
  })

  it('does not offer regrouping for a hand-merged anonymous group with no name mapping', async () => {
    view = { ...view,
      audio: { total_duration_ms: 9000, chunks: [{}] },
      automatic_speakers: [{ label: 'speaker_00', name: '说话人 A' }],
      segments: [segment],
      speech_status: { asr: 'completed', diarization: 'completed', has_saved_transcript: true, has_cluster_choices: true },
    }
    render(<App />)
    const panel = await screen.findByRole('region', { name: '转录与分离' })
    expect(within(panel).getByText(/已保留手动整理的分组/)).toBeTruthy()
    expect(within(panel).queryByRole('button', { name: '按人数分离' })).toBeNull()
    expect(screen.getByRole('button', { name: /只改这一段的发言人/ })).toBeTruthy()
  })

  it('creates a default-titled meeting and edits its name from the list and the detail header', async () => {
    const newMeeting: Meeting = { ...meeting, id: 18, title: '2026-12-09 10:30 会议', title_source: 'auto' }
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'bootstrap') return initial
      if (command === 'list_inputs') return []
      if (command === 'open_meeting') return view
      if (command === 'create_meeting') {
        view = { ...view, meeting: newMeeting }
        return newMeeting
      }
      if (command === 'rename_meeting') {
        const updated: Meeting = { ...view.meeting, title: (args as { name: string }).name, title_source: 'manual' }
        view = { ...view, meeting: updated }
        return updated
      }
    })
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: /新建/ }))
    expect(await screen.findByRole('heading', { name: newMeeting.title })).toBeTruthy()
    expect(invoke).toHaveBeenCalledWith('create_meeting')

    const list = screen.getByRole('navigation', { name: '选择会议' })
    fireEvent.doubleClick(within(list).getByRole('button', { name: /10:30 会议/ }))
    const listInput = screen.getByRole('textbox', { name: '会议列表中的会议名称' })
    fireEvent.change(listInput, { target: { value: '  新设计周会  ' } })
    fireEvent.submit(listInput.closest('form')!)
    expect(await screen.findByRole('heading', { name: '新设计周会' })).toBeTruthy()
    expect(invoke).toHaveBeenCalledWith('rename_meeting', { meeting: 18, name: '新设计周会' })

    fireEvent.click(screen.getByRole('button', { name: '重命名' }))
    const detailInput = screen.getByRole('textbox', { name: '会议标题' })
    fireEvent.change(detailInput, { target: { value: '取消此编辑' } })
    fireEvent.keyDown(detailInput, { key: 'Escape' })
    expect(screen.getByRole('heading', { name: '新设计周会' })).toBeTruthy()
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === 'rename_meeting')).toHaveLength(1)
    fireEvent.doubleClick(screen.getByRole('heading', { name: '新设计周会' }))
    const secondEdit = screen.getByRole('textbox', { name: '会议标题' })
    fireEvent.change(secondEdit, { target: { value: '设计决策会' } })
    fireEvent.submit(secondEdit.closest('form')!)
    expect(await screen.findByRole('heading', { name: '设计决策会' })).toBeTruthy()
    expect(within(list).getByRole('button', { name: /设计决策会/ })).toBeTruthy()
  })

  it('exports from the context submenu and confirms deletion with duration before focusing a neighbor', async () => {
    const newer = { ...meeting, id: 18, title: '新会议' }
    const older = { ...meeting, id: 16, title: '旧会议' }
    initial.meetings = [newer, meeting, older]
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'bootstrap') return initial
      if (command === 'list_inputs') return []
      if (command === 'meeting_audio_duration') return 62000
      if (command === 'open_meeting') {
        const id = (args as { meeting: number }).meeting
        return { ...view, meeting: initial.meetings.find(meeting => meeting.id === id) }
      }
    })
    render(<App />)
    const list = await screen.findByRole('navigation', { name: '选择会议' })
    const row = within(list).getByRole('button', { name: /设计周会/ })
    fireEvent.click(row)
    await screen.findByRole('heading', { name: '设计周会' })

    fireEvent.contextMenu(row, { clientX: 100, clientY: 200 })
    let menu = screen.getByRole('menu', { name: '设计周会 的操作' })
    fireEvent.click(within(menu).getByRole('menuitem', { name: '导出' }))
    const formats = within(menu).getByRole('group', { name: '导出格式' })
    expect(within(formats).getAllByRole('menuitem').map(item => item.textContent)).toEqual(['MD', 'TXT', 'JSON'])
    fireEvent.click(within(formats).getByRole('menuitem', { name: 'JSON' }))
    expect(invoke).toHaveBeenCalledWith('export_meeting', { meeting: 17, format: 'json' })
    await waitFor(() => expect((screen.getByRole('button', { name: '删除会议' }) as HTMLButtonElement).disabled).toBe(false))

    fireEvent.contextMenu(row)
    menu = screen.getByRole('menu')
    fireEvent.click(within(menu).getByRole('menuitem', { name: '删除会议' }))
    const dialog = await screen.findByRole('dialog', { name: '确认删除会议' })
    expect(within(dialog).getByText('设计周会')).toBeTruthy()
    expect(within(dialog).getByText('00:01:02')).toBeTruthy()
    expect(invoke).toHaveBeenCalledWith('meeting_audio_duration', { meeting: 17 })
    expect(invoke).not.toHaveBeenCalledWith('delete_meeting', { meeting: 17 })
    fireEvent.click(within(dialog).getByRole('button', { name: '取消' }))
    expect(document.activeElement).toBe(row)
    fireEvent.keyDown(row, { key: 'Delete' })
    fireEvent.click(within(await screen.findByRole('dialog', { name: '确认删除会议' })).getByRole('button', { name: '确认删除' }))
    expect(await screen.findByRole('heading', { name: '旧会议' })).toBeTruthy()
    expect(within(list).queryByRole('button', { name: /设计周会/ })).toBeNull()
    const previousRow = within(list).getByRole('button', { name: /旧会议/ })
    await waitFor(() => expect(document.activeElement).toBe(previousRow))
    expect(invoke).toHaveBeenCalledWith('delete_meeting', { meeting: 17 })

    fireEvent.keyDown(previousRow, { key: 'Backspace' })
    fireEvent.click(within(await screen.findByRole('dialog', { name: '确认删除会议' })).getByRole('button', { name: '确认删除' }))
    expect(await screen.findByRole('heading', { name: '新会议' })).toBeTruthy()
    await waitFor(() => expect(document.activeElement).toBe(within(list).getByRole('button', { name: /新会议/ })))
    expect(invoke).toHaveBeenCalledWith('delete_meeting', { meeting: 16 })
  })

  it('assigns every paragraph of an anonymous speaker and keeps the uncertainty marker', async () => {
    view.automatic_speakers = [{ label: 'speaker_00', name: '说话人 A' }]
    view.segments = [
      { ...segment, speaker: 'speaker_00', speaker_name: '说话人 A', uncertain: false },
      { ...segment, start_ms: 5000, end_ms: 6500, speaker: 'speaker_00', speaker_name: '说话人 A', text: '下一步安排。' },
      { ...segment, start_ms: 8000, end_ms: 9000, speaker: 42, speaker_name: '小林', uncertain: false, text: '手动标记。' },
    ]
    vi.mocked(invoke).mockImplementation(async command => {
      if (command === 'bootstrap') return initial
      if (command === 'list_inputs') return []
      if (command === 'open_meeting') return view
      if (command === 'map_speaker') view = { ...view, speaker_mappings: { speaker_00: 42 } }
    })
    render(<App />)
    const transcript = await screen.findByRole('region', { name: '转录稿' })
    const speakers = screen.getByRole('region', { name: '本次会议的发言人' })
    fireEvent.click(within(speakers).getByText('自动分组'))
    expect(within(transcript).getAllByText('说话人 A')).toHaveLength(2)
    expect(within(transcript).getAllByText('不确定')).toHaveLength(1)
    const anonymous = within(speakers).getByRole('button', { name: '说话人 A' })
    const row = anonymous.closest('li')!
    expect(within(row).getByText('2 段')).toBeTruthy()
    fireEvent.click(anonymous)
    fireEvent.click(within(row).getByRole('button', { name: '将此分组指派给…' }))
    fireEvent.change(within(row).getByRole('combobox', { name: '指派此分组' }), { target: { value: '42' } })
    expect(invoke).not.toHaveBeenCalledWith('map_speaker', expect.anything())
    fireEvent.click(within(row).getByRole('button', { name: '保存指派' }))

    expect(await within(speakers).findByText('3 段')).toBeTruthy()
    expect(within(speakers).getByRole('button', { name: '说话人 A · 小林' })).toBeTruthy()
    expect(within(transcript).getAllByText('小林').map(label => label.style.getPropertyValue('--speaker-color')))
      .toEqual(['#536a48', '#536a48', '#536a48'])
    expect(within(transcript).getAllByText('小林')).toHaveLength(3)
    expect(within(transcript).getAllByText('不确定')).toHaveLength(1)
    expect(invoke).toHaveBeenCalledWith('map_speaker', { meeting: 17, label: 'speaker_00', participant: 42 })
  })

  it('creates all nine visible recording slots with the number keys', async () => {
    initial.recording = { meeting: 17, state: 'recording', elapsed_ms: 6000 }
    view.participants = []
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'bootstrap') return initial
      if (command === 'list_inputs') return []
      if (command === 'open_meeting') return view
      if (command === 'mark_speaker') {
        const { shortcut } = args as { shortcut: number }
        return { at_ms: 6000 + shortcut, resolved: {
          ...participant, id: 50 + shortcut, name: `发言人 ${shortcut}`, shortcut,
        } }
      }
    })
    render(<App />)
    const chips = await screen.findByRole('group', { name: '发言人快捷键' })
    expect(within(chips).getAllByRole('button', { name: /按 \d 添加/ })).toHaveLength(9)
    for (let shortcut = 1; shortcut <= 9; shortcut++) {
      fireEvent.keyDown(window, { key: String(shortcut) })
      expect(await within(chips).findByRole('button', { name: new RegExp(`发言人 ${shortcut}`), pressed: true })).toBeTruthy()
      expect(invoke).toHaveBeenCalledWith('mark_speaker', { meeting: 17, participant: null, shortcut })
    }
    expect(within(chips).queryByRole('button', { name: /按 \d 添加/ })).toBeNull()
  })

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
    view.meeting = { ...meeting, title: '2026-12-09 10:00 会议', title_source: 'auto' }
    initial.meetings = [view.meeting]
    view.segments = [segment]
    view.summary_error = '找不到 Codex CLI，请安装后重试'
    let attempts = 0
    vi.mocked(invoke).mockImplementation(async command => {
      if (command === 'bootstrap') return initial
      if (command === 'open_meeting') return { ...view }
      if (command === 'list_meetings') return [view.meeting]
      if (command === 'list_inputs') return []
      if (command === 'generate_summary') {
        if (++attempts === 1) {
          view.summary_error = 'Codex 额度已用完，请稍后重试'
          view.summary_error_detail = '退出码：1\nstdout 错误事件尾部（最多 5 条）\nturn.failed · ERROR: 用量已达上限\nstdout 尾部脱敏摘要（最后 5 行）\nitem.completed'
        } else {
          delete view.summary_error
          delete view.summary_error_detail
          view.meeting = { ...view.meeting, title: '设计方案确认' }
          view.summary = {
            title: '设计方案确认',
            codex_fallback_model: 'gpt-6-luna',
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
    expect(await screen.findByRole('button', { name: /查看未核实的引用/ })).toBeTruthy()
    expect(screen.getByText('gpt-6-luna')).toBeTruthy()
    expect(screen.getByRole('heading', { name: '设计方案确认' })).toBeTruthy()
    expect(within(screen.getByRole('navigation', { name: '选择会议' })).getByRole('button', { name: /设计方案确认/ })).toBeTruthy()
    expect(invoke).toHaveBeenCalledWith('generate_summary', { meeting: 17, consent: true, progress: expect.anything() })
    await waitFor(() => expect((screen.getByLabelText('启用 Codex 纪要') as HTMLInputElement).disabled).toBe(false))
    fireEvent.click(screen.getByLabelText('启用 Codex 纪要'))
    expect(await screen.findByText('纪要功能已关闭')).toBeTruthy()
    expect(invoke).toHaveBeenCalledWith('set_summary_enabled', { enabled: false })
  })

  it('leads with a readable overview and keeps the complete breakdown intact', async () => {
    const overview: SummaryItem = {
      text: '先在图书馆试行新路线，确认标牌和回收点的人流后再安排其他地点。',
      citations: [verifiedSource],
    }
    view.summary = {
      overview: [overview], topics: [{ ...overview }], conclusions: [{ ...overview }],
      viewpoints: [{ ...overview, speaker: '小林' }], open_questions: [],
      actions: [{ item: { ...overview, text: '更新入口指示牌。' }, owner: '小林', due: '周五' }],
    }
    view.segments = [segment]
    render(<App />)
    const reading = await screen.findByRole('region', { name: '纪要正文' })
    expect(reading.querySelector('.summary-lead')?.textContent).toContain(overview.text)
    // The attributed viewpoint must survive even when the wording and citation match.
    expect(within(reading).getAllByText(overview.text)).toHaveLength(2)
    expect(within(reading).getByText('小林 ·')).toBeTruthy()
    expect(within(reading).getByRole('heading', { name: '后续行动' })).toBeTruthy()
    expect(within(reading).getByText('负责人 小林')).toBeTruthy()
    expect(within(reading).getByText('截止 周五')).toBeTruthy()
    expect(within(reading).queryByRole('heading', { name: '待确认' })).toBeNull()
    const details = screen.getByText('查看完整纪要').closest('details')!
    expect(details.open).toBe(false)
    details.open = true
    expect(within(details).getByRole('heading', { name: '议题' })).toBeTruthy()
    expect(within(details).getByRole('heading', { name: '结论' })).toBeTruthy()
    expect(within(details).getAllByText(overview.text)).toHaveLength(4)
    expect(within(details).getAllByText('00:00:01.250–00:00:03.000')).toHaveLength(5)
  })

  it('reveals the exact range, focuses a verified transcript turn, and leaves legacy references unlinked', async () => {
    view.segments = [segment, { ...segment, start_ms: 4000, end_ms: 5000, text: '这个片段不属于第一条引用。' }]
    view.summary = {
      overview: [{ text: '已确认设计。', citations: [verifiedSource, { ...verifiedSource, start_ms: -300, verified: false },
        { start_ms: 20_000, end_ms: 22_300, verified: true }] }],
      topics: [], conclusions: [], viewpoints: [], actions: [], open_questions: [],
    }
    render(<App />)
    const reading = await screen.findByRole('region', { name: '纪要正文' })
    const source = within(reading).getByRole('button', { name: '查看转录来源 00:00:01.250–00:00:03.000' })
    expect(source.textContent).toBe('00:01')
    expect(source.getAttribute('aria-expanded')).toBe('false')
    fireEvent.click(source)
    expect(source.getAttribute('aria-expanded')).toBe('true')
    expect(within(reading).getByText('00:00:01.250–00:00:03.000')).toBeTruthy()
    expect(within(reading).getByText(/确认设计方案/)).toBeTruthy()
    const transcript = screen.getByRole('region', { name: '转录稿' })
    const turn = within(transcript).getByText(segment.text).closest('article')!
    const scroll = vi.fn()
    turn.scrollIntoView = scroll
    fireEvent.click(within(reading).getByRole('button', { name: '跳到转录' }))
    expect(document.activeElement).toBe(turn)
    expect(scroll).toHaveBeenCalledWith({ block: 'center' })

    fireEvent.click(within(reading).getByRole('button', { name: /查看未核实的引用/ }))
    expect(within(reading).getByText('−00:00:00.300–00:00:03.000')).toBeTruthy()
    expect(within(reading).getByText('引用未核实')).toBeTruthy()
    expect(within(reading).queryByRole('button', { name: '跳到转录' })).toBeNull()
    fireEvent.click(within(reading).getByRole('button', { name: '查看转录来源 00:00:20.000–00:00:22.300' }))
    expect(within(reading).getByText('当前转录稿中找不到对应片段。')).toBeTruthy()
    expect(within(reading).queryByRole('button', { name: '跳到转录' })).toBeNull()
  })

  it('names an unknown turn without a roster, keeps the draft on failure and prevents duplicate names', async () => {
    view.participants = []
    view.segments = [segment]
    const fallback = vi.mocked(invoke).getMockImplementation()!
    let fail = true
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command !== 'correct_segment') return fallback(command, args)
      if (fail) {
        fail = false
        throw new Error('模拟保存失败')
      }
      view = { ...view, participants: [participant], speaker_undo: segment,
        segments: [{ ...segment, speaker: participant.id, speaker_name: participant.name, uncertain: false }] }
    })
    render(<App />)
    const transcript = within(await screen.findByRole('region', { name: '转录稿' }))
    const edit = transcript.getByRole('button', { name: /只改这一段/ })
    fireEvent.click(edit)
    const input = transcript.getByRole('textbox', { name: '这一段的新发言人' }) as HTMLInputElement
    const save = transcript.getByRole('button', { name: '保存这一段' }) as HTMLButtonElement
    expect(document.activeElement).toBe(input)
    expect(transcript.getByText(/撤销只恢复这一段/)).toBeTruthy()
    fireEvent.change(input, { target: { value: '  ' } })
    expect(save.disabled).toBe(true)
    fireEvent.change(input, { target: { value: '  小林  ' } })
    fireEvent.click(save)
    expect(await transcript.findByRole('alert')).toBeTruthy()
    expect(input.value.trim()).toBe('小林')
    expect(document.activeElement).toBe(input)
    expect(invoke).toHaveBeenCalledWith('correct_segment', {
      meeting: 17, startMs: 1250, endMs: 3000, participant: null, newName: '小林',
    })
    fireEvent.click(save)
    expect(await transcript.findByRole('article', { name: /小林/ })).toBeTruthy()
    fireEvent.click(edit)
    expect(document.activeElement).toBe(transcript.getByRole('combobox'))
    fireEvent.click(transcript.getByRole('button', { name: '添加新发言人' }))
    fireEvent.change(transcript.getByRole('textbox'), { target: { value: ' 小林 ' } })
    expect(transcript.getByText(/已有同名/)).toBeTruthy()
    expect((transcript.getByRole('button', { name: '保存这一段' }) as HTMLButtonElement).disabled).toBe(true)
    fireEvent.click(transcript.getByRole('button', { name: '从名单选择' }))
    expect(document.activeElement).toBe(transcript.getByRole('combobox'))
    expect(vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === 'correct_segment')).toHaveLength(2)
    expect(invoke).not.toHaveBeenCalledWith('add_participant', expect.anything())
    expect(invoke).not.toHaveBeenCalledWith('map_speaker', expect.anything())
  })

  it('shows both turns at an ambiguous point and keeps the old opinion separate through correction and undo', async () => {
    view.participants = [{ ...participant, name: '甲' }, { ...secondParticipant, name: '乙' }]
    view.audio = { chunks: [{}], total_duration_ms: 15000 }
    const first = { ...segment, start_ms: 4000, end_ms: 8000, speaker: 42, speaker_name: '甲', text: '周五只是候选。', uncertain: false }
    const second = { ...first, start_ms: 7000, end_ms: 10000, speaker: 43, speaker_name: '乙', text: '下周才决定。' }
    const last = { ...first, start_ms: 12000, end_ms: 15000, text: '日期未定。' }
    view.segments = [first, second, last]
    view.summary = {
      overview: [{ text: '排期尚未确定。', citations: [{ start_ms: 7500, end_ms: 7500, verified: true }] }],
      topics: [], conclusions: [],
      viewpoints: [{ text: '日期待定。', speaker: '甲', citations: [{ start_ms: 12000, end_ms: 15000, verified: true }] }],
      actions: [], open_questions: [],
    }
    const saved = view.summary
    const fallback = vi.mocked(invoke).getMockImplementation()!
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'correct_segment') {
        view = { ...view, segments: [first, second, { ...last, speaker: 43, speaker_name: '乙' }],
          speaker_undo: last, summary: { ...saved, viewpoints: [{ ...saved.viewpoints[0],
            citations: [{ ...saved.viewpoints[0].citations[0], verified: false }],
          }] } }
        return
      }
      if (command === 'undo_segment_correction') {
        view = { ...view, segments: [first, second, last], speaker_undo: null, summary: saved }
        return
      }
      return fallback(command, args)
    })
    render(<App />)
    const reading = await screen.findByRole('region', { name: '纪要正文' })
    fireEvent.click(within(reading).getByRole('button', { name: /查看转录来源 .*07\.500/ }))
    expect(within(reading).getByText(/单凭时间无法确定/)).toBeTruthy()
    expect(within(reading).getByText('当前转录 · 甲')).toBeTruthy()
    expect(within(reading).getByText('当前转录 · 乙')).toBeTruthy()
    const transcript = screen.getByRole('region', { name: '转录稿' })
    const audio = screen.getByRole('region', { name: '转录与分离' })
    const review = within(audio).getByRole('link', { name: '核对逐段发言人' })
    expect(review.getAttribute('href')).toBe('#' + within(transcript).getByRole('heading').id)
    expect(within(transcript).getByText(/重开后保留.*本次打开应用期间撤销/)).toBeTruthy()
    expect(within(transcript).getAllByText(/时间与邻段重叠/)).toHaveLength(2)
    expect(within(transcript).getAllByText(/手动笔记记录疑问/)).toHaveLength(2)
    expect(within(transcript).getAllByRole('button', { name: /只改这一段的发言人/ })).toHaveLength(1)
    const correct = within(transcript).getByRole('button', { name: '只改这一段的发言人 00:00:12' })
    fireEvent.click(correct)
    fireEvent.keyDown(within(transcript).getByLabelText('这一段的发言人'), { key: 'Escape' })
    expect(document.activeElement).toBe(correct)
    fireEvent.click(correct)
    fireEvent.change(within(transcript).getByLabelText('这一段的发言人'), { target: { value: '43' } })
    fireEvent.click(within(transcript).getByRole('button', { name: '保存这一段' }))
    expect(invoke).toHaveBeenCalledWith('correct_segment', { meeting: 17, startMs: 12000, endMs: 15000, participant: 43 })
    const undo = await within(transcript).findByRole('button', { name: '撤销最近一次逐段修正' })
    expect(undo.getAttribute('aria-describedby')).toBe(within(transcript).getByText(/本次打开应用期间撤销/).id)
    expect(within(transcript).getByRole('article', { name: /00:00:12，乙/ })).toBeTruthy()
    fireEvent.click(within(reading).getByRole('button', { name: /查看未核实的引用 .*12\.000/ }))
    expect(within(reading).getByText('纪要保存时记录的发言人：甲')).toBeTruthy()
    expect(within(reading).getByText(/仅显示同一时间的当前转录/)).toBeTruthy()
    expect(within(reading).getAllByText('当前转录 · 乙')).toHaveLength(2)
    fireEvent.click(undo)
    expect(await within(transcript).findByRole('article', { name: /00:00:12，甲/ })).toBeTruthy()
    expect(invoke).toHaveBeenCalledWith('undo_segment_correction', { meeting: 17 })
    expect(invoke).not.toHaveBeenCalledWith('generate_summary', expect.anything())
    expect(invoke).not.toHaveBeenCalledWith('map_speaker', expect.anything())
  })

  it('submits only selected passage text after consent and preserves the overview on failure', async () => {
    const proposal = { ...segment, start_ms: 4000, end_ms: 8000, speaker: 42, speaker_name: '小林', text: '周五只是候选。', uncertain: false }
    const correction = { ...segment, start_ms: 7000, end_ms: 10000, speaker: 43, speaker_name: '小赵', text: '下周才决定。', uncertain: false }
    const decision = { ...segment, start_ms: 12000, end_ms: 15000, speaker: 42, speaker_name: '小林', text: '今天没有决定日期。', uncertain: false }
    view.segments = [proposal, correction, decision, { ...segment, start_ms: 20000, end_ms: 22000, text: '未选片段' }]
    view.summary = {
      overview: [{ text: '原有纪要内容保持原样。', citations: [] }],
      topics: [], viewpoints: [], conclusions: [], actions: [], open_questions: [],
    }
    const original = view.summary
    let complete: (() => void) | undefined
    const fallback = vi.mocked(invoke).getMockImplementation()!
    let fail = false
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'ask_meeting_question') {
        if (fail) throw '回答格式或引用未通过核验，请重试'
        return new Promise<void>(resolve => {
          complete = () => {
            const request = (args as { request: QuestionRequest }).request
            view = { ...view, questions: [{
              id: 1, question: request.question, answer: { status: 'insufficient', sources: [proposal, correction, decision] },
            }] }
            resolve()
          }
        })
      }
      return fallback(command, args)
    })
    render(<App />)
    const panel = await screen.findByRole('region', { name: '问这场会议' })
    fireEvent.click(within(panel).getByText('问这场会议', { exact: true }))
    fireEvent.change(within(panel).getByRole('textbox', { name: '问题' }), { target: { value: '会上已经决定周五了吗？' } })
    fireEvent.click(within(panel).getByText('选择转录片段', { exact: true }))
    for (const text of [proposal.text, correction.text, decision.text]) {
      fireEvent.click(within(panel).getByRole('checkbox', { name: new RegExp(text) }))
    }
    const pickerTitle = within(panel).getByText(/选择转录片段 · 已选 3 段/)
    const lastPassage = within(panel).getByRole('checkbox', { name: new RegExp(decision.text) })
    lastPassage.focus()
    fireEvent.keyDown(lastPassage, { key: 'Escape' })
    expect(pickerTitle.closest('details')?.open).toBe(false)
    expect(document.activeElement).toBe(pickerTitle)
    expect((within(panel).getByRole('checkbox', { name: /同意将本次问题/ }) as HTMLInputElement).checked).toBe(false)
    const send = within(panel).getByRole('button', { name: '发送问题' }) as HTMLButtonElement
    expect(send.disabled).toBe(true)
    fireEvent.click(send)
    expect(invoke).not.toHaveBeenCalledWith('ask_meeting_question', expect.anything())
    fireEvent.click(within(panel).getByRole('checkbox', { name: /同意将本次问题/ }))
    fireEvent.click(send)
    fireEvent.click(send)
    expect(within(panel).getByRole('status').textContent).toMatch(/正在查找/)
    const [sent] = vi.mocked(invoke).mock.calls.filter(([command]) => command === 'ask_meeting_question')
    expect(vi.mocked(invoke).mock.calls.filter(([command]) => command === 'ask_meeting_question')).toHaveLength(1)
    expect(sent?.[1]).toEqual({
      meeting: 17,
      request: {
        request_id: expect.any(String), question: '会上已经决定周五了吗？', consent: true,
        passages: [proposal, correction, decision].map((turn, index) => ({
          index, start_ms: turn.start_ms, end_ms: turn.end_ms, text: turn.text,
        })),
      },
    })
    await act(async () => { complete?.() })
    expect(await within(panel).findByText('所选转录里没有足够依据回答这个问题。')).toBeTruthy()
    expect(within(panel).getAllByText('发言人归属不确定')).toHaveLength(2)
    expect(within(panel).getByText(correction.text, { selector: 'blockquote' })).toBeTruthy()
    expect(view.summary).toBe(original)
    expect(within(screen.getByRole('region', { name: '纪要正文' })).getByText('原有纪要内容保持原样。')).toBeTruthy()
    const transcript = screen.getByRole('region', { name: '转录稿' })
    const cited = within(transcript).getByText(proposal.text).closest('article')!
    cited.scrollIntoView = vi.fn()
    fireEvent.click(within(panel).getByRole('button', { name: '跳到转录 00:00:04' }))
    expect(document.activeElement).toBe(cited)

    fail = true
    fireEvent.change(within(panel).getByRole('textbox', { name: '问题' }), { target: { value: '再问一次' } })
    fireEvent.click(within(panel).getByRole('checkbox', { name: new RegExp(proposal.text) }))
    fireEvent.click(within(panel).getByRole('checkbox', { name: /同意将本次问题/ }))
    fireEvent.click(send)
    expect((await within(panel).findByRole('alert')).textContent).toContain('引用未通过核验')
    expect(within(panel).getByRole('button', { name: '重试问题' }).hasAttribute('disabled')).toBe(true)
    expect(within(panel).getByText('会上已经决定周五了吗？')).toBeTruthy()
    expect(invoke).not.toHaveBeenCalledWith('generate_summary', expect.anything())
  })

  it('shows an organized answer above the complete quotes and links each point to its source', async () => {
    const first = { ...segment, start_ms: 4000, end_ms: 8000, speaker: 42, speaker_name: '小林', text: '周五只是候选。', uncertain: false }
    const second = { ...segment, start_ms: 7000, end_ms: 10000, speaker: 43, speaker_name: '小周', text: '下周才决定。', uncertain: false }
    view.segments = [first, second]
    view.questions = [{
      id: 1, question: '会上关于周五是怎么讲的？',
      answer: { status: 'answered', sources: [first, second],
        points: [{ text: '周五是候选方案。', source_index: 0 }, { text: '要到下周才作决定。', source_index: 1 }] },
    }]
    render(<App />)
    const panel = await screen.findByRole('region', { name: '问这场会议' })
    const answer = within(panel).getByRole('list', { name: '整理结果' })
    expect(within(answer).getByText('周五是候选方案。')).toBeTruthy()
    expect(within(answer).getAllByText('发言人归属不确定')).toHaveLength(2)
    const transcript = screen.getByRole('region', { name: '转录稿' })
    const cite = within(transcript).getByText(second.text).closest('article')!
    cite.scrollIntoView = vi.fn()
    fireEvent.click(within(answer).getByRole('button', { name: '跳到转录 00:00:07' }))
    expect(document.activeElement).toBe(cite)
    const disclosure = within(panel).getByText('查看完整引用', { exact: true })
    expect(disclosure.closest('details')?.open).toBe(false)
    fireEvent.click(disclosure)
    expect(disclosure.closest('details')?.open).toBe(true)
    expect(within(panel).getByText(second.text, { selector: 'blockquote' })).toBeTruthy()
  })

  it('keeps a pending answer in its original meeting and distinguishes changed and stale sources after reopening', async () => {
    view.segments = [{ ...segment, speaker: 42, speaker_name: '小林', uncertain: false }, {
      ...segment, start_ms: 6000, end_ms: 7000, speaker: 42, speaker_name: '小林', text: '需要查阅初稿。', uncertain: false,
    }]
    const archived = view.segments.map(turn => ({ ...turn }))
    const other = { ...view, meeting: { ...meeting, id: 18, title: '另一场会议' }, segments: [] }
    initial.meetings.push(other.meeting)
    let complete: (() => void) | undefined
    const fallback = vi.mocked(invoke).getMockImplementation()!
    vi.mocked(invoke).mockImplementation(async (command, args) => {
      if (command === 'open_meeting') return (args as { meeting: number }).meeting === 18 ? other : view
      if (command === 'ask_meeting_question') {
        return new Promise<void>(resolve => {
          complete = () => {
            view = { ...view, segments: [
              { ...archived[0]!, speaker: 43, speaker_name: '小周' },
              { ...archived[1]!, text: '修订后的转录。' },
            ], questions: [{ id: 1, question: '原会议问题', answer: { status: 'answered', sources: archived } }] }
            resolve()
          }
        })
      }
      return fallback(command, args)
    })
    render(<App />)
    const panel = await screen.findByRole('region', { name: '问这场会议' })
    fireEvent.click(within(panel).getByText('问这场会议', { exact: true }))
    fireEvent.change(within(panel).getByRole('textbox', { name: '问题' }), { target: { value: '原会议问题' } })
    fireEvent.click(within(panel).getByText('选择转录片段', { exact: true }))
    for (const source of archived) fireEvent.click(within(panel).getByRole('checkbox', { name: new RegExp(source.text) }))
    fireEvent.click(within(panel).getByRole('checkbox', { name: /同意将本次问题/ }))
    fireEvent.click(within(panel).getByRole('button', { name: '发送问题' }))
    fireEvent.click(screen.getByRole('button', { name: /另一场会议/ }))
    await screen.findByRole('heading', { name: '另一场会议' })
    await act(async () => { complete?.() })
    expect(screen.queryByText('原会议问题')).toBeNull()
    const empty = await screen.findByRole('region', { name: '问这场会议' })
    fireEvent.click(within(empty).getByText('问这场会议', { exact: true }))
    expect(within(empty).getByText('有转录稿后即可提问。')).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: /设计周会/ }))
    const reopened = await screen.findByText('原会议问题')
    expect(reopened).toBeTruthy()
    expect(screen.getByText('发言人归属已更新')).toBeTruthy()
    expect(screen.getByText('转录已更新 · 历史引用')).toBeTruthy()
    expect(screen.getAllByRole('button', { name: /跳到转录/ })).toHaveLength(1)
  })

  it('leaves a saved empty summary, retry, and the error visible together', async () => {
    view.segments = [segment]
    view.summary = { overview: [], topics: [], conclusions: [], viewpoints: [], actions: [], open_questions: [] }
    view.summary_error = 'Codex 额度已用完，请稍后重试'
    render(<App />)
    expect(await screen.findByText('上次生成的纪要')).toBeTruthy()
    expect(screen.getByText('这份纪要没有正文。')).toBeTruthy()
    expect(screen.getByText(/待生成 · Codex 额度已用完/)).toBeTruthy()
    expect(screen.getByRole('button', { name: '重试纪要' })).toBeTruthy()
    expect(screen.queryByText('查看完整纪要')).toBeNull()
  })

  it('keeps active processing controls before an existing summary until processing ends', async () => {
    const processing: Progress = { meeting: meeting.id, stage: 'transcribing', percent: 60, message: null }
    initial.processing = processing
    view.audio = { chunks: [{}], total_duration_ms: 3000 }
    view.segments = [segment]
    view.summary = { overview: [{ text: '已确认设计。', citations: [verifiedSource] }],
      topics: [], conclusions: [], viewpoints: [], actions: [], open_questions: [] }
    render(<App />)
    const reading = await screen.findByRole('region', { name: '纪要正文' })
    const cancel = screen.getByRole('button', { name: '取消处理' })
    expect(cancel.compareDocumentPosition(reading) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()

    act(() => events.get('pipeline-progress')?.({ payload: { ...processing, stage: 'completed', percent: 100 } }))
    const reprocess = await screen.findByRole('button', { name: '重新处理' })
    expect(reading.compareDocumentPosition(reprocess) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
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
    act(() => report({ checking_connection: 1 }))
    expect(screen.getByText('正在用合成样本自检 Codex 连接')).toBeTruthy()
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
          ? { path: saved.codex_path, version: 'codex-cli 0.173.0', source: 'manual', error_code: null, error: null }
          : { path: null, version: null, source: null, error_code: 'CODEX_UNAVAILABLE', error: '找不到 Codex CLI，请安装后重试' }
      }
      if (command === 'set_preferences') {
        saved = (args as { preferences: Bootstrap['preferences'] }).preferences
        return saved
      }
    })
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: '设置' }))
    expect(await screen.findByText('未找到 Codex')).toBeTruthy()
    expect(screen.getByText('找不到 Codex CLI，请安装后重试').closest('details')?.open).toBe(false)
    expect((screen.getByLabelText('术语表') as HTMLTextAreaElement).value).toBe('SSQ\nROS')
    expect((screen.getByLabelText('纪要生成总时限（秒）') as HTMLInputElement).value).toBe('300')
    fireEvent.change(screen.getByLabelText('Codex CLI 路径'), { target: { value: '/opt/test/bin/codex' } })
    expect((screen.getByLabelText('Codex 模型') as HTMLSelectElement).value).toBe('auto')
    fireEvent.change(screen.getByLabelText('Codex 模型'), { target: { value: 'fixed' } })
    fireEvent.change(screen.getByLabelText('模型名称'), { target: { value: 'gpt-6.2-sol' } })
    fireEvent.change(screen.getByLabelText('纪要生成总时限（秒）'), { target: { value: '90' } })
    fireEvent.change(screen.getByLabelText('术语表'), { target: { value: ' HRV \n\nSRT' } })
    fireEvent.click(screen.getByLabelText('中文转录时提示添加标点'))
    fireEvent.click(screen.getByLabelText('转录后自动补全中文标点'))
    fireEvent.click(screen.getByRole('button', { name: '保存设置' }))
    expect(await screen.findByText('codex-cli 0.173.0')).toBeTruthy()
    expect(screen.getByText('/opt/test/bin/codex')).toBeTruthy()
    expect(screen.getByText('已连接')).toBeTruthy()
    expect(screen.getByText('来源 手动指定')).toBeTruthy()
    fireEvent.click(screen.getByText('连接详情'))
    expect(screen.getByText('codex-cli 0.173.0').closest('details')?.open).toBe(true)
    expect(saved).toEqual({
      codex_path: '/opt/test/bin/codex', codex_model: 'gpt-6.2-sol', summary_timeout_secs: 90,
      chinese_prompt: false, restore_punctuation: false, glossary: ['HRV', 'SRT'],
    })
  })

  it('reprobes the Codex connection and shows its progress and copies the report', async () => {
    const status = { path: '/opt/test/bin/codex', version: 'codex-cli 0.173.0', source: 'auto',
      error_code: null, error: null }
    const text = 'Codex 连接自检\n完整纪要及引用检查通过\nargv：exec --json -'
    const clipboard = vi.fn().mockResolvedValue(undefined)
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: clipboard } })
    let report: (stage: SummaryStage) => void
    let finish: () => void
    const fallback = vi.mocked(invoke).getMockImplementation()!
    vi.mocked(invoke).mockImplementation((command, args) => {
      if (command === 'codex_status') return Promise.resolve(status)
      if (command === 'reprobe_codex') {
        report = (args as { progress: { onmessage: (stage: SummaryStage) => void } }).progress.onmessage
        return new Promise(resolve => {
          finish = () => resolve({ ...status, connection_report: text })
        })
      }
      return fallback(command, args)
    })
    render(<App />)
    fireEvent.click(await screen.findByRole('button', { name: '设置' }))
    await screen.findByText('已连接')
    const button = screen.getByRole('button', { name: '运行连接自检' }) as HTMLButtonElement
    fireEvent.click(button)
    expect(button.disabled).toBe(true)
    act(() => report({ checking_connection: 1 }))
    expect(screen.getByText('正在用合成样本自检 Codex 连接')).toBeTruthy()
    act(() => finish())
    expect(await screen.findByText('已连接')).toBeTruthy()
    expect(button.disabled).toBe(false)
    fireEvent.click(screen.getByText('查看连接自检报告'))
    fireEvent.click(screen.getByRole('button', { name: '复制诊断文本' }))
    expect(await screen.findByText('已复制')).toBeTruthy()
    expect(clipboard).toHaveBeenCalledWith(text)
    Reflect.deleteProperty(navigator, 'clipboard')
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
    fireEvent.click(within(chips).getByRole('button', { name: /按 2 添加/ }))
    expect(within(indicator).getByText('发言人 2')).toBeTruthy()
    expect(within(chips).getByRole('button', { name: /按 2 添加/, pressed: true })).toBeTruthy()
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
    fireEvent.keyDown(window, { key: ' ' })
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
    const setting = screen.getByLabelText('本地转录模型') as HTMLSelectElement
    expect(setting.value).toBe('large_v3_turbo')
    fireEvent.change(setting, { target: { value: 'base' } })
    await waitFor(() => expect(setting.value).toBe('base'))
    expect(invoke).toHaveBeenCalledWith('set_asr_model', { model: 'base' })
    fireEvent.click(screen.getByRole('button', { name: '返回会议' }))
    const model = screen.getByText('ASR 模型 · Whisper base')
    expect(model.closest('details')?.open).toBe(false)
    fireEvent.click(screen.getByText('处理详情'))
    expect(model.closest('details')?.open).toBe(true)
    fireEvent.click(screen.getByRole('button', { name: '重新处理' }))
    const progress: Progress = { meeting: 17, stage: 'models', percent: 9, message: '下载 ggml-base.bin · 52% · 第 2/3 次' }
    act(() => events.get('pipeline-progress')?.({ payload: progress }))
    expect(within(screen.getByRole('region', { name: '转录与分离' })).getByRole('status').textContent).toContain('准备本地模型')
    expect(screen.getByText(/52% · 第 2\/3 次/).closest('details')?.open).toBe(false)
    act(() => events.get('pipeline-progress')?.({ payload: { ...progress, stage: 'failed', message: '下载或校验模型 ggml-base.bin 失败' } }))
    expect(screen.getByRole('alert').textContent).toContain('音频仍可重新处理')
    fireEvent.click(screen.getByText('进度详情'))
    expect(screen.getByText('下载或校验模型 ggml-base.bin 失败').closest('details')?.open).toBe(true)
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
    fireEvent.click(within(transcript).getByRole('button', { name: '只改这一段的发言人 00:00:01' }))
    fireEvent.change(within(transcript).getByLabelText('这一段的发言人'), { target: { value: '42' } })
    fireEvent.click(within(transcript).getByRole('button', { name: '保存这一段' }))
    expect(invoke).toHaveBeenCalledWith('correct_segment', { meeting: 17, startMs: 1250, endMs: 3000, participant: 42 })
    const exportMenu = screen.getByLabelText('导出会议') as HTMLSelectElement
    await waitFor(() => expect(exportMenu.disabled).toBe(false))
    fireEvent.change(exportMenu, { target: { value: 'markdown' } })
    expect(invoke).toHaveBeenCalledWith('export_meeting', { meeting: 17, format: 'markdown' })
  })

  it('opens saved transcript after separation fails, keeps editing available, and retries only separation', async () => {
    view.audio = { chunks: [{}], total_duration_ms: 9000 }
    view.segments = [segment]
    view.speech_status = { asr: 'completed', diarization: 'failed', has_saved_transcript: true, has_cluster_choices: false }
    view.notes = [{ at_ms: null, text: '保留旧笔记' }]
    render(<App />)

    const processing = await screen.findByRole('region', { name: '转录与分离' })
    expect(within(processing).getByText('转录已保存。')).toBeTruthy()
    expect(within(processing).getByText('发言人分离失败。')).toBeTruthy()
    expect(within(processing).getByText(/保留人工修正、笔记和已保存的纪要/)).toBeTruthy()
    const transcript = screen.getByRole('region', { name: '转录稿' })
    expect(within(transcript).getByText(segment.text)).toBeTruthy()
    expect((within(transcript).getByRole('button', { name: /只改这一段/ }) as HTMLButtonElement).disabled).toBe(false)
    const note = screen.getByRole('textbox', { name: '手动笔记' })
    expect((note as HTMLTextAreaElement).value).toBe('保留旧笔记')
    fireEvent.change(note, { target: { value: '保留后更新笔记' } })
    fireEvent.click(screen.getByRole('button', { name: '保存笔记' }))
    expect(invoke).toHaveBeenCalledWith('save_notes', { meeting: 17, text: '保留后更新笔记' })

    const retry = within(processing).getByRole('button', { name: '只重试分离' }) as HTMLButtonElement
    await waitFor(() => expect(retry.disabled).toBe(false))
    fireEvent.change(within(processing).getByLabelText('预计人数'), { target: { value: '2' } })
    fireEvent.click(retry)
    expect(invoke).toHaveBeenCalledWith('retry_diarization', { meeting: 17, expectedSpeakers: 2 })
    expect(invoke).not.toHaveBeenCalledWith('start_pipeline', expect.anything())

    view = { ...view, speech_status: { ...view.speech_status, diarization: 'completed' } }
    act(() => events.get('pipeline-progress')?.({ payload: { meeting: 17, stage: 'completed', percent: 100, message: null } }))
    expect(await within(processing).findByText('发言人分离已完成。')).toBeTruthy()
    expect(within(processing).queryByRole('button', { name: '只重试分离' })).toBeNull()
  })

  it('refreshes the saved transcript while the first separation job is still running', async () => {
    view.audio = { chunks: [{}], total_duration_ms: 9000 }
    render(<App />)
    const transcript = await screen.findByRole('region', { name: '转录稿' })
    expect(within(transcript).queryByText(segment.text)).toBeNull()
    view = {
      ...view, segments: [segment],
      speech_status: { asr: 'completed', diarization: 'pending', has_saved_transcript: true, has_cluster_choices: false },
    }
    act(() => {
      events.get('pipeline-progress')?.({ payload: { meeting: 17, stage: 'transcript_saved', percent: 72, message: null } })
      events.get('pipeline-progress')?.({ payload: { meeting: 17, stage: 'diarizing', percent: 72, message: null } })
    })
    expect(await within(transcript).findByText(segment.text)).toBeTruthy()
    expect(screen.getByRole('button', { name: '取消处理' })).toBeTruthy()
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
    expect(within(alert).getByText(/CoreAudio OSStatus -50/).closest('details')?.open).toBe(false)
    fireEvent.click(within(alert).getByText('麦克风详情'))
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
    fireEvent.click(await screen.findByText('麦克风设置与测试'))
    const select = await screen.findByLabelText('输入设备')
    await screen.findByRole('option', { name: '测试麦克风 · 默认' })
    fireEvent.change(select, { target: { value: 'input' } })
    fireEvent.click(screen.getByRole('button', { name: '麦克风测试' }))
    expect(invoke).toHaveBeenCalledWith('test_microphone', { device: 'input', levels: expect.anything() })
    expect(within(screen.getByRole('region', { name: '录制会议' })).getByRole('status').textContent).toContain('3 秒')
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
