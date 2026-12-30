// Render the real desktop App in Chromium with a deterministic, local IPC fixture.
import assert from 'node:assert/strict'
import { mkdir } from 'node:fs/promises'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'

const { chromium } = await import(
  process.env.BUBO_PLAYWRIGHT_MODULE ? pathToFileURL(process.env.BUBO_PLAYWRIGHT_MODULE).href : 'playwright-core'
)
const destination = resolve(process.argv[2] ?? '/tmp/bubo-notes-preview')
const speakers = process.argv.includes('--speakers')
const speechStages = process.argv.includes('--speech-stages')
const questions = process.argv.includes('--questions')
await mkdir(destination, { recursive: true })

const meeting = { id: 1, title: '社区展览设计会', created_at_ms: Date.UTC(2026, 11, 10, 2), title_source: 'manual' }
const source = (start_ms, end_ms, verified = true) => ({ start_ms, end_ms, verified })
const item = (text, ...citations) => ({ text, citations })
const overview = item('展览先在社区图书馆试办。入口信息以让第一次到访的人看得懂为准，周五先在现场走一遍，再根据实际人流确认动线。', source(8250, 12300))
const fixture = {
  meeting,
  participants: [{ id: 1, name: '小林', color: '#536a48', shortcut: 1, source: 'manual' }],
  segments: [
    { start_ms: 8250, end_ms: 12300, speaker: 1, speaker_name: '小林', uncertain: false,
      text: '我们先在社区图书馆试办。入口标牌要让没来过的人一眼看懂，周五去现场走一遍，再看排队是否会挡住借阅通道。' },
    { start_ms: 28010, end_ms: 34750, speaker: 1, speaker_name: '小林', uncertain: false,
      text: '这次用蓝纸做导览卡。我会在周五前把入口和阅览室两处的标牌更新好。' },
    { start_ms: 49100, end_ms: 53800, speaker: null, speaker_name: '未标记', uncertain: true,
      text: '尺寸还要问图书馆，导览卡放桌上还是挂墙上也还没有定。' },
  ],
  audio: { total_duration_ms: 58000, chunks: [{}] },
  automatic_speakers: [], speaker_mappings: {}, glossary: [],
  notes: [{ at_ms: null, text: '周五走一遍入口到阅览室的路线，记下排队和标牌需要调整的位置。' }],
  summary: {
    overview: [overview],
    topics: [overview, item('现场复查时，留意入口排队是否会挡住借阅通道。', source(8250, 12300))],
    viewpoints: [],
    conclusions: [overview, item('用蓝纸制作第一批导览卡。', source(28010, 34750))],
    actions: [{ item: item('更新入口和阅览室两处的指示牌。', source(28010, 34750)), owner: '小林', due: '周五' }],
    open_questions: [item('标牌尺寸和摆放位置待图书馆确认。', source(49100, 53800, false))],
  },
}
if (speakers) {
  fixture.participants.push({ id: 2, name: '小周', color: '#997246', shortcut: 2, source: 'manual' })
  fixture.automatic_speakers = [
    { label: 'speaker_00', name: '说话人 A' }, { label: 'speaker_01', name: '说话人 B' },
  ]
  fixture.segments[0] = { ...fixture.segments[0], speaker: 'speaker_00', speaker_name: '说话人 A' }
  fixture.segments[1] = { ...fixture.segments[1], speaker: 'speaker_01', speaker_name: '说话人 B', uncertain: true }
  fixture.summary = null
}
if (speechStages) {
  fixture.speech_status = { asr: 'completed', diarization: 'failed', has_saved_transcript: true, has_cluster_choices: false }
  fixture.summary = null
}
if (questions) {
  fixture.segments = [
    { start_ms: 4000, end_ms: 8000, speaker: 1, speaker_name: '小林', uncertain: false, text: '周五只是候选。' },
    { start_ms: 7000, end_ms: 10000, speaker: 2, speaker_name: '小周', uncertain: false, text: '下周才决定。' },
    { start_ms: 12000, end_ms: 15000, speaker: 1, speaker_name: '小林', uncertain: false, text: '今天没有决定日期。' },
  ]
  fixture.questions = [{
    id: 1, question: '会上关于周五是怎么讲的？',
    answer: {
      status: 'answered', sources: fixture.segments,
      points: [
        { text: '周五是候选方案。', source_index: 0 },
        { text: '今天尚未敲定日期。', source_index: 2 },
        { text: '要到下周才作决定。', source_index: 1 },
      ],
    },
  }]
}
const initial = {
  acknowledged: true, meetings: [meeting], recording: null, recording_switches: [],
  processing: null, importing: null, summary_enabled: true, asr_model: 'large_v3_turbo',
  preferences: { codex_path: '', codex_model: '', summary_timeout_secs: 300, chinese_prompt: true, restore_punctuation: true, glossary: [] },
}
const url = new URL(process.env.BUBO_PREVIEW_URL ?? 'http://127.0.0.1:1420/')
assert.ok(['127.0.0.1', 'localhost'].includes(url.hostname), 'Use a local Vite server')

const browser = await chromium.launch({
  executablePath: process.env.BUBO_CHROMIUM ?? '/usr/bin/chromium',
  args: ['--no-sandbox', '--disable-dev-shm-usage'],
})
try {
  for (const width of [1280, 608]) {
    const page = await browser.newPage({ viewport: { width, height: 950 }, locale: 'zh-CN', reducedMotion: 'reduce' })
    await page.route('**/*', route => {
      const target = new URL(route.request().url())
      return target.origin === url.origin ? route.continue() : route.abort()
    })
    await page.addInitScript(({ fixture, initial }) => {
      let callback = 0
      window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} }
      window.__TAURI_INTERNALS__ = {
        metadata: { currentWindow: { label: 'main' } },
        transformCallback: () => callback++,
        invoke: async command => {
          switch (command) {
            case 'bootstrap': return initial
            case 'open_meeting': return fixture
            case 'list_inputs': return []
            case 'plugin:event|listen': return callback++
            case 'plugin:event|unlisten': return undefined
            default: throw new Error(`Unexpected preview IPC: ${command}`)
          }
        },
      }
    }, { fixture, initial })
    await page.goto(url.href)
    if (questions) {
      const panel = page.getByRole('region', { name: '问这场会议' })
      const answer = panel.getByRole('list', { name: '整理结果' })
      await answer.getByText('周五是候选方案。').waitFor()
      await page.evaluate(() => document.fonts.ready)
      assert.equal(await answer.getByText('发言人归属不确定').count(), 2)
      const input = panel.getByRole('textbox', { name: '问题' })
      const send = panel.getByRole('button', { name: '发送问题' })
      await input.fill('下次什么时候决定？')
      assert.ok(await send.isDisabled())
      const select = panel.getByText('选择转录片段', { exact: true })
      await select.press('Enter')
      const choice = panel.getByRole('checkbox', { name: /下周才决定/ })
      await choice.press('Space')
      assert.ok(await choice.isChecked())
      assert.ok(await send.isDisabled())
      const consent = panel.getByRole('checkbox', { name: /同意将本次问题/ })
      await consent.press('Space')
      assert.ok(await send.isEnabled())
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth &&
        [...document.querySelectorAll('.workspace, .meeting-content, .meeting-questions')]
          .every(element => element.scrollWidth <= element.clientWidth)))
      const jump = answer.getByRole('button', { name: '跳到转录 00:00:07' })
      await panel.getByText('问这场会议', { exact: true }).evaluate(element => element.scrollIntoView({ block: 'start' }))
      await page.screenshot({ path: join(destination, `Bubo-questions-${width}.png`) })
      await jump.press('Enter')
      assert.equal(await page.evaluate(() => document.activeElement.id), 'transcript-1-turn-1')
      await page.close()
      continue
    }
    if (speechStages) {
      const processing = page.getByRole('region', { name: '转录与分离' })
      await processing.getByText('发言人分离失败。').waitFor()
      await page.evaluate(() => document.fonts.ready)
      const retry = processing.getByRole('button', { name: '只重试分离' })
      await retry.focus()
      assert.ok(await retry.evaluate(element => document.activeElement === element))
      assert.ok(await processing.getByRole('button', { name: '重新转录' }).isVisible())
      assert.ok(await page.getByRole('region', { name: '转录稿' }).getByText(fixture.segments[0].text).isVisible())
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth &&
        [...document.querySelectorAll('.workspace, .meeting-content, .audio-actions')]
          .every(element => element.scrollWidth <= element.clientWidth)))
      await page.screenshot({ path: join(destination, `Bubo-speech-stages-${width}.png`) })
      await page.close()
      continue
    }
    if (speakers) {
      const transcript = page.getByRole('region', { name: '转录稿' })
      const manage = transcript.getByRole('link', { name: '管理整场发言人' })
      const correct = transcript.getByRole('button', { name: '只改这一段的发言人 00:00:28' })
      await correct.waitFor()
      await page.evaluate(() => document.fonts.ready)
      assert.ok(await transcript.getByText('未知发言人').isVisible())
      assert.equal(await transcript.getByText('不确定', { exact: true }).count(), 2)
      assert.equal(await page.getByText(/^ASR 模型 ·/).isVisible(), false)

      await manage.focus()
      await manage.press('Enter')
      assert.equal(await page.evaluate(() => document.activeElement.id), 'people-title')
      const groups = page.getByText('自动分组', { exact: true })
      await groups.focus()
      await groups.press('Enter')
      const group = page.getByRole('button', { name: '说话人 B', exact: true })
      await group.focus()
      await group.press('Enter')
      await page.getByText('本次会议 · 此分组的所有段').waitFor()
      await group.press('Escape')
      assert.ok(await group.evaluate(element => document.activeElement === element))

      await correct.focus()
      await correct.press('Enter')
      const selector = transcript.getByRole('combobox', { name: '这一段的发言人' })
      await selector.waitFor()
      assert.ok(await selector.evaluate(element => document.activeElement === element))
      await selector.press('Escape')
      assert.ok(await correct.evaluate(element => document.activeElement === element))
      await correct.press('Enter')
      await selector.waitFor()
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth &&
        [...document.querySelectorAll('.workspace, .meeting-content, .transcript')]
          .every(element => element.scrollWidth <= element.clientWidth)))
      await transcript.scrollIntoViewIfNeeded()
      await page.screenshot({ path: join(destination, `Bubo-speakers-${width}.png`) })
      await page.close()
      continue
    }
    const reading = page.getByRole('region', { name: '纪要正文' })
    await reading.waitFor()
    await page.evaluate(() => document.fonts.ready)
    assert.equal(await reading.locator('.summary-line').filter({ hasText: overview.text }).count(), 1)
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth &&
      [...document.querySelectorAll('.workspace, .meeting-content, .summary-reading')]
        .every(element => element.scrollWidth <= element.clientWidth)))
    assert.ok(await page.getByRole('button', { name: '重新生成纪要' }).isVisible())
    assert.ok(await reading.evaluate(element => element.getBoundingClientRect().top < 390))

    const evidence = reading.getByRole('button', { name: /查看转录来源 00:00:08/ }).first()
    const bounds = await evidence.boundingBox()
    assert.ok(bounds.width >= 24 && bounds.height >= 24)
    if (width === 608) {
      await evidence.focus()
      await evidence.press('Enter')
      assert.equal(await evidence.getAttribute('aria-expanded'), 'true')
      await reading.getByText('00:00:08.250–00:00:12.300').waitFor()
      await reading.getByRole('button', { name: '跳到转录' }).waitFor()
    }
    await page.screenshot({ path: join(destination, width === 608 ? 'Bubo-notes-608-source.png' : 'Bubo-notes-1280.png') })

    if (width === 608) {
      const jump = reading.getByRole('button', { name: '跳到转录' })
      await jump.focus()
      await jump.press('Enter')
      assert.equal(await page.evaluate(() => document.activeElement.id), 'transcript-1-turn-0')
      const unverified = reading.getByRole('button', { name: /查看未核实的引用/ })
      await unverified.click()
      await reading.getByText('引用未核实', { exact: true }).waitFor()
      assert.equal(await unverified.getAttribute('aria-expanded'), 'true')
      assert.equal(await page.locator(`[id="${await unverified.getAttribute('aria-controls')}"]`)
        .getByRole('button', { name: '跳到转录' }).count(), 0)
      await page.getByRole('link', { name: '笔记与发言人' }).press('Enter')
      assert.equal(await page.evaluate(() => document.activeElement.id), 'meeting-side-notes')
    }
    await page.close()
  }
} finally {
  await browser.close()
}
