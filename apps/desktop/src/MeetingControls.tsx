import { useEffect, useLayoutEffect, useRef, type KeyboardEvent } from 'react'
import { createPortal } from 'react-dom'
import { timestamp, type Meeting, type SaveFormat } from './api'

export function NameEditor({ label, name, maxLength, pending, onSave, onCancel }: {
  label: string
  name: string
  maxLength: number
  pending: boolean
  onSave: (name: string) => void
  onCancel: () => void
}) {
  return <form className="inline-form name-editor" onSubmit={event => {
    event.preventDefault()
    const value = String(new FormData(event.currentTarget).get('name')).trim()
    if (value && !pending) onSave(value)
  }} onKeyDown={event => {
    if (event.key === 'Escape' && !event.nativeEvent.isComposing) {
      event.preventDefault()
      event.stopPropagation()
      onCancel()
    }
  }}>
    <input name="name" aria-label={label} defaultValue={name} maxLength={maxLength} required
      autoFocus onFocus={event => event.currentTarget.select()} readOnly={pending} />
    <button type="submit" disabled={pending}>保存</button>
    <button type="button" className="quiet" onClick={onCancel}>取消</button>
  </form>
}

const EXPORTS: { format: SaveFormat; name: string }[] = [
  { format: 'markdown', name: 'MD' }, { format: 'txt', name: 'TXT' }, { format: 'json', name: 'JSON' },
]

export function MeetingMenu({ meeting, x, y, exporting, disabled, deleteDisabled,
  onToggleExports, onClose, onRename, onDelete, onExport }: {
  meeting: Meeting
  x: number
  y: number
  exporting: boolean
  disabled: boolean
  deleteDisabled: boolean
  onToggleExports: (open: boolean) => void
  onClose: (restoreFocus: boolean) => void
  onRename: () => void
  onDelete: () => void
  onExport: (format: SaveFormat) => void
}) {
  const menu = useRef<HTMLDivElement>(null)
  const exportButton = useRef<HTMLButtonElement>(null)

  useEffect(() => {
    menu.current?.querySelector<HTMLElement>('button:not(:disabled)')?.focus()
  }, [])
  useLayoutEffect(() => {
    const element = menu.current!
    const { width, height } = element.getBoundingClientRect()
    element.style.left = `${Math.max(8, Math.min(x, innerWidth - width - 8))}px`
    element.style.top = `${Math.max(8, Math.min(y, innerHeight - height - 8))}px`
    if (exporting) element.querySelector<HTMLElement>('[role="group"] button')?.focus()
  }, [x, y, exporting])
  useEffect(() => {
    function outside(event: PointerEvent) {
      if (event.target instanceof Node && !menu.current?.contains(event.target)) onClose(false)
    }
    document.addEventListener('pointerdown', outside)
    return () => document.removeEventListener('pointerdown', outside)
  }, [onClose])

  function keyDown(event: KeyboardEvent) {
    const items = [...menu.current!.querySelectorAll<HTMLButtonElement>('button:not(:disabled)')]
    const current = items.indexOf(document.activeElement as HTMLButtonElement)
    if (event.key === 'Escape' || (event.key === 'ArrowLeft' && exporting)) {
      event.preventDefault()
      if (exporting) {
        onToggleExports(false)
        exportButton.current?.focus()
      } else {
        onClose(true)
      }
    } else if (event.key === 'ArrowRight' && document.activeElement === exportButton.current) {
      event.preventDefault()
      onToggleExports(true)
    } else if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault()
      const offset = event.key === 'ArrowDown' ? 1 : -1
      items[(current + offset + items.length) % items.length]?.focus()
    } else if (event.key === 'Tab') {
      onClose(true)
    }
  }

  return createPortal(<div ref={menu} role="menu" aria-label={`${meeting.title} 的操作`}
    className="meeting-menu" onKeyDown={keyDown}>
    <button type="button" role="menuitem" disabled={disabled} onClick={onRename}>重命名</button>
    <button type="button" role="menuitem" ref={exportButton} disabled={disabled}
      aria-expanded={exporting} onClick={() => onToggleExports(!exporting)}>
      导出 <span aria-hidden="true">{exporting ? '⌄' : '›'}</span>
    </button>
    {exporting && <div role="group" className="export-submenu" aria-label="导出格式">
      {EXPORTS.map(({ format, name }) => <button type="button" role="menuitem" key={format}
        disabled={disabled} onClick={() => onExport(format)}>{name}</button>)}
    </div>}
    <button type="button" role="menuitem" className="danger" disabled={disabled || deleteDisabled}
      onClick={onDelete}>删除会议</button>
  </div>, document.body)
}

export function DeleteMeetingDialog({ meeting, duration, pending, error, onCancel, onConfirm }: {
  meeting: Meeting
  duration: number
  pending: boolean
  error: string
  onCancel: () => void
  onConfirm: () => void
}) {
  const dialog = useRef<HTMLDialogElement>(null)
  useEffect(() => {
    dialog.current?.showModal()
  }, [])
  function cancel() {
    dialog.current?.close()
    onCancel()
  }
  return <dialog ref={dialog} className="summary-dialog delete-dialog" aria-labelledby="delete-meeting-title"
    aria-describedby="delete-meeting-description" onCancel={event => {
      event.preventDefault()
      if (!pending) cancel()
    }}>
    <h2 id="delete-meeting-title">确认删除会议</h2>
    <div id="delete-meeting-description">
      <p><strong>{meeting.title}</strong></p>
      <p>录音时长 <time>{timestamp(duration)}</time></p>
      <p>将永久删除本机的录音、转录稿、笔记和纪要。</p>
    </div>
    {error && <p className="job-error" role="alert">{error}</p>}
    <div className="summary-dialog-actions">
      <button type="button" className="quiet" disabled={pending} onClick={cancel}>取消</button>
      <button type="button" className="danger" disabled={pending} onClick={onConfirm}>确认删除</button>
    </div>
  </dialog>
}
