import { useEffect, useState } from 'react'
import { api, ASR_MODELS, type AsrModel, type CodexStatus, type Preferences } from './api'

const codexSources = { auto: '自动探测', bridge: '桥接脚本', manual: '手动指定' }
const summaryProfiles = {
  default: '默认参数',
  user_config: '允许用户配置',
  default_sandbox: '允许用户配置，使用默认沙箱',
  default_provider: '允许用户配置，使用默认沙箱和提供方',
}
const codexStates: Record<string, string> = {
  CODEX_UNAVAILABLE: '未找到 Codex', NOT_LOGGED_IN: '未登录', TIMEOUT: '检查超时',
}

export function Settings({ preferences, model, pending, onClose, onSave, onSetModel }: {
  preferences: Preferences
  model: AsrModel
  pending: boolean
  onClose: () => void
  onSave: (preferences: Preferences) => Promise<boolean>
  onSetModel: (model: AsrModel) => Promise<boolean>
}) {
  const [path, setPath] = useState(preferences.codex_path)
  const [timeout, setTimeoutSeconds] = useState(String(preferences.summary_timeout_secs))
  const [chinesePrompt, setChinesePrompt] = useState(preferences.chinese_prompt)
  const [restorePunctuation, setRestorePunctuation] = useState(preferences.restore_punctuation)
  const [glossary, setGlossary] = useState(preferences.glossary.join('\n'))
  const [check, setCheck] = useState(0)
  const [status, setStatus] = useState<CodexStatus | null>(null)
  const [saved, setSaved] = useState(false)

  useEffect(() => {
    let current = true
    setStatus(null)
    void api.codexStatus().then(result => {
      if (current) setStatus(result)
    }).catch(reason => {
      if (current) setStatus({ error: String(reason), path: null, version: null, source: null, summary_profile: null, error_code: null })
    })
    return () => { current = false }
  }, [check])

  const terms = glossary.split('\n').map(term => term.trim()).filter(Boolean)
  const changed = path.trim() !== preferences.codex_path || Number(timeout) !== preferences.summary_timeout_secs ||
    chinesePrompt !== preferences.chinese_prompt ||
    restorePunctuation !== preferences.restore_punctuation || terms.join('\n') !== preferences.glossary.join('\n')

  async function save() {
    const result = await onSave({
      codex_path: path.trim(), summary_timeout_secs: Number(timeout),
      chinese_prompt: chinesePrompt, restore_punctuation: restorePunctuation, glossary: terms,
    })
    if (result) {
      setSaved(true)
      setCheck(value => value + 1)
    }
  }

  return <section className="meeting-content settings-pane" aria-labelledby="settings-title">
    <header className="meeting-header"><h1 id="settings-title">设置</h1></header>
    <label htmlFor="asr-model">ASR 模型</label>
    <select id="asr-model" value={model} disabled={pending} onChange={event => void onSetModel(event.target.value as AsrModel)}>
      <option value="large_v3_turbo">{ASR_MODELS.large_v3_turbo}（约 547 MiB）</option>
      <option value="base">{ASR_MODELS.base}（约 141 MiB）</option>
    </select>
    <p className="muted">首次转录时下载所选模型。选择会用于之后启动的转录，也可在旧会议中重新处理。</p>
    <form onSubmit={event => { event.preventDefault(); void save() }}>
      <h2>Codex 纪要</h2>
      <label htmlFor="codex-path">Codex CLI 路径</label>
      <input id="codex-path" value={path} placeholder="留空自动查找"
        disabled={pending} onChange={event => { setPath(event.target.value); setSaved(false) }} />
      <div role="status" className={`codex-status ${status?.error ? 'job-error' : ''}`}>
        {status ? <>
          <strong>{status.error ? codexStates[status.error_code ?? ''] ?? '调用异常' : '已连接'}</strong>
          {status.version && <div>版本 <code>{status.version}</code></div>}
          {status.source && <div>来源 {codexSources[status.source]}</div>}
          {status.path && <div>实际路径 <code>{status.path}</code></div>}
          <div>纪要参数组 {summaryProfiles[status.summary_profile ?? 'default']}
            {' · '}{status.summary_profile ? '桥接脚本验证' : '应用默认'}</div>
          {status.error && <div>{status.error}</div>}
        </> : '正在检查 Codex…'}
      </div>
      <div><button type="button" disabled={pending} onClick={() => setCheck(value => value + 1)}>重新检查</button></div>
      <label htmlFor="summary-timeout">纪要生成总超时（秒）</label>
      <input id="summary-timeout" type="number" min={1} max={4294967295} step={1} required
        value={timeout} disabled={pending} onChange={event => { setTimeoutSeconds(event.target.value); setSaved(false) }} />
      <h2>转录</h2>
      <label className="checkbox"><input type="checkbox" checked={chinesePrompt} disabled={pending}
        onChange={event => { setChinesePrompt(event.target.checked); setSaved(false) }} />中文 Whisper 标点提示（选择中文时生效）</label>
      <label className="checkbox"><input type="checkbox" checked={restorePunctuation} disabled={pending}
        onChange={event => { setRestorePunctuation(event.target.checked); setSaved(false) }} />转录后自动补全中文标点</label>
      <label htmlFor="glossary">术语表</label>
      <textarea id="glossary" rows={8} value={glossary} disabled={pending} aria-describedby="glossary-hint"
        onChange={event => { setGlossary(event.target.value); setSaved(false) }} />
      <p id="glossary-hint" className="muted">每行一词。保存后用于下次转录，随转录稿保存并包含在 JSON 导出中。</p>
      <div className="settings-actions">
        <button type="submit" className="primary" disabled={pending || !changed}>保存设置</button>
        <button type="button" onClick={onClose}>返回会议</button>
      </div>
      {saved && <span role="status">设置已保存</span>}
    </form>
  </section>
}
