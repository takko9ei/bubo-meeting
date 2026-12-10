import { useEffect, useState } from 'react'
import { DiagnosticDetails } from './DiagnosticDetails'
import { api, ASR_MODELS, summaryStageLabel, type AsrModel, type CodexStatus, type Preferences, type SummaryStage } from './api'

const codexSources = { auto: '自动探测', bridge: '桥接脚本', manual: '手动指定' }
const codexStates: Record<string, string> = {
  CODEX_UNAVAILABLE: '未找到 Codex', NOT_LOGGED_IN: '未登录', TIMEOUT: '检查超时', MODEL_AT_CAPACITY: '模型容量不足',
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
  const [codexModel, setCodexModel] = useState(preferences.codex_model)
  const [automaticModel, setAutomaticModel] = useState(!preferences.codex_model)
  const [timeout, setTimeoutSeconds] = useState(String(Math.min(preferences.summary_timeout_secs, 300)))
  const [chinesePrompt, setChinesePrompt] = useState(preferences.chinese_prompt)
  const [restorePunctuation, setRestorePunctuation] = useState(preferences.restore_punctuation)
  const [glossary, setGlossary] = useState(preferences.glossary.join('\n'))
  const [check, setCheck] = useState(0)
  const [status, setStatus] = useState<CodexStatus | null>(null)
  const [probeStage, setProbeStage] = useState<SummaryStage | null>(null)
  const [probeError, setProbeError] = useState('')
  const [saved, setSaved] = useState(false)

  useEffect(() => {
    let current = true
    setStatus(null)
    setProbeError('')
    void api.codexStatus().then(result => {
      if (current) setStatus(result)
    }).catch(reason => {
      if (current) setStatus({ error: String(reason), path: null, version: null, source: null,
        error_code: null, error_detail: null })
    })
    return () => { current = false }
  }, [check])

  const terms = glossary.split('\n').map(term => term.trim()).filter(Boolean)
  const selectedModel = automaticModel ? '' : codexModel.trim()
  const changed = path.trim() !== preferences.codex_path || selectedModel !== preferences.codex_model ||
    Number(timeout) !== Math.min(preferences.summary_timeout_secs, 300) ||
    chinesePrompt !== preferences.chinese_prompt ||
    restorePunctuation !== preferences.restore_punctuation || terms.join('\n') !== preferences.glossary.join('\n')

  async function save() {
    const result = await onSave({
      codex_path: path.trim(), codex_model: selectedModel, summary_timeout_secs: Number(timeout),
      chinese_prompt: chinesePrompt, restore_punctuation: restorePunctuation, glossary: terms,
    })
    if (result) {
      setSaved(true)
      setCheck(value => value + 1)
    }
  }

  async function reprobe() {
    setProbeError('')
    setProbeStage('preflight')
    try {
      setStatus(await api.reprobeCodex(setProbeStage))
    } catch (reason) {
      setProbeError(String(reason))
    } finally {
      setProbeStage(null)
    }
  }

  return <section className="meeting-content settings-pane" aria-labelledby="settings-title">
    <header className="meeting-header"><h1 id="settings-title">设置</h1></header>
    <label htmlFor="asr-model">本地转录模型</label>
    <select id="asr-model" value={model} disabled={pending} onChange={event => void onSetModel(event.target.value as AsrModel)}>
      <option value="large_v3_turbo">标准（约 547 MiB）</option>
      <option value="base">轻量（约 141 MiB）</option>
    </select>
    <p className="muted">首次转录时会下载所选模型。录音和导入可直接使用。</p>
    <details className="muted"><summary>模型详情</summary><p>{ASR_MODELS[model]}</p></details>
    <form onSubmit={event => { event.preventDefault(); void save() }}>
      <h2>Codex 纪要</h2>
      <label htmlFor="codex-path">Codex CLI 路径</label>
      <input id="codex-path" value={path} placeholder="留空自动查找"
        disabled={pending} onChange={event => { setPath(event.target.value); setSaved(false) }} />
      <label htmlFor="codex-model-mode">Codex 模型</label>
      <select id="codex-model-mode" value={automaticModel ? 'auto' : 'fixed'} disabled={pending}
        onChange={event => { setAutomaticModel(event.target.value === 'auto'); setSaved(false) }}>
        <option value="auto">默认（gpt-6.2-sol）</option>
        <option value="fixed">指定模型</option>
      </select>
      {!automaticModel && <>
        <label htmlFor="codex-model">模型名称</label>
        <input id="codex-model" value={codexModel} required maxLength={128} disabled={pending}
          onChange={event => { setCodexModel(event.target.value); setSaved(false) }} />
      </>}
      <div role="status" className={`codex-status ${!probeStage && status?.error ? 'job-error' : ''}`}>
        {probeStage ? summaryStageLabel(probeStage) : status ? <>
          <strong>{status.error ? codexStates[status.error_code ?? ''] ?? '调用异常' : '已连接'}</strong>
          {(status.version || status.source || status.path || status.model_provider || status.error) && <details>
            <summary>连接详情</summary>
            {status.version && <div>版本 <code>{status.version}</code></div>}
            {status.source && <div>来源 {codexSources[status.source]}</div>}
            {status.path && <div>实际路径 <code>{status.path}</code></div>}
            {status.model_provider && <div>首选模型 <code>{status.effective_model ?? '由 CLI 选择'}</code> · {status.model_provider}</div>}
            {status.error && <div>{status.error}</div>}
          </details>}
        </> : '正在检查 Codex…'}
      </div>
      {probeError && <p role="alert" className="job-error">{probeError}</p>}
      {!probeStage && status?.error_detail && <DiagnosticDetails label="查看错误详情" text={status.error_detail} />}
      {!probeStage && status?.connection_report && <DiagnosticDetails label="查看连接自检报告" text={status.connection_report} />}
      <div className="settings-actions">
        <button type="button" disabled={pending || !!probeStage} onClick={() => setCheck(value => value + 1)}>重新检查</button>
        <button type="button" disabled={pending || !!probeStage || !status} onClick={() => void reprobe()}>运行连接自检</button>
      </div>
      <p className="muted">连接自检只使用合成样本，完成后可复制报告。</p>
      <label htmlFor="summary-timeout">纪要生成总时限（秒）</label>
      <input id="summary-timeout" type="number" min={1} max={300} step={1} required
        value={timeout} disabled={pending} onChange={event => { setTimeoutSeconds(event.target.value); setSaved(false) }} />
      <h2>转录</h2>
      <label className="checkbox"><input type="checkbox" checked={chinesePrompt} disabled={pending}
        onChange={event => { setChinesePrompt(event.target.checked); setSaved(false) }} />中文转录时提示添加标点</label>
      <label className="checkbox"><input type="checkbox" checked={restorePunctuation} disabled={pending}
        onChange={event => { setRestorePunctuation(event.target.checked); setSaved(false) }} />转录后自动补全中文标点</label>
      <label htmlFor="glossary">术语表</label>
      <textarea id="glossary" rows={8} value={glossary} disabled={pending} aria-describedby="glossary-hint"
        onChange={event => { setGlossary(event.target.value); setSaved(false) }} />
      <p id="glossary-hint" className="muted">每行一词。保存后用于下次转录，随转录稿保存并包含在 JSON 导出中。</p>
      <div className="settings-actions">
        <button type="submit" className="primary" disabled={pending || !!probeStage || !changed || (!automaticModel && !selectedModel)}>保存设置</button>
        <button type="button" onClick={onClose}>返回会议</button>
      </div>
      {saved && <span role="status">设置已保存</span>}
    </form>
  </section>
}
