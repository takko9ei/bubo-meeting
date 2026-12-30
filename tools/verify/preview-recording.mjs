// Actual React UI in Chromium using a local synthetic Tauri IPC fixture.
import assert from 'node:assert/strict'
import { mkdir } from 'node:fs/promises'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'

const { chromium } = await import(process.env.BUBO_PLAYWRIGHT_MODULE
  ? pathToFileURL(process.env.BUBO_PLAYWRIGHT_MODULE).href : 'playwright-core')
const output = process.argv[2] ?? '/tmp/bubo-recording-preview'
await mkdir(output, { recursive: true })
const url = new URL(process.env.BUBO_PREVIEW_URL ?? 'http://127.0.0.1:1420/')
assert.ok(['127.0.0.1', 'localhost'].includes(url.hostname))

const meeting = { id: 1, title: '社区图书馆筹备会', title_source: 'auto', created_at_ms: Date.UTC(2026, 11, 10, 2) }
const preferences = { codex_path: '', codex_model: '', summary_timeout_secs: 300, chinese_prompt: true, restore_punctuation: true, glossary: [] }
const initial = {
  acknowledged: true, meetings: [], recording: null, recording_switches: [], processing: null, importing: null,
  summary_enabled: true, asr_model: 'large_v3_turbo', preferences,
}
const fixture = {
  meeting, participants: [], segments: [], audio: { total_duration_ms: 0, chunks: [] },
  audio_health: 'empty', notes: [], automatic_speakers: [], speaker_mappings: {}, glossary: [], summary: null,
}

const browser = await chromium.launch({
  executablePath: process.env.BUBO_CHROMIUM ?? '/usr/bin/chromium',
  args: ['--no-sandbox', '--disable-dev-shm-usage'],
})

async function tabTo(page, target) {
  for (let i = 0; i < 32; i++) {
    if (await target.evaluate(element => document.activeElement === element)) return
    await page.keyboard.press('Tab')
  }
  throw new Error('Control was not reachable by Tab')
}

try {
  for (const width of [608, 1280]) {
    const page = await browser.newPage({ viewport: { width, height: 940 }, locale: 'zh-CN', reducedMotion: 'reduce' })
    await page.route('**/*', route => new URL(route.request().url()).origin === url.origin ? route.continue() : route.abort())
    await page.addInitScript(({ initial, fixture, meeting }) => {
      let nextId = 0
      const callbacks = new Map()
      const subscriptions = new Map()
      window.buboCalls = []
      window.buboEvent = (event, payload) => callbacks.get(subscriptions.get(event))?.({ event, payload })
      window.buboRecover = () => {
        fixture.audio = { total_duration_ms: 5000, chunks: [{}] }
        fixture.audio_health = 'recovered'
        window.buboEvent('recording-state', { meeting: 1, state: 'idle', elapsed_ms: 5800 })
      }
      window.buboMissingTail = () => {
        fixture.audio_health = 'transcript_mismatch'
        fixture.segments = [{ start_ms: 7500, end_ms: 8500, speaker: null, speaker_name: '未知', uncertain: true, text: '保留末段决定。' }]
        fixture.speech_status = { asr: 'completed', diarization: 'completed', has_saved_transcript: true, has_cluster_choices: false }
        window.buboEvent('recording-state', { meeting: 1, state: 'idle', elapsed_ms: 9000 })
      }
      window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} }
      window.__TAURI_INTERNALS__ = {
        metadata: { currentWindow: { label: 'main' } },
        transformCallback: callback => { callbacks.set(++nextId, callback); return nextId },
        invoke: async (command, args) => {
          window.buboCalls.push(command)
          switch (command) {
            case 'bootstrap': return initial
            case 'create_meeting': return meeting
            case 'open_meeting': return fixture
            case 'list_inputs': return [{ id: 'default', name: '内置麦克风', is_default: true }]
            case 'import_audio': return false
            case 'export_meeting': return false
            case 'start_recording':
              window.buboEvent('recording-state', { meeting: 1, state: 'recording', elapsed_ms: 5800 })
              return
            case 'control_recording':
              if (args.control === 'stop') window.buboEvent('recording-state', { meeting: 1, state: 'finalizing', elapsed_ms: 5800 })
              return
            case 'codex_status': return { path: null, version: null, error: '找不到 Codex CLI', error_code: 'CODEX_UNAVAILABLE' }
            case 'plugin:event|listen': subscriptions.set(args.event, args.handler); return ++nextId
            case 'plugin:event|unlisten': return
            default: throw new Error('Unexpected preview IPC: ' + command)
          }
        },
      }
    }, { initial, fixture, meeting })
    await page.goto(url.href)
    await page.evaluate(() => document.fonts.ready)

    async function capture(name, target) {
      await target.waitFor()
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth), name)
      await page.screenshot({ path: join(output, 'Bubo-' + name + '-' + width + '.png') })
    }

    const create = page.getByRole('button', { name: '新建会议' })
    await capture('library', create)
    await tabTo(page, create)
    await page.keyboard.press('Enter')
    const start = page.getByRole('button', { name: '开始录音' })
    const importAudio = page.getByRole('button', { name: '选择 WAV 文件' })
    await capture('audio-entry', start)

    await tabTo(page, importAudio)
    await page.keyboard.press('Enter')
    assert.ok(await page.evaluate(() => window.buboCalls.includes('import_audio') && !window.buboCalls.includes('start_recording')))
    const deviceDetails = page.getByText('麦克风设置与测试', { exact: true })
    await tabTo(page, deviceDetails)
    await page.keyboard.press('Enter')
    await page.getByRole('button', { name: '麦克风测试' }).waitFor()
    await page.keyboard.press('Enter')
    assert.ok(!await page.getByRole('button', { name: '麦克风测试' }).isVisible())

    await page.evaluate(() => window.buboEvent('recording-error', {
      meeting: 1, microphone: true, message: '合成测试：系统未授权使用麦克风',
    }))
    const permission = page.getByRole('alert').filter({ hasText: '麦克风未授权或不可用' })
    await capture('permission', permission)
    await tabTo(page, permission.getByRole('button', { name: '关闭' }))
    await page.keyboard.press('Enter')
    await tabTo(page, start)
    await page.keyboard.press('Enter')
    await capture('live-recording', page.getByText('正在录音', { exact: true }))

    const stop = page.getByRole('button', { name: '结束并保存' })
    await tabTo(page, stop)
    await page.keyboard.press('Enter')
    await capture('saving', page.getByText('正在保存录音', { exact: true }))
    await page.evaluate(() => window.buboRecover())
    await capture('recovered', page.getByText(/已恢复录音/))
    await tabTo(page, page.getByRole('button', { name: '开始转录' }))

    await page.evaluate(() => window.buboMissingTail())
    const recovery = page.getByRole('region', { name: '录音恢复' })
    await capture('protected-transcript', recovery)
    assert.equal(await page.getByRole('button', { name: /重新处理|重新转录|只重试分离|开始录音|选择 WAV 文件/ }).count(), 0)
    await tabTo(page, recovery.getByRole('link', { name: '查看已保存的转录稿' }))
    await page.keyboard.press('Enter')
    assert.equal(await page.evaluate(() => document.activeElement.id), 'transcript-title')
    assert.ok(await page.getByRole('region', { name: '转录稿' }).getByText('保留末段决定。').isVisible())
    await tabTo(page, page.getByRole('combobox', { name: '导出会议' }))
    await page.keyboard.press('End')
    await page.waitForFunction(() => window.buboCalls.includes('export_meeting'))
    assert.ok(await page.evaluate(() => !window.buboCalls.includes('start_pipeline')))

    const settings = page.getByRole('button', { name: '设置', exact: true })
    await tabTo(page, settings)
    await page.keyboard.press('Enter')
    await capture('model-setup', page.getByLabel('本地转录模型'))
    const detail = page.getByText('模型详情', { exact: true })
    await tabTo(page, detail)
    await page.keyboard.press('Enter')
    await page.getByText('Whisper large-v3-turbo · q5_0', { exact: true }).waitFor()
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth))
    await page.close()
    console.log(width + ' px: keyboard library, import, recording, saving, recovery, protected transcript, export and setup')
  }
} finally {
  await browser.close()
}
