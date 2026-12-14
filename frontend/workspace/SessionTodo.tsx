import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import {
  Check,
  ClipboardList,
  CornerDownLeft,
  ListTodo,
  LoaderCircle,
  NotebookPen,
  Plus,
  Trash2,
  TriangleAlert,
  X,
} from 'lucide-react'
import {
  countPendingPrompts,
  type SessionTodo,
  type SessionTodoInput,
  type SessionTodoPrompt,
} from '../../shared/model'
import { AutosaveScheduler } from '../../shared/autosave'
import type { WorkspaceClient } from '../api'
import { useWorkspace } from './useWorkspace'
import { Dialog } from '../ui/Dialog'

const MAX_SCRATCHPAD_CHARS = 64_000
const MAX_PROMPTS = 100
const MAX_PROMPT_CHARS = 16_000
const AUTOSAVE_DEBOUNCE_MS = 500
const AUTOSAVE_MAX_WAIT_MS = 3_000

function keepaliveSave(client: WorkspaceClient, path: string, payload: SessionTodoInput) {
  const body = new Blob([JSON.stringify(payload)], { type: 'application/json' })
  // Browser fetch keepalive enforces a 64 KiB body ceiling; fall back to normal fetch for larger payloads.
  const keepalive = body.size < 60_000
  void client
    .request(`/api${path}`, {
      method: 'PUT',
      keepalive,
      body,
    })
    .catch(() => {})
}

function newPromptId() {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return `p-${crypto.randomUUID()}`
  }
  return `p-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`
}

function AutoGrowTextarea({
  value,
  onChange,
  minRows = 1,
  maxHeight = 200,
  placeholder,
  ariaLabel,
  maxLength,
  autoFocus = false,
  className = '',
}: {
  value: string
  onChange: (value: string) => void
  minRows?: number
  maxHeight?: number
  placeholder: string
  ariaLabel: string
  maxLength: number
  autoFocus?: boolean
  className?: string
}) {
  const ref = useRef<HTMLTextAreaElement>(null)
  useLayoutEffect(() => {
    const element = ref.current
    if (!element) return
    element.style.height = 'auto'
    const next = Math.min(element.scrollHeight, maxHeight)
    element.style.height = `${next}px`
    element.style.overflowY = element.scrollHeight > maxHeight ? 'auto' : 'hidden'
  }, [value, maxHeight])
  useEffect(() => {
    if (autoFocus) ref.current?.focus()
  }, [autoFocus])
  return (
    <textarea
      ref={ref}
      rows={minRows}
      className={`session-todo-textarea ${className}`}
      value={value}
      placeholder={placeholder}
      aria-label={ariaLabel}
      maxLength={maxLength}
      spellCheck={false}
      onChange={event => onChange(event.target.value)}
    />
  )
}

function DeletePopconfirm({ onConfirm, disabled = false }: { onConfirm: () => void; disabled?: boolean }) {
  const [open, setOpen] = useState(false)
  const [coords, setCoords] = useState<{ top: number; right: number; above: boolean } | null>(null)
  const triggerRef = useRef<HTMLButtonElement>(null)
  const cardRef = useRef<HTMLDivElement>(null)
  const titleId = useId()

  const updatePosition = useCallback(() => {
    const trigger = triggerRef.current
    if (!trigger) return
    const rect = trigger.getBoundingClientRect()
    const spaceBelow = window.innerHeight - rect.bottom
    const above = spaceBelow < 156 && rect.top > 156
    const right = Math.max(8, window.innerWidth - rect.right)
    const top = above ? rect.top - 8 : rect.bottom + 8
    setCoords({ top, right, above })
  }, [])

  useLayoutEffect(() => {
    if (!open) return
    updatePosition()
    const onResize = () => updatePosition()
    window.addEventListener('resize', onResize)
    window.addEventListener('scroll', onResize, true)
    return () => {
      window.removeEventListener('resize', onResize)
      window.removeEventListener('scroll', onResize, true)
    }
  }, [open, updatePosition])

  useEffect(() => {
    if (!open) return
    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as Node | null
      if (!target) return
      if (cardRef.current?.contains(target) || triggerRef.current?.contains(target)) return
      setOpen(false)
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault()
        event.stopPropagation()
        setOpen(false)
        triggerRef.current?.focus()
      }
    }
    document.addEventListener('pointerdown', onPointerDown, true)
    document.addEventListener('keydown', onKeyDown, true)
    return () => {
      document.removeEventListener('pointerdown', onPointerDown, true)
      document.removeEventListener('keydown', onKeyDown, true)
    }
  }, [open])

  return (
    <span className="popconfirm-anchor">
      <button
        ref={triggerRef}
        type="button"
        className="button small session-todo-delete-btn"
        disabled={disabled}
        aria-expanded={open}
        aria-haspopup="dialog"
        title="Delete prompt"
        onClick={() => setOpen(current => !current)}
      >
        <Trash2 size={14} aria-hidden="true" />
        <span>Delete</span>
      </button>
      {open && coords && (
        <div
          ref={cardRef}
          className={`popconfirm-card${coords.above ? ' above' : ''}`}
          role="alertdialog"
          aria-labelledby={titleId}
          style={{ top: `${coords.top}px`, right: `${coords.right}px` }}
          onPointerDown={event => event.stopPropagation()}
          onMouseDown={event => event.stopPropagation()}
        >
          <div className="popconfirm-header">
            <TriangleAlert size={16} className="popconfirm-icon" aria-hidden="true" />
            <div>
              <strong id={titleId}>Delete this prompt?</strong>
              <p>This pending prompt will be removed from this session.</p>
            </div>
          </div>
          <div className="popconfirm-actions">
            <button
              type="button"
              className="button small"
              onClick={() => {
                setOpen(false)
                triggerRef.current?.focus()
              }}
            >
              Cancel
            </button>
            <button
              type="button"
              className="button small danger"
              onClick={() => {
                setOpen(false)
                onConfirm()
              }}
            >
              Delete
            </button>
          </div>
        </div>
      )}
    </span>
  )
}

interface EditorState {
  status: 'idle' | 'loading' | 'saving' | 'dirty' | 'saved'
  error: string
}

function pendingPromptsTooltip(count: number, shortcut?: string, clickable?: boolean) {
  const noun = count === 1 ? 'prompt' : 'prompts'
  if (shortcut && clickable) return `${count} pending ${noun} in Session TODO · Click or press ${shortcut}`
  if (shortcut) return `${count} pending ${noun} in Session TODO (${shortcut})`
  if (clickable) return `${count} pending ${noun} in Session TODO · Click to open`
  return `${count} pending ${noun} in Session TODO`
}

function PendingPromptsBadgeInner({
  count,
  shortcut,
  onClick,
  variant = 'default',
}: {
  count: number
  shortcut?: string
  onClick?: () => void
  variant?: 'default' | 'terminal' | 'compact'
}) {
  const tooltipId = useId()
  const triggerRef = useRef<HTMLElement | null>(null)
  const timerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const [tipPos, setTipPos] = useState<{
    left: number
    top: number
    place: 'above' | 'below'
    align: 'left' | 'center' | 'right'
  } | null>(null)
  const tooltipText = pendingPromptsTooltip(count, shortcut, Boolean(onClick))
  const ariaLabel = pendingPromptsTooltip(count)

  const clearTimer = useCallback(() => {
    if (timerRef.current !== null) {
      clearTimeout(timerRef.current)
      timerRef.current = null
    }
  }, [])

  const showTooltip = useCallback(() => {
    const el = triggerRef.current
    if (!el) return
    const rect = el.getBoundingClientRect()
    const place: 'above' | 'below' = rect.top < 56 ? 'below' : 'above'
    const align: 'left' | 'center' | 'right' =
      rect.left < 220 ? 'left' : window.innerWidth - rect.right < 220 ? 'right' : 'center'
    const left =
      align === 'left'
        ? Math.max(8, rect.left)
        : align === 'right'
          ? Math.min(window.innerWidth - 8, rect.right)
          : rect.left + rect.width / 2
    const top = place === 'below' ? rect.bottom + 7 : rect.top - 7
    setTipPos({ left, top, place, align })
  }, [])

  const hideTooltip = useCallback(() => {
    clearTimer()
    setTipPos(null)
  }, [clearTimer])

  const scheduleTooltip = useCallback(() => {
    clearTimer()
    timerRef.current = setTimeout(() => {
      timerRef.current = null
      showTooltip()
    }, 220)
  }, [clearTimer, showTooltip])

  useEffect(() => {
    if (!tipPos) return
    const dismiss = () => hideTooltip()
    window.addEventListener('scroll', dismiss, true)
    window.addEventListener('resize', dismiss)
    return () => {
      window.removeEventListener('scroll', dismiss, true)
      window.removeEventListener('resize', dismiss)
    }
  }, [tipPos, hideTooltip])

  useEffect(() => () => clearTimer(), [clearTimer])

  const className = `chip session-todo-badge${variant !== 'default' ? ` ${variant}` : ''}`
  const iconSize = variant === 'compact' ? 10 : 11
  const content = (
    <>
      <ListTodo size={iconSize} aria-hidden="true" />
      <span>{count}</span>
    </>
  )

  return (
    <>
      {onClick ? (
        <button
          ref={node => {
            triggerRef.current = node
          }}
          type="button"
          className={className}
          aria-label={ariaLabel}
          aria-describedby={tipPos ? tooltipId : undefined}
          onMouseEnter={scheduleTooltip}
          onMouseLeave={hideTooltip}
          onFocus={showTooltip}
          onBlur={hideTooltip}
          onClick={event => {
            event.stopPropagation()
            hideTooltip()
            onClick()
          }}
        >
          {content}
        </button>
      ) : (
        <span
          ref={node => {
            triggerRef.current = node
          }}
          className={className}
          aria-label={ariaLabel}
          aria-describedby={tipPos ? tooltipId : undefined}
          onMouseEnter={scheduleTooltip}
          onMouseLeave={hideTooltip}
        >
          {content}
        </span>
      )}
      {tipPos &&
        createPortal(
          <span
            id={tooltipId}
            role="tooltip"
            className={`session-todo-tooltip ${tipPos.place} align-${tipPos.align}${variant === 'terminal' ? ' terminal' : ''}`}
            style={{ left: tipPos.left, top: tipPos.top }}
          >
            {tooltipText}
          </span>,
          document.body,
        )}
    </>
  )
}

/** Lowkey indicator for sessions with queued pending prompts; renders nothing when count is 0. */
export function PendingPromptsBadge({
  count,
  shortcut,
  onClick,
  variant = 'default',
}: {
  count: number
  shortcut?: string
  onClick?: () => void
  variant?: 'default' | 'terminal' | 'compact'
}) {
  if (count <= 0) return null
  return <PendingPromptsBadgeInner count={count} shortcut={shortcut} onClick={onClick} variant={variant} />
}

function SessionTodoEditor({
  targetId,
  sessionId,
  onTypeIn,
  typeInEnabled = true,
  typeInDisabledReason = 'Open the session in Terminal or Chat to type in prompts',
  onStatusChange,
  onPendingCountChange,
  flushRef,
}: {
  targetId: string
  sessionId: string
  onTypeIn?: (text: string) => void
  typeInEnabled?: boolean
  typeInDisabledReason?: string
  onStatusChange?: (state: EditorState) => void
  onPendingCountChange?: (count: number) => void
  flushRef?: React.MutableRefObject<(() => void) | null>
}) {
  const { api, client } = useWorkspace()
  const [scratchpad, setScratchpad] = useState('')
  const [prompts, setPrompts] = useState<SessionTodoPrompt[]>([])
  const [loaded, setLoaded] = useState(false)
  const [loading, setLoading] = useState(true)
  const [saving, setSaving] = useState(false)
  const [dirty, setDirty] = useState(false)
  const [savedOnce, setSavedOnce] = useState(false)
  const [error, setError] = useState('')
  const [focusId, setFocusId] = useState<string | null>(null)
  const [reloadTick, setReloadTick] = useState(0)

  const path = `/targets/${encodeURIComponent(targetId)}/sessions/${encodeURIComponent(sessionId)}/todo`
  const loadedRef = useRef(false)
  const schedulerRef = useRef<AutosaveScheduler<SessionTodoInput> | null>(null)
  const onPendingCountChangeRef = useRef(onPendingCountChange)
  useLayoutEffect(() => {
    onPendingCountChangeRef.current = onPendingCountChange
  })

  useEffect(() => {
    const status: EditorState['status'] = loading
      ? 'loading'
      : saving
        ? 'saving'
        : dirty
          ? 'dirty'
          : savedOnce
            ? 'saved'
            : 'idle'
    onStatusChange?.({ status, error })
  }, [loading, saving, dirty, savedOnce, error, onStatusChange])

  const flushNow = useCallback(() => {
    if (!loadedRef.current) return
    schedulerRef.current?.flush()
  }, [])

  useEffect(() => {
    if (!flushRef) return
    flushRef.current = flushNow
    return () => {
      if (flushRef.current === flushNow) flushRef.current = null
    }
  }, [flushRef, flushNow])

  useEffect(() => {
    const controller = new AbortController()
    let active = true
    const scheduler = new AutosaveScheduler<SessionTodoInput>({
      debounceMs: AUTOSAVE_DEBOUNCE_MS,
      maxWaitMs: AUTOSAVE_MAX_WAIT_MS,
      save: async payload => {
        await api<SessionTodo>(path, 'PUT', payload)
      },
      onState: next => {
        if (!active) return
        setDirty(next.dirty)
        setSaving(next.saving)
        if (next.savedOnce) setSavedOnce(true)
        if (next.error) {
          setError((next.error as Error).message || 'Could not save session TODO.')
        } else {
          setError('')
        }
      },
    })
    schedulerRef.current = scheduler

    const onPageHide = () => {
      if (!loadedRef.current || !scheduler.hasPending || scheduler.currentValue === undefined) return
      const pending = scheduler.currentValue
      scheduler.dispose()
      keepaliveSave(client, path, pending)
    }
    const onVisibilityChange = () => {
      if (document.visibilityState === 'hidden' && loadedRef.current) {
        scheduler.flush()
      }
    }
    window.addEventListener('pagehide', onPageHide)
    document.addEventListener('visibilitychange', onVisibilityChange)

    void api<SessionTodo>(path, 'GET', undefined, controller.signal).then(
      todo => {
        if (!active) return
        const next: SessionTodoInput = {
          scratchpad: todo.scratchpad ?? '',
          prompts: Array.isArray(todo.prompts) ? todo.prompts : [],
        }
        loadedRef.current = true
        setScratchpad(next.scratchpad)
        setPrompts(next.prompts)
        setLoaded(true)
        setLoading(false)
        setDirty(false)
        setError('')
        onPendingCountChangeRef.current?.(countPendingPrompts(next.prompts))
      },
      problem => {
        if (!active || controller.signal.aborted) return
        setLoading(false)
        setError((problem as Error).message || 'Could not load session TODO.')
      },
    )
    return () => {
      active = false
      controller.abort()
      window.removeEventListener('pagehide', onPageHide)
      document.removeEventListener('visibilitychange', onVisibilityChange)
      const pending = loadedRef.current && scheduler.hasPending ? scheduler.currentValue : undefined
      scheduler.dispose()
      if (schedulerRef.current === scheduler) schedulerRef.current = null
      if (pending !== undefined) keepaliveSave(client, path, pending)
    }
  }, [api, client, path, reloadTick])

  const updateScratchpad = (value: string) => {
    setScratchpad(value)
    schedulerRef.current?.schedule({ scratchpad: value, prompts })
  }

  const updatePrompt = (id: string, value: string) => {
    const nextPrompts = prompts.map(item => (item.id === id ? { ...item, text: value } : item))
    setPrompts(nextPrompts)
    onPendingCountChangeRef.current?.(countPendingPrompts(nextPrompts))
    schedulerRef.current?.schedule({ scratchpad, prompts: nextPrompts })
  }

  const addPrompt = () => {
    if (!loaded || prompts.length >= MAX_PROMPTS) return
    const id = newPromptId()
    const nextPrompts = [...prompts, { id, text: '' }]
    setPrompts(nextPrompts)
    setFocusId(id)
    schedulerRef.current?.saveNow({ scratchpad, prompts: nextPrompts })
  }

  const deletePrompt = (id: string) => {
    const nextPrompts = prompts.filter(item => item.id !== id)
    setPrompts(nextPrompts)
    onPendingCountChangeRef.current?.(countPendingPrompts(nextPrompts))
    schedulerRef.current?.saveNow({ scratchpad, prompts: nextPrompts })
  }

  const handleTypeIn = (text: string) => {
    if (!onTypeIn || !typeInEnabled || !text) return
    flushNow()
    onTypeIn(text)
  }

  if (loading && !loaded) {
    return (
      <div className="session-todo-loading" role="status">
        <LoaderCircle size={18} className="spin" aria-hidden="true" />
        <span>Loading session TODO…</span>
      </div>
    )
  }

  return (
    <div className="session-todo-content">
      {error && (
        <div className="session-todo-error" role="alert">
          <span>{error}</span>
          <button
            type="button"
            className="button small"
            onClick={() => {
              if (loaded) schedulerRef.current?.flush()
              else {
                setLoading(true)
                setError('')
                setReloadTick(tick => tick + 1)
              }
            }}
          >
            Retry
          </button>
        </div>
      )}

      <section className="session-todo-section" aria-label="Scratch pad">
        <div className="session-todo-section-header">
          <NotebookPen size={15} aria-hidden="true" />
          <h3>Scratch pad</h3>
        </div>
        <AutoGrowTextarea
          value={scratchpad}
          onChange={updateScratchpad}
          minRows={4}
          maxHeight={260}
          maxLength={MAX_SCRATCHPAD_CHARS}
          placeholder="Notes, links, checklists, or context for this session…"
          ariaLabel="Scratch pad"
          className="session-todo-scratchpad"
        />
      </section>

      <section className="session-todo-section" aria-label="Pending prompts">
        <div className="session-todo-section-header">
          <ClipboardList size={15} aria-hidden="true" />
          <h3>Pending prompts</h3>
          {prompts.length > 0 && <span className="session-todo-count">{prompts.length}</span>}
          <button
            type="button"
            className="button small session-todo-add-btn"
            disabled={!loaded || prompts.length >= MAX_PROMPTS}
            onClick={addPrompt}
          >
            <Plus size={14} aria-hidden="true" />
            <span>Add prompt</span>
          </button>
        </div>

        {prompts.length === 0 ? (
          <button
            type="button"
            className="session-todo-empty"
            disabled={!loaded || prompts.length >= MAX_PROMPTS}
            onClick={addPrompt}
          >
            No pending prompts yet. Click here or “Add prompt” to queue follow-ups you can type into the session later.
          </button>
        ) : (
          <ul className="session-todo-list">
            {prompts.map((prompt, index) => {
              const hasText = prompt.text.length > 0
              const canType = Boolean(onTypeIn) && typeInEnabled && hasText
              const typeTitle =
                !onTypeIn || !typeInEnabled
                  ? typeInDisabledReason
                  : !hasText
                    ? 'Write a prompt first'
                    : 'Type this prompt into the session'
              return (
                <li key={prompt.id} className="session-todo-row">
                  <AutoGrowTextarea
                    value={prompt.text}
                    onChange={value => updatePrompt(prompt.id, value)}
                    minRows={1}
                    maxHeight={200}
                    maxLength={MAX_PROMPT_CHARS}
                    placeholder="Write a prompt to type in later…"
                    ariaLabel={`Pending prompt ${index + 1}`}
                    autoFocus={focusId === prompt.id}
                  />
                  <div className="session-todo-row-actions">
                    <button
                      type="button"
                      className="button small session-todo-type-btn"
                      disabled={!canType}
                      title={typeTitle}
                      onClick={() => handleTypeIn(prompt.text)}
                    >
                      <CornerDownLeft size={14} aria-hidden="true" />
                      <span>Type In</span>
                    </button>
                    <DeletePopconfirm onConfirm={() => deletePrompt(prompt.id)} />
                  </div>
                </li>
              )
            })}
          </ul>
        )}
      </section>
    </div>
  )
}

function StatusBadge({ status }: { status: EditorState['status'] }) {
  if (status === 'loading') {
    return (
      <span className="session-todo-status">
        <LoaderCircle size={12} className="spin" aria-hidden="true" /> Loading…
      </span>
    )
  }
  if (status === 'saving') {
    return (
      <span className="session-todo-status">
        <LoaderCircle size={12} className="spin" aria-hidden="true" /> Saving…
      </span>
    )
  }
  if (status === 'dirty') {
    return <span className="session-todo-status">Unsaved</span>
  }
  if (status === 'saved') {
    return (
      <span className="session-todo-status saved">
        <Check size={12} aria-hidden="true" /> Saved
      </span>
    )
  }
  return null
}

/** Modal dialog for Web UI (Machines & Chat) opened from the session actions menu. */
export function SessionTodoDialog({
  targetId,
  sessionId,
  sessionName,
  onTypeIn,
  typeInEnabled = true,
  typeInDisabledReason,
  onPendingCountChange,
  onClose,
}: {
  targetId: string
  sessionId: string
  sessionName: string
  onTypeIn?: (text: string) => void
  typeInEnabled?: boolean
  typeInDisabledReason?: string
  onPendingCountChange?: (count: number) => void
  onClose: () => void
}) {
  const [state, setState] = useState<EditorState>({ status: 'loading', error: '' })
  const flushRef = useRef<(() => void) | null>(null)
  const close = () => {
    flushRef.current?.()
    onClose()
  }
  return (
    <Dialog
      title={
        <span className="session-todo-dialog-title">
          <ListTodo size={17} aria-hidden="true" />
          <span>Session TODO</span>
          <StatusBadge status={state.status} />
        </span>
      }
      description={sessionName}
      size="large"
      drafts={false}
      className="session-todo-dialog"
      onClose={close}
    >
      <SessionTodoEditor
        targetId={targetId}
        sessionId={sessionId}
        onTypeIn={onTypeIn}
        typeInEnabled={typeInEnabled}
        typeInDisabledReason={typeInDisabledReason}
        onStatusChange={setState}
        onPendingCountChange={onPendingCountChange}
        flushRef={flushRef}
      />
    </Dialog>
  )
}

/** Right-side overlay drawer for Web Terminal (never changes xterm geometry). */
export function TerminalTodoDrawer({
  targetId,
  sessionId,
  sessionName,
  connected,
  onTypeIn,
  onPendingCountChange,
  onClose,
}: {
  targetId: string
  sessionId: string
  sessionName: string
  connected: boolean
  onTypeIn: (text: string) => void
  onPendingCountChange?: (count: number) => void
  onClose: () => void
}) {
  const [state, setState] = useState<EditorState>({ status: 'loading', error: '' })
  const flushRef = useRef<(() => void) | null>(null)
  const drawerRef = useRef<HTMLElement>(null)
  const close = useCallback(() => {
    flushRef.current?.()
    onClose()
  }, [onClose])

  useEffect(() => {
    drawerRef.current?.focus({ preventScroll: true })
  }, [])

  return (
    <div
      className="terminal-todo-backdrop"
      onPointerDown={event => {
        if (event.target === event.currentTarget) close()
      }}
      onKeyDown={event => {
        event.stopPropagation()
        if (event.key === 'Escape') {
          event.preventDefault()
          close()
        }
      }}
    >
      <aside
        ref={drawerRef}
        className="terminal-todo-drawer"
        tabIndex={-1}
        role="dialog"
        aria-label={`Session TODO · ${sessionName}`}
      >
        <header className="terminal-todo-header">
          <span className="terminal-todo-icon">
            <ListTodo size={16} aria-hidden="true" />
          </span>
          <div className="terminal-todo-title">
            <strong>Session TODO</strong>
            <span>{sessionName}</span>
          </div>
          <StatusBadge status={state.status} />
          <button type="button" className="icon-button" aria-label="Close Session TODO" onClick={close}>
            <X size={17} />
          </button>
        </header>
        <div className="terminal-todo-body">
          <SessionTodoEditor
            targetId={targetId}
            sessionId={sessionId}
            onTypeIn={text => {
              onTypeIn(text)
              onClose()
            }}
            typeInEnabled={connected}
            typeInDisabledReason="Connect the terminal to type in this prompt"
            onStatusChange={setState}
            onPendingCountChange={onPendingCountChange}
            flushRef={flushRef}
          />
        </div>
      </aside>
    </div>
  )
}
