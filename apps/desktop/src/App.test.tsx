import { cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { invoke } from '@tauri-apps/api/core'
import { App } from './App'
import type { Bootstrap, MeetingView, Progress, Recording } from './api'

const events = vi.hoisted(() => new Map<string, (event: { payload: unknown }) => void>())
vi.mock('@tauri-apps/api/core', () => ({ invoke: vi.fn() }))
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
    notes: [], diarization_intervals: [], speaker_mappings: {},
  }
  initial = { acknowledged: true, meetings: [meeting], recording: null, processing: null, importing: null }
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
  it('asks for privacy acknowledgment and leaves P3 minutes disabled', async () => {
    initial.acknowledged = false
    render(<App />)
    expect(await screen.findByText(/Codex 将转录文本发送/)).toBeTruthy()
    fireEvent.click(screen.getByRole('button', { name: '了解并继续' }))
    expect(await screen.findByRole('heading', { name: '设计周会' })).toBeTruthy()
    expect(invoke).toHaveBeenCalledWith('accept_privacy')
    expect((screen.getByRole('button', { name: '生成纪要' }) as HTMLButtonElement).disabled).toBe(true)
  })

  it('starts recording and maps digits to the participant and unassigned while leaving text input editable', async () => {
    render(<App />)
    const start = await screen.findByRole('button', { name: '开始录音' })
    await waitFor(() => expect((start as HTMLButtonElement).disabled).toBe(false))
    fireEvent.click(start)
    expect(invoke).toHaveBeenCalledWith('start_recording', { meeting: 17, device: null })
    const recording: Recording = { meeting: 17, state: 'recording', elapsed_ms: 2500 }
    events.get('recording-state')?.({ payload: recording })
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
})
