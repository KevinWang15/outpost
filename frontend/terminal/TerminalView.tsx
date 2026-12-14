import type { ImagePasteMode } from '../../shared/terminalFiles'
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import {
  Bell,
  CircleDot,
  BellOff,
  BellRing,
  ImagePlus,
  Keyboard,
  ListTodo,
  LoaderCircle,
  MessageSquareText,
  PanelTopClose,
  PanelTopOpen,
  RotateCw,
  Search,
  X,
} from 'lucide-react'
import '@xterm/xterm/css/xterm.css'
import '../styles/terminal.scss'
import { type CloseReason, type DeliveryWaitReason } from '../../shared/protocol'
import { imageMediaTypes } from '../../shared/images'
import { harnessLabel, type HarnessId } from '../../shared/harnesses'
import { countPendingPrompts, type SessionTodo } from '../../shared/model'
import { useWorkspace } from '../workspace/useWorkspace'
import { ToolIcon } from '../ui/ToolIcon'
import { openBrowserTab } from './browser'
import { screenText } from './clipboard'
import Composer from './Composer'
import KeyBar from './KeyBar'
import TerminalContextMenu from './TerminalContextMenu'
import TerminalTextDialog from './TerminalTextDialog'
import TerminalSearch from './TerminalSearch'
import TerminalFiles from './TerminalFiles'
import { PendingPromptsBadge, TerminalTodoDrawer } from '../workspace/SessionTodo'
import { ImageViewer, type ShownImage } from '../files/ImageViewer'
import { useShowError } from '../ui/error-context'
import type { UploadProgress } from '../../shared/terminal/uploads'
import type { DroppedFiles } from './clipboard'
import { DropMenu, UploadCard } from './TerminalDrop'
import { useTerminalSearch } from './useTerminalSearch'
import { isApple, touchInput as touch } from '../browser'
import { sessionTodoShortcut } from './shortcuts'
import { useTerminalViewport } from './viewport'
import type { TerminalModifiers } from './keys'
import type { TerminalState } from '../../shared/terminal/connection'
import { TerminalSession } from './session'
import { notificationLabels, useBellNotifications } from './useBellNotifications'

const closedTitles: Record<CloseReason, string> = {
  ended: 'Session ended',
  expired: 'Connection expired',
  outdated: 'Update required',
  unavailable: 'Connection unavailable',
  error: 'Disconnected',
}

type Props = {
  token: string
  /** The session this terminal shows, for its files' preview pages. */
  session: { targetId: string; sessionId: string }
  title: string
  onClose: () => void
}

const toolbarPreference = 'outpost.terminal.toolbar-hidden'
function savedToolbar() {
  try {
    const stored = localStorage.getItem(toolbarPreference)
    return stored !== 'true'
  } catch {
    return true
  }
}

export default function TerminalView({ token, session: shown, title, onClose }: Props) {
  const { api, client, remote } = useWorkspace()
  const container = useRef<HTMLDivElement>(null)
  useTerminalViewport(container)
  const surface = useRef<HTMLDivElement>(null),
    recovery = useRef<HTMLDivElement>(null),
    chooser = useRef<HTMLInputElement>(null)
  const session = useRef<TerminalSession | null>(null)
  const [state, setState] = useState<TerminalState>({ kind: 'connecting' })
  const [mountAttempt, setMountAttempt] = useState(0)
  /** Messages from other sessions, channels or schedules waiting to be typed in. */
  const [waiting, setWaiting] = useState<{ count: number; reason: DeliveryWaitReason | null }>({
    count: 0,
    reason: null,
  })
  const [name, setName] = useState(title)
  const [tool, setTool] = useState<HarnessId>()
  const [bellRinging, setBellRinging] = useState(false)
  const [status, setStatus] = useState('')
  const [dropped, setDropped] = useState<DroppedFiles | null>(null)
  const [upload, setUpload] = useState<UploadProgress | null>(null)
  const showError = useShowError()
  const [connection, setConnection] = useState<{ token: string; socket: TerminalSession['connection'] } | null>(null)
  const [filesRevision, setFilesRevision] = useState(0)
  const [blockedLink, setBlockedLink] = useState<string | null>(null)
  const [viewedImage, setViewedImage] = useState<ShownImage | null>(null)
  useEffect(
    () => () => {
      if (viewedImage) URL.revokeObjectURL(viewedImage.url)
    },
    [viewedImage],
  )
  const [keysShown, setKeysShown] = useState(touch)
  const [composerShown, setComposerShown] = useState(touch)
  const [todoShown, setTodoShown] = useState(false)
  const [pendingPrompts, setPendingPrompts] = useState(0)
  const [draft, setDraft] = useState('')
  const [textToSelect, setTextToSelect] = useState<string | null>(null)
  const hasDraft = draft.length > 0
  const [modifiers, setModifiers] = useState<TerminalModifiers>({})
  const statusTimer = useRef<ReturnType<typeof setTimeout>>(undefined)
  const connected = state.kind === 'connected'
  const [toolbarShown, setToolbarShown] = useState(savedToolbar)
  const showToolbar = (shown: boolean) => {
    setToolbarShown(shown)
    try {
      localStorage.setItem(toolbarPreference, String(!shown))
    } catch {
      /* The layout preference is optional. */
    }
    if (!touch()) session.current?.terminal.focus()
  }

  const focusRecovery = useCallback(() => {
    const panel = recovery.current
    if (!panel) return false
    if (!panel.contains(document.activeElement)) panel.querySelector('button')?.focus({ preventScroll: true })
    return true
  }, [])
  const restoreTerminalFocus = useCallback(() => {
    if (!focusRecovery()) session.current?.terminal.focus()
  }, [focusRecovery])
  const search = useTerminalSearch(restoreTerminalFocus)
  const { attach: attachSearch, open: openSearch, bufferChanged } = search
  const todoShortcut = useMemo(() => sessionTodoShortcut(isApple()), [])

  useEffect(() => {
    const controller = new AbortController()
    const path = `/targets/${encodeURIComponent(shown.targetId)}/sessions/${encodeURIComponent(shown.sessionId)}/todo`
    void api<SessionTodo>(path, 'GET', undefined, controller.signal).then(
      todo => {
        if (!controller.signal.aborted) setPendingPrompts(countPendingPrompts(todo.prompts ?? []))
      },
      () => {},
    )
    return () => controller.abort()
  }, [api, shown.targetId, shown.sessionId])

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (!todoShortcut.matches(event)) return
      event.preventDefault()
      event.stopPropagation()
      if (event.type === 'keydown' && !event.repeat) {
        setTodoShown(shown => {
          const next = !shown
          if (!next && !touch()) requestAnimationFrame(restoreTerminalFocus)
          return next
        })
      }
    }
    window.addEventListener('keydown', onKey, true)
    window.addEventListener('keyup', onKey, true)
    return () => {
      window.removeEventListener('keydown', onKey, true)
      window.removeEventListener('keyup', onKey, true)
    }
  }, [todoShortcut, restoreTerminalFocus])

  useLayoutEffect(() => {
    if (state.kind !== 'closed' || !document.hasFocus()) return
    // Inert removes focus from xterm. Give keyboard users a recovery action,
    // while preserving any toolbar, message-box, or dialog control they are using.
    const active = document.activeElement
    if (active === document.body || surface.current?.contains(active)) focusRecovery()
  }, [state.kind, focusRecovery])

  useEffect(() => {
    const previous = document.title
    document.title = bellRinging ? `🔔 ${name} rang a bell · Outpost` : `${name} · Outpost`
    return () => {
      document.title = previous
    }
  }, [name, bellRinging])

  // A message from another session never goes in over your draft.
  useEffect(() => {
    session.current?.connection.draft(hasDraft)
  }, [hasDraft, state.kind])

  const notify = useCallback((message: string, sticky = false) => {
    setStatus(message)
    clearTimeout(statusTimer.current)
    if (!sticky) statusTimer.current = setTimeout(() => setStatus(''), 4000)
  }, [])
  const notifications = useBellNotifications(notify)
  const selectText = () => {
    if (!session.current) return
    setTextToSelect(screenText(session.current.terminal))
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur()
  }
  const imageMode = useRef<ImagePasteMode>('attachment')
  const chooseImage = (mode: ImagePasteMode) => {
    imageMode.current = mode
    chooser.current?.click()
  }

  useEffect(() => () => clearTimeout(statusTimer.current), [])

  useEffect(() => {
    let current: TerminalSession
    try {
      current = new TerminalSession({
        client,
        surface: surface.current!,
        container: container.current!,
        title,
        token,
        state: next => {
          setState(next)
          if (next.kind === 'connected') setConnection({ token, socket: current.connection })
        },
        deliveries: (count, reason) => setWaiting({ count, reason: count > 0 ? (reason ?? null) : null }),
        titleChanged: setName,
        toolChanged: setTool,
        bellChanged: setBellRinging,
        modifiersChanged: setModifiers,
        notice: notify,
        dropped: setDropped,
        uploadChanged: setUpload,
        failed: showError,
        blockedLink: setBlockedLink,
        viewImage: image => setViewedImage({ ...image, url: URL.createObjectURL(image.blob) }),
        filesChanged: () => setFilesRevision(value => value + 1),
        showComposer: () => setComposerShown(true),
        focusRecovery,
        attachSearch,
        bufferChanged,
      })
    } catch (error) {
      // A discarded StrictMode mount must not publish a stale initialization failure.
      const failure = setTimeout(
        () =>
          setState({
            kind: 'closed',
            reason: 'error',
            message: `Could not start the terminal: ${(error as Error).message}`,
          }),
        0,
      )
      return () => clearTimeout(failure)
    }
    session.current = current
    return () => {
      session.current = null
      current.dispose()
    }
  }, [client, token, title, mountAttempt, notify, showError, focusRecovery, attachSearch, bufferChanged])

  const send = async (text: string) => {
    if (!session.current) throw new Error('The terminal is not available. Your draft is kept.')
    await session.current.submit(text)
  }
  const typeInPrompt = (text: string) => {
    if (!session.current?.typeIn(text)) {
      notify('Connect the terminal before typing in a prompt.')
      return
    }
    notify('Typed prompt into terminal')
    if (!touch()) session.current?.terminal.focus()
  }
  const label =
    state.kind === 'connected'
      ? 'Connected'
      : state.kind === 'connecting'
        ? 'Connecting…'
        : state.kind === 'reconnecting'
          ? `Reconnecting… (${state.attempt})`
          : 'Disconnected'

  return (
    <div ref={container} className="terminal-view" role="dialog" aria-label={`Terminal · ${name}`}>
      <header className="terminal-bar" hidden={!toolbarShown}>
        <div className="terminal-title">
          {tool && (
            <span className="terminal-tool" title={harnessLabel(tool)}>
              <ToolIcon tool={tool} size={15} />
            </span>
          )}
          <strong>{name}</strong>
          {remote?.auditRequired && (
            <span
              className="terminal-state recording"
              title="Gateway recording required"
              aria-label="Gateway recording required"
            >
              <CircleDot size={13} aria-hidden />
              <span className="terminal-state-label">Recording required</span>
            </span>
          )}
          <PendingPromptsBadge
            count={pendingPrompts}
            shortcut={todoShortcut.keys}
            variant="terminal"
            onClick={() => setTodoShown(shown => !shown)}
          />
          <span className={`terminal-state ${state.kind}`} role="status" aria-label={label} title={label}>
            {state.kind === 'connecting' || state.kind === 'reconnecting' ? (
              <LoaderCircle className="spin" size={12} />
            ) : (
              <i />
            )}
            <span className="terminal-state-label">{label}</span>
          </span>
        </div>
        <div className="terminal-actions">
          <button
            className="icon-button terminal-find"
            title="Find in terminal"
            aria-label="Find in terminal"
            disabled={state.kind === 'closed'}
            onClick={openSearch}
          >
            <Search size={17} />
          </button>
          <button
            className="icon-button"
            title="Hide terminal toolbar"
            aria-label="Hide terminal toolbar"
            onClick={() => showToolbar(false)}
          >
            <PanelTopClose size={17} />
          </button>
          <button
            className="icon-button"
            title={notificationLabels[notifications.permission]}
            aria-label={notificationLabels[notifications.permission]}
            disabled={notifications.requesting}
            onClick={notifications.request}
          >
            {notifications.requesting ? (
              <LoaderCircle className="spin" size={17} />
            ) : notifications.permission === 'granted' ? (
              <BellRing size={17} />
            ) : notifications.permission === 'default' ? (
              <Bell size={17} />
            ) : (
              <BellOff size={17} />
            )}
          </button>
          <input
            ref={chooser}
            type="file"
            hidden
            accept={imageMediaTypes.join(',')}
            onChange={event => {
              const file = event.target.files?.[0]
              event.target.value = ''
              if (file) void session.current?.pasteImage(file, imageMode.current)
            }}
          />
          <button
            className="icon-button"
            title="Paste an image"
            aria-label="Paste an image"
            disabled={!connected}
            onClick={() => chooseImage('attachment')}
          >
            <ImagePlus size={17} />
            <span className="terminal-action-label">Image</span>
          </button>
          <button
            className="icon-button"
            title="On-screen keys"
            aria-label="On-screen keys"
            aria-pressed={keysShown}
            onClick={() => setKeysShown(!keysShown)}
          >
            <Keyboard size={17} />
            <span className="terminal-action-label">Keys</span>
          </button>
          <button
            className="icon-button"
            title="Message box"
            aria-label="Message box"
            aria-pressed={composerShown}
            onClick={() => setComposerShown(!composerShown)}
          >
            <MessageSquareText size={17} />
            <span className="terminal-action-label">Message</span>
          </button>
          <button
            className="icon-button"
            title={`Session TODO (${todoShortcut.keys})`}
            aria-label="Session TODO"
            aria-keyshortcuts={todoShortcut.ariaKeyShortcuts}
            aria-pressed={todoShown}
            onClick={() => setTodoShown(shown => !shown)}
          >
            <ListTodo size={17} />
            <span className="terminal-action-label">TODO</span>
          </button>
          <button
            className="icon-button"
            title="Close terminal (the session keeps running)"
            aria-label="Close terminal"
            onClick={onClose}
          >
            <X size={18} />
          </button>
        </div>
      </header>
      {!toolbarShown && (
        <button
          className="icon-button terminal-show-toolbar"
          title="Show terminal toolbar"
          aria-label="Show terminal toolbar"
          onClick={() => showToolbar(true)}
        >
          <PanelTopOpen size={17} />
        </button>
      )}
      <div className="terminal-body">
        <TerminalContextMenu
          connected={connected}
          actions={{
            canCopy: () => session.current?.clipboard.canCopy() ?? false,
            copy: () => void session.current?.clipboard.copy(),
            paste: () => void session.current?.clipboard.paste(),
            selectAll: () => session.current?.terminal.selectAll(),
            selectText,
            find: openSearch,
            clear: () => session.current?.clearScreen(),
            pasteImage: mode =>
              mode === 'path'
                ? void session.current?.clipboard.paste('path', () => chooseImage('path'))
                : chooseImage(mode),
            focus: () => {
              if (!touch()) session.current?.terminal.focus()
            },
          }}
          controls={[
            { label: 'Terminal toolbar', shown: toolbarShown, onChange: showToolbar },
            { label: 'Message box', shown: composerShown, onChange: setComposerShown },
            { label: 'Session TODO', shown: todoShown, shortcut: todoShortcut.keys, onChange: setTodoShown },
            { label: 'On-screen keys', shown: keysShown, onChange: setKeysShown },
          ]}
        >
          <div className="terminal-surface" ref={surface} inert={state.kind === 'closed'} />
        </TerminalContextMenu>
        {connection?.token === token && (
          <TerminalFiles
            key={token}
            connection={connection.socket}
            session={shown}
            connected={connected}
            revision={filesRevision}
            restoreFocus={restoreTerminalFocus}
          />
        )}
        {search.visible && state.kind !== 'closed' && <TerminalSearch search={search} />}
        {todoShown && (
          <TerminalTodoDrawer
            targetId={shown.targetId}
            sessionId={shown.sessionId}
            sessionName={name}
            connected={connected}
            onTypeIn={typeInPrompt}
            onPendingCountChange={setPendingPrompts}
            onClose={() => {
              setTodoShown(false)
              if (!touch()) restoreTerminalFocus()
            }}
          />
        )}
        {viewedImage && (
          <ImageViewer
            image={viewedImage}
            close={() => {
              setViewedImage(null)
              if (!touch()) session.current?.terminal.focus()
            }}
          />
        )}
        {dropped && (
          <DropMenu
            drop={dropped}
            machine={session.current?.machine ?? null}
            connected={connected}
            uploading={upload !== null}
            onAttach={file => void session.current?.pasteImage(file)}
            onUpload={files => void session.current?.uploadFiles(files)}
            onClose={() => {
              setDropped(null)
              if (!touch()) session.current?.terminal.focus()
            }}
          />
        )}
        {upload && <UploadCard upload={upload} onCancel={() => session.current?.cancelUpload()} />}
        {/* Notices float over the screen; they must never change PTY geometry. */}
        <div className={`terminal-notices${!toolbarShown ? ' toolbar-hidden' : ''}`}>
          {(status || (!toolbarShown && (state.kind === 'connecting' || state.kind === 'reconnecting'))) && (
            <div className="terminal-notice" role="status">
              <span>{status || label}</span>
              {status && (
                <button className="icon-button" aria-label="Dismiss notice" onClick={() => setStatus('')}>
                  <X size={16} />
                </button>
              )}
            </div>
          )}
          {blockedLink && (
            <div className="terminal-notice terminal-notice-link">
              <span>
                The session wants to open <code>{blockedLink}</code>
              </span>
              <button
                className="button small primary"
                onClick={() => {
                  if (openBrowserTab(blockedLink)) setBlockedLink(null)
                  else notify('Allow pop-ups for Outpost, then try again, or copy the link into your browser.', true)
                }}
              >
                Open link
              </button>
              <button className="button small" onClick={() => setBlockedLink(null)}>
                Dismiss
              </button>
            </div>
          )}
          {waiting.count > 0 && connected && (
            <div className="terminal-notice" role="status">
              <span>
                {waiting.count === 1 ? '1 message' : `${waiting.count} messages`} from other sessions waiting
                {waiting.reason === 'manual'
                  ? ' · manual mode'
                  : waiting.reason === 'busy'
                    ? ' · agent busy'
                    : waiting.reason === 'draft'
                      ? ' · paused for draft'
                      : waiting.reason === 'typing'
                        ? ' · paused while typing'
                        : ''}
              </span>
              <button className="button small" onClick={() => session.current?.connection.deliverNow()}>
                Deliver now
              </button>
            </div>
          )}
          {bellRinging && (
            <div className="terminal-notice terminal-bell" role="status">
              <Bell size={16} aria-hidden="true" />
              <span>{name} rang a bell</span>
              <button
                className="icon-button"
                aria-label="Dismiss bell notification"
                onClick={() => session.current?.bells.acknowledge()}
              >
                <X size={16} />
              </button>
            </div>
          )}
        </div>
        {state.kind === 'closed' && (
          <div className="terminal-closed" ref={recovery}>
            <h3>{closedTitles[state.reason]}</h3>
            <p>{state.message}</p>
            <div>
              {state.reason === 'outdated' ? (
                <button className="button primary" onClick={() => window.location.reload()}>
                  <RotateCw size={15} />
                  Reload
                </button>
              ) : (
                state.reason !== 'expired' && (
                  <button
                    className="button primary"
                    onClick={() => {
                      if (session.current) session.current.connection.reconnect()
                      else setMountAttempt(attempt => attempt + 1)
                    }}
                  >
                    <RotateCw size={15} />
                    Reconnect
                  </button>
                )
              )}
              <button className="button" onClick={onClose}>
                Close
              </button>
            </div>
          </div>
        )}
      </div>
      {keysShown && (
        <KeyBar
          enabled={connected}
          modifiers={modifiers}
          onModifiers={next => {
            session.current?.setModifiers(next)
            if (!touch()) session.current?.terminal.focus()
          }}
          onKey={(key, extra) => session.current?.press(key, extra)}
          onCopy={() => {
            if (touch() && !session.current?.clipboard.canCopy()) selectText()
            else void session.current?.clipboard.copy()
          }}
          onPaste={() => void session.current?.clipboard.paste()}
          onSelectText={selectText}
          onKeyboard={() => {
            const active = document.activeElement
            if (active instanceof HTMLTextAreaElement || active instanceof HTMLInputElement) active.blur()
            else session.current?.terminal.focus()
          }}
        />
      )}
      <Composer
        enabled={connected}
        visible={composerShown}
        text={draft}
        onChange={setDraft}
        onSend={send}
        onError={message => notify(message, true)}
      />
      {textToSelect !== null && <TerminalTextDialog text={textToSelect} onClose={() => setTextToSelect(null)} />}
    </div>
  )
}
