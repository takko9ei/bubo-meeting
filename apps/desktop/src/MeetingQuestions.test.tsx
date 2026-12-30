import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, expect, it, vi } from 'vitest'
import { MeetingQuestions } from './MeetingQuestions'
import type { MeetingView, QuestionRequest, Segment } from './api'

afterEach(cleanup)

const first: Segment = {
  start_ms: 4000, end_ms: 8000, text: '周五只是候选。', speaker: null, speaker_name: '未知', uncertain: true,
}
const second = { ...first, start_ms: 9000, end_ms: 10000, text: '下周才决定。' }
const last = { ...first, start_ms: 12000, end_ms: 15000, text: '日期未定。' }

function draft() {
  const ask = vi.fn<(request: QuestionRequest) => Promise<void>>().mockResolvedValue(undefined)
  const view: MeetingView = {
    meeting: { id: 17, title: '设计周会', created_at_ms: 0, title_source: 'manual' },
    participants: [], automatic_speakers: [], speaker_mappings: {}, segments: [first, second, last],
    notes: [], summary: null, glossary: [], audio: { chunks: [{}], total_duration_ms: 15000 },
  }
  const panel = (segments: Segment[]) =>
    <MeetingQuestions view={{ ...view, segments }} asking={false} blocked={false} onAsk={ask} />
  const app = render(panel(view.segments))
  fireEvent.click(screen.getByText('问这场会议'))
  const question = screen.getByLabelText('问题') as HTMLTextAreaElement
  fireEvent.change(question, { target: { value: '有哪些候选日期？' } })
  fireEvent.click(screen.getByText('选择转录片段'))
  const box = (turn: Segment) => screen.getByRole('checkbox', { name: new RegExp(turn.text) }) as HTMLInputElement
  for (const turn of view.segments) fireEvent.click(box(turn))
  const consent = screen.getByLabelText(/同意将本次问题/) as HTMLInputElement
  fireEvent.click(consent)
  const send = screen.getByRole('button', { name: '发送问题' }) as HTMLButtonElement
  expect(send.disabled).toBe(false)
  return { ask, question, box, consent, send, update: (turns: Segment[]) => app.rerender(panel(turns)) }
}

it('drops removed or replaced selections, keeps the draft, and sends only reviewed text after fresh consent', async () => {
  const { ask, question, box, consent, send, update } = draft()
  const revised = { ...second, text: '周六刚刚改为备选。' }
  fireEvent.change(screen.getByRole('searchbox'), { target: { value: '旧搜索' } })
  update([first, revised])
  expect(question.value).toBe('有哪些候选日期？')
  expect(screen.getByText('核对转录片段 · 已选 1 段').getAttribute('aria-describedby')).toBe(screen.getByRole('status').id)
  expect(box(first).checked).toBe(true)
  expect(box(revised).checked).toBe(false)
  expect(consent.checked).toBe(false)
  expect(send.disabled).toBe(true)
  fireEvent.submit(question.form!)
  expect(ask).not.toHaveBeenCalled()
  fireEvent.click(box(revised))
  fireEvent.click(consent)
  fireEvent.click(send)
  await waitFor(() => expect(screen.getByText('回答已保存。')).toBeTruthy())
  expect(ask).toHaveBeenCalledTimes(1)
  expect(ask.mock.calls[0]![0].passages).toEqual([first, revised].map(({ start_ms, end_ms, text }, index) =>
    ({ index, start_ms, end_ms, text })))
})

it('never revives old consent or selections after retiming, removal and restoration', () => {
  const { ask, box, consent, update } = draft()
  update([{ ...first, start_ms: 4100 }, second, last])
  expect(box(first).checked).toBe(false)
  expect(consent.checked).toBe(false)
  update([])
  update([first, second, last])
  for (const turn of [first, second, last]) expect(box(turn).checked).toBe(false)
  expect(screen.getByLabelText(/同意将本次问题/).hasAttribute('disabled')).toBe(true)
  expect(screen.getByRole('button', { name: '发送问题' }).hasAttribute('disabled')).toBe(true)
  expect(ask).not.toHaveBeenCalled()
})
