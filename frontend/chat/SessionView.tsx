import { useConnect } from '../connect/useConnect'
import ConnectDialog from '../connect/ConnectDialog'
import { useEffect, useMemo, useState } from 'react'
import type * as acp from '@agentclientprotocol/sdk'
import {
  ArrowDown,
  ArrowLeft,
  CircleAlert,
  Files,
  History,
  LoaderCircle,
  NotebookPen,
  Play,
  Square,
  SquareTerminal,
  Trash2,
} from 'lucide-react'
import { activityLabel } from '../../shared/activity'
import { sessionKey, type SessionRef } from '../../shared/chatApi'
import { linkedFile, type ChatInfo } from '../../shared/chatHost'
import { harnessLabel } from '../../shared/harnesses'
import { isApple } from '../browser'
import { sessionTodoShortcut } from '../terminal/shortcuts'
import { FileViewer } from '../files/FileViewer'
import { useSessionFiles } from '../files/useSessionFiles'
import { SessionMenu } from '../workspace/SessionMenu'
import { PendingPromptsBadge, SessionTodoDialog } from '../workspace/SessionTodo'
import { MachineLink } from './Dialogs'
import { FilesPanel } from './Files'
import { Avatar } from './Avatar'
import { transcriptOf } from './client'
import Composer from './Composer'
import { presence, presenceLabel } from './format'
import { ConversationContext, FilesContext, useChat, type ConversationActions } from './context'
import { Turn } from './Turn'
import { usePinnedScroll } from './usePinnedScroll'
import { useShowError } from '../ui/error-context'

const page = 60

function flatOptions(option: acp.SessionConfigOption) {
  if (option.type !== 'select') return []
  return option.options.flatMap(item => ('group' in item ? item.options : [item]))
}

/** Mode and model, as the agent offers them. */
function Settings({ target, info }: { target: SessionRef; info: ChatInfo | null }) {
  const { client } = useChat()
  const showError = useShowError()
  if (!info || info.state !== 'ready') return null
  const shown = info.config.filter(
    option => option.type === 'select' && ['mode', 'model', 'thought_level'].includes(option.category ?? option.id),
  )
  const options = shown.length ? shown : info.config.filter(option => option.type === 'select').slice(0, 2)
  const set = async (message: Parameters<typeof client.request>[0]) => {
    const result = await client.request(message)
    if (!result.ok) showError('Could not change the setting', result.message ?? 'The change was not applied.')
  }
  return (
    <div className="session-settings">
      {options.map(option => (
        <label key={option.id} className="session-setting" title={option.description ?? option.name}>
          <span>{option.name}</span>
          <select
            value={String(option.currentValue)}
            onChange={event => void set({ type: 'config', ...target, configId: option.id, value: event.target.value })}
          >
            {flatOptions(option).map(item => (
              <option key={item.value} value={item.value}>
                {item.name}
              </option>
            ))}
          </select>
        </label>
      ))}
      {!options.length && info.modes && (
        <label className="session-setting">
          <span>Mode</span>
          <select
            value={info.modes.currentModeId}
            onChange={event => void set({ type: 'mode', ...target, modeId: event.target.value })}
          >
            {info.modes.availableModes.map(mode => (
              <option key={mode.id} value={mode.id}>
                {mode.name}
              </option>
            ))}
          </select>
        </label>
      )}
    </div>
  )
}

export default function SessionView({ target: selected, onBack }: { target: SessionRef; onBack: () => void }) {
  const { client, open } = useChat()
  const { targetId, sessionId } = selected
  const target = useMemo(() => ({ targetId, sessionId }), [targetId, sessionId])
  const key = sessionKey(target)
  const session = client.session(target)
  const connector = useConnect({ id: targetId, name: session?.target ?? '' }, () => {})
  const conversation = client.conversations.get(key)
  const journal = conversation?.journal ?? null
  const info = conversation?.info ?? null
  // transcriptOf memoizes per journal version.
  const view = journal ? transcriptOf(journal) : null
  const terminal = info ? !!info.nativeTerminal : session?.driver === 'terminal'
  const [limit, setLimit] = useState(page)
  const [todoOpen, setTodoOpen] = useState(false)
  const [insertedPrompt, setInsertedPrompt] = useState<{ id: number; text: string } | null>(null)
  const todoShortcut = useMemo(() => sessionTodoShortcut(isApple()), [])
  const hasSession = Boolean(session)
  useEffect(() => {
    if (!hasSession) return
    const onKeyDown = (event: KeyboardEvent) => {
      if (!todoShortcut.matches(event)) return
      event.preventDefault()
      event.stopPropagation()
      if (!event.repeat) setTodoOpen(shown => !shown)
    }
    window.addEventListener('keydown', onKeyDown, true)
    return () => window.removeEventListener('keydown', onKeyDown, true)
  }, [hasSession, todoShortcut])
  const { scroller, behind, onScroll, jumpToLatest, pin } = usePinnedScroll([view, info?.state])

  // Follow the session while this view shows it. Viewing never starts the coding
  // tool; Start or sending a message does. (Views are keyed by session, so scroll
  // and paging state start fresh for each one.)
  const loaded = client.sessionsLoaded
  useEffect(() => {
    if (!loaded) return
    return client.open(target, false)
  }, [client, target, loaded])

  // Mark the latest reply as seen while it is on screen.
  const completion = session?.activity.state === 'finished' ? session.activity.completionId : null
  useEffect(() => {
    if (!completion) return
    const mark = () => document.visibilityState === 'visible' && client.seen(target, completion)
    mark()
    document.addEventListener('visibilitychange', mark)
    return () => document.removeEventListener('visibilitychange', mark)
  }, [client, target, completion])

  // Session files: listed over HTTP, refreshed when the agent publishes one or a
  // message attaches some.
  const access = useMemo(() => client.files(target), [client, target])
  const changes =
    journal?.entries.reduce(
      (count, entry) =>
        count + (entry.kind === 'file' ? 1 : entry.kind === 'queued' ? entry.prompt.filter(linkedFile).length : 0),
      0,
    ) ?? 0
  const files = useSessionFiles(access, client.status === 'live', changes)
  const [panel, setPanel] = useState(false)
  const [viewing, setViewing] = useState<string | null>(null)
  /** A header action that failed, shown until dismissed. */
  const showError = useShowError()

  const actions: ConversationActions = useMemo(
    () => ({
      readOnly: false,
      answer: async (request, optionId) => {
        const result = await client.request({ type: 'permission', ...target, request, optionId })
        if (!result.ok) throw new Error(result.message ?? 'The answer was not accepted.')
      },
      unqueue: async turn => {
        const result = await client.request({ type: 'unqueue', ...target, turn })
        if (!result.ok) throw new Error(result.message ?? 'The message already started.')
      },
    }),
    [client, target],
  )
  const fileContext = useMemo(() => ({ access, state: files, open: setViewing }), [access, files, setViewing])
  if (!session)
    return (
      <section className="conversation">
        <div className="empty">
          {client.sessionsLoaded ? <p>This session no longer exists.</p> : <LoaderCircle className="spin" size={18} />}
        </div>
      </section>
    )

  const link = conversation?.link ?? 'starting'
  const state = presence(session)
  const running = view?.running !== null && view?.running !== undefined
  const turns = (view?.turns ?? []).filter(turn => turn.status !== 'queued' && turn.status !== 'removed')
  const shown = turns.slice(-limit)
  const starting = link === 'starting' || info?.state === 'starting'
  const stopped = link === 'stopped' || info?.state === 'exited' || info?.state === 'failed'
  const usage = info?.usage
  const activeConv = session.conversation
    ? session.conversations.find(c => c.id === session.conversation && c.tool === session.tool)
    : null
  const moved = activeConv?.movedTo ?? null
  const pending = session.runningRevision !== null && session.runningRevision !== session.config.revision
  return (
    <ConversationContext.Provider value={actions}>
      <FilesContext.Provider value={fileContext}>
        <section className="conversation">
          <header className="conversation-header">
            <button className="icon-button back" aria-label="Back to the list" onClick={onBack}>
              <ArrowLeft size={18} />
            </button>
            <Avatar id={session.id} name={session.name} tool={session.tool} session={session} size={32} />
            <div className="conversation-title">
              <div className="conversation-heading">
                <h1>{session.name}</h1>
                <PendingPromptsBadge
                  count={session.pendingPrompts ?? 0}
                  shortcut={todoShortcut.keys}
                  onClick={() => setTodoOpen(true)}
                />
              </div>
              <p>
                <span className={`presence-label ${state}`}>{presenceLabel[state]}</span>
                {' · '}
                {harnessLabel(session.tool)} on <MachineLink targetId={session.targetId}>{session.target}</MachineLink>{' '}
                · <code title={session.rootDir}>{session.rootDir}</code>
              </p>
            </div>
            {(files.files.length > 0 || panel) && (
              <button
                className="icon-button files-button"
                aria-label={`Files (${files.files.length})`}
                aria-pressed={panel}
                title="Files"
                onClick={() => setPanel(!panel)}
              >
                <Files size={17} />
                <span>{files.files.length}</span>
              </button>
            )}
            <Settings target={target} info={info} />
            <SessionMenu
              session={session}
              label={`Actions for ${session.name}`}
              actions={{
                terminal: () => connector.connect(session),
                newConversation: terminal
                  ? undefined
                  : {
                      disabled: link !== 'live' || running || info?.state !== 'ready',
                      onSelect: () => {
                        void client
                          .call({ type: 'new-conversation', ...target })
                          .catch(error => showError('Could not start a new conversation', error))
                      },
                    },
                conversations: () => open({ kind: 'conversations', ...target }),
                todo: () => setTodoOpen(true),
                todoShortcut: todoShortcut.keys,
                edit: () => open({ kind: 'settings', ...target }),
                fork: () => open({ kind: 'fork', ...target }),
                schedule: () => open({ kind: 'schedule', scheduleId: null, session: target }),
                stop: () => open({ kind: 'stop', ...target }),
                remove: () => open({ kind: 'delete', ...target }),
              }}
            />
          </header>
          <div className="transcript" ref={scroller} onScroll={onScroll}>
            <div className="transcript-inner">
              {view?.truncated && (
                <p className="transcript-note">Earlier steps of this chat are no longer kept here.</p>
              )}
              {turns.length > limit && (
                <button className="button small more" onClick={() => setLimit(limit + page)}>
                  Show earlier messages
                </button>
              )}
              {!turns.length && journal && !starting && (
                <div className="transcript-empty">
                  <Avatar id={session.id} name={session.name} tool={session.tool} size={44} />
                  <h2>{session.name}</h2>
                  <p>
                    {harnessLabel(session.tool)} in <code>{session.rootDir}</code>. Ask it anything about this project.
                  </p>
                </div>
              )}
              {shown.map(turn => (
                <Turn
                  key={turn.id}
                  turn={turn}
                  sessionId={session.id}
                  sessionName={session.name}
                  sessionTool={session.tool}
                />
              ))}
              {pending && !stopped && (
                <div className="status-card">
                  <NotebookPen size={18} />
                  <div>
                    <strong>Changes apply at the next start.</strong>
                    <p>
                      The coding tool runs with the session’s earlier settings. The conversation continues either way.
                    </p>
                  </div>
                  <button
                    className="button small"
                    onClick={() => {
                      client.call({ type: 'stop', ...target }).then(
                        () => client.restart(target),
                        error => showError('Could not restart the session', error),
                      )
                    }}
                  >
                    Restart now
                  </button>
                </div>
              )}
              {moved ? (
                <div className="status-card">
                  <History size={18} />
                  <div>
                    <strong>This conversation continues in {moved.name}.</strong>
                    <p>It was resumed there. Choose another conversation to continue here.</p>
                  </div>
                  <button className="button small" onClick={() => open({ kind: 'conversations', ...target })}>
                    Choose a conversation
                  </button>
                </div>
              ) : terminal && info?.activity.state === 'waiting' ? (
                <div className="status-card">
                  <SquareTerminal size={18} />
                  <div>
                    <strong>
                      {info.activity.blockedKind
                        ? `${activityLabel(info.activity)} in Terminal.`
                        : 'The coding tool needs your input in Terminal.'}
                    </strong>
                    {info.activity.detail && <p>{info.activity.detail}</p>}
                  </div>
                  <button className="button small" onClick={() => connector.connect(session)}>
                    Open Terminal
                  </button>
                </div>
              ) : link === 'unavailable' ? (
                <div className="status-card error">
                  <CircleAlert size={18} />
                  <div>
                    <strong>The chat could not open.</strong>
                    <p>{conversation?.message ?? 'Check Software on the machine’s page in Machines.'}</p>
                  </div>
                  <button className="button small" onClick={() => client.restart(target)}>
                    Try again
                  </button>
                </div>
              ) : stopped ? (
                <div className={`status-card ${info?.error ? 'error' : ''}`}>
                  {info?.error ? <CircleAlert size={18} /> : <Square size={16} />}
                  <div>
                    <strong>{info?.error ? 'The coding tool stopped.' : `${session.name} is not running.`}</strong>
                    <p>{info?.error ?? 'Start it here, or send a message to start it in chat.'}</p>
                  </div>
                  <div className="status-actions">
                    <button className="button small" onClick={() => connector.connect(session)}>
                      <SquareTerminal size={14} /> Open in Terminal
                    </button>
                    <button className="button small primary" onClick={() => client.restart(target)}>
                      <Play size={14} /> Start in chat
                    </button>
                  </div>
                </div>
              ) : starting ? (
                <p className="transcript-status">
                  <LoaderCircle size={14} className="spin" />
                  {journal ? 'Starting the coding tool…' : 'Opening the conversation…'}
                </p>
              ) : null}
            </div>
          </div>
          {behind && (
            <button className="jump" onClick={jumpToLatest}>
              <ArrowDown size={14} /> Latest
            </button>
          )}
          <footer className="conversation-footer">
            {view && view.queue.length > 0 && (
              <ul className="queue" aria-label="Queued messages">
                {info?.nativeTerminal && (
                  <li className="hint">
                    {info.nativeTerminal.delivery === 'manual'
                      ? 'Messages are held. Choose Deliver now in Terminal to send the next one.'
                      : 'Queued until the agent is idle and the terminal draft is clear.'}
                  </li>
                )}
                {view.queue.map(turn => (
                  <li key={turn.id}>
                    <span>
                      {turn.prompt
                        .map(block => {
                          if (block.type === 'text') return block.text
                          const file = linkedFile(block)
                          if (file) return `[${file.name}]`
                          return block.type === 'image' ? '[image]' : '[file]'
                        })
                        .join(' ')
                        .slice(0, 140)}
                    </span>
                    <button
                      className="icon-button"
                      aria-label="Remove queued message"
                      onClick={() =>
                        void actions
                          .unqueue(turn.id)
                          .catch(error => showError('Could not remove the queued message', error))
                      }
                    >
                      <Trash2 size={13} />
                    </button>
                  </li>
                ))}
              </ul>
            )}
            <Composer
              draftKey={`session:${key}`}
              placeholder={`Message ${session.name}`}
              onUpload={file => client.upload(target, file)}
              commands={(info?.commands ?? []).map(command => ({ value: command.name, label: command.description }))}
              running={running}
              disabled={link === 'unavailable' ? 'This chat is unavailable.' : null}
              inserted={insertedPrompt}
              onSend={async (text, files, key) => {
                pin()
                await client.prompt(target, text, files, key)
              }}
              onStop={terminal ? undefined : () => void client.request({ type: 'cancel', ...target })}
            />
            {usage && usage.size > 0 && (
              <p className="usage">
                {Math.round((usage.used / usage.size) * 100)}% of {Math.round(usage.size / 1000)}k context
                {usage.cost &&
                  usage.cost.amount > 0 &&
                  ` · ${usage.cost.currency === 'USD' ? '$' : ''}${usage.cost.amount.toFixed(2)}${usage.cost.currency === 'USD' ? '' : ` ${usage.cost.currency}`}`}
              </p>
            )}
          </footer>
        </section>
        {connector.connection && (
          <ConnectDialog
            target={{ name: session.target }}
            connection={connector.connection}
            onChoose={connector.choose}
            onBack={connector.back}
            onClose={connector.close}
          />
        )}
        {panel && <FilesPanel access={access} state={files} onOpen={setViewing} onClose={() => setPanel(false)} />}
        {viewing && <FileViewer selected={viewing} access={access} state={files} close={() => setViewing(null)} />}
        {todoOpen && (
          <SessionTodoDialog
            targetId={target.targetId}
            sessionId={target.sessionId}
            sessionName={`${session.name} · ${session.target}`}
            typeInEnabled={link !== 'unavailable'}
            typeInDisabledReason="This chat is unavailable"
            onTypeIn={text => {
              setInsertedPrompt(prev => ({ id: (prev?.id ?? 0) + 1, text }))
              setTodoOpen(false)
            }}
            onClose={() => setTodoOpen(false)}
          />
        )}
      </FilesContext.Provider>
    </ConversationContext.Provider>
  )
}
