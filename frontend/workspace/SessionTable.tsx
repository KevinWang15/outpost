import { useState } from 'react'
import { KeyRound, LoaderCircle, MessagesSquare, Plus, RefreshCw, Search, SquareTerminal } from 'lucide-react'
import { compareSessionsByRecency, sessionLastActivityAt, type Session } from '../../shared/model'
import { harnessLabel } from '../../shared/harnesses'
import { effectiveProviderModel, type ProviderChoice } from '../../shared/providers'
import { Link } from '../ui/Link'
import { ToolIcon } from '../ui/ToolIcon'
import ActivityBadge from './ActivityBadge'
import { placeLabel, relativeTime } from './labels'
import { SessionMenu, type SessionActions } from './SessionMenu'
import { PendingPromptsBadge } from './SessionTodo'

export default function SessionTable({
  sessions,
  providers = null,
  error,
  refreshing,
  onRefresh,
  remoteTerminal,
  controls,
}: {
  sessions: Session[] | null
  providers?: readonly ProviderChoice[] | null
  error: string
  refreshing: boolean
  onRefresh: () => void
  remoteTerminal?: (session: Session) => void
  controls?: {
    canCreate: boolean
    checking: string[]
    onCreate: () => void
    /** The row's main action; the menu offers the other place. */
    primary: (session: Session) => { kind: 'chat'; href: string } | { kind: 'terminal'; connect: () => void }
    actionsFor: (session: Session) => SessionActions
    onRestart: (session: Session) => void
    onConversations: (session: Session) => void
    onCheck: (session: Session) => void
  }
}) {
  const [filter, setFilter] = useState('')
  const providerById = new Map((providers ?? []).map(provider => [provider.id, provider]))
  const visible = [...(sessions ?? [])].sort(compareSessionsByRecency).filter(session => {
    const provider = session.config.provider ? providerById.get(session.config.provider) : undefined
    const model = effectiveProviderModel(provider, session.config.model)
    return `${session.name} ${session.rootDir} ${harnessLabel(session.tool)} ${provider?.name ?? ''} ${model ?? ''}`
      .toLowerCase()
      .includes(filter.trim().toLowerCase())
  })
  return (
    <section className="card sessions">
      <header className="card-header">
        <h2>Sessions {sessions && <span className="count">{sessions.length}</span>}</h2>
        <div className="card-tools">
          {(sessions?.length ?? 0) > 4 && (
            <label className="filter">
              <Search size={14} aria-hidden="true" />
              <input
                aria-label="Filter sessions"
                placeholder="Filter"
                value={filter}
                onChange={event => setFilter(event.target.value)}
              />
            </label>
          )}
          <button
            className="icon-button"
            aria-label="Refresh sessions"
            title="Refresh"
            disabled={refreshing}
            onClick={onRefresh}
          >
            <RefreshCw size={15} className={refreshing ? 'spin' : ''} />
          </button>
        </div>
      </header>
      {sessions === null ? (
        <div className="empty">
          <LoaderCircle className="spin" size={18} />
          <p>Reading sessions from the machine…</p>
        </div>
      ) : error ? (
        <div className="empty">
          <p className="error" role="alert">
            {error}
          </p>
          <button className="button" onClick={onRefresh}>
            Try again
          </button>
        </div>
      ) : !sessions.length ? (
        <div className="empty">
          <SquareTerminal size={28} strokeWidth={1.5} />
          <h3>No sessions yet</h3>
          <p>A session runs a coding tool on this machine and keeps running when you disconnect.</p>
          {controls && (
            <button className="button primary" disabled={!controls.canCreate} onClick={controls.onCreate}>
              <Plus size={15} />
              New session
            </button>
          )}
        </div>
      ) : (
        <div className={controls ? 'table' : 'table read-only'} role="table" aria-label="Sessions">
          <div className="table-row table-head" role="row">
            <span role="columnheader">Session</span>
            <span role="columnheader">Activity</span>
            <span role="columnheader">Agent interface</span>
            <span role="columnheader">Last activity</span>
            {controls && <span role="columnheader" />}
          </div>
          {visible.map(session => {
            const main = controls?.primary(session)
            const actions = controls?.actionsFor(session)
            const pending = session.runningRevision !== null && session.runningRevision !== session.config.revision
            const activeConv = session.conversation
              ? session.conversations.find(c => c.id === session.conversation && c.tool === session.tool)
              : null
            const moved = activeConv?.movedTo ?? null
            const provider = session.config.provider ? providerById.get(session.config.provider) : undefined
            const effectiveModel = effectiveProviderModel(provider, session.config.model)
            const providerLabel = session.config.provider
              ? [provider?.name ?? 'Custom provider', effectiveModel].filter(Boolean).join(' · ')
              : (session.config.model?.trim() ?? '')
            return (
              <div className="table-row" role="row" key={session.id}>
                <div className="session-name" role="cell">
                  <div>
                    <strong>{session.name}</strong>
                    <span className="chip">
                      <ToolIcon tool={session.tool} size={11} />
                      {harnessLabel(session.tool)}
                    </span>
                    {providerLabel && (
                      <span className="chip provider-chip" title={providerLabel}>
                        {session.config.provider && <KeyRound size={11} />}
                        <span>{providerLabel}</span>
                      </span>
                    )}
                    {remoteTerminal && session.driver === 'terminal' && (
                      <button className="button small" onClick={() => remoteTerminal(session)}>
                        <SquareTerminal size={14} />
                        Open terminal
                      </button>
                    )}
                    {actions && <PendingPromptsBadge count={session.pendingPrompts ?? 0} onClick={actions.todo} />}
                  </div>
                  <code title={session.rootDir}>{session.rootDir}</code>
                  {pending && controls && (
                    <span className="session-pending">
                      Changes apply at the next start
                      <button className="button small" onClick={() => controls.onRestart(session)}>
                        Restart now
                      </button>
                    </span>
                  )}
                  {moved && controls && (
                    <span className="session-pending">
                      Its conversation continues in {moved.name}
                      <button className="button small" onClick={() => controls.onConversations(session)}>
                        Choose another
                      </button>
                    </span>
                  )}
                </div>
                <span role="cell">
                  <ActivityBadge
                    session={session}
                    checking={controls?.checking.includes(session.id) ?? false}
                    onCheck={controls?.onCheck}
                  />
                </span>
                <span role="cell" className={`status ${session.driver ?? ''} ${session.status}`}>
                  <i />
                  {placeLabel(session)}
                </span>
                <span
                  role="cell"
                  className="muted"
                  title={(() => {
                    const ts = sessionLastActivityAt(session)
                    return ts ? new Date(ts).toLocaleString() : undefined
                  })()}
                >
                  {relativeTime(sessionLastActivityAt(session))}
                </span>
                {main && actions && (
                  <div className="row-actions" role="cell">
                    {main.kind === 'chat' ? (
                      <Link className="button small" href={main.href}>
                        <MessagesSquare size={14} />
                        Open in chat
                      </Link>
                    ) : (
                      <button className="button primary small" onClick={main.connect}>
                        Connect
                      </button>
                    )}
                    <SessionMenu session={session} label={`More actions for ${session.name}`} actions={actions} />
                  </div>
                )}
              </div>
            )
          })}
          {!visible.length && <p className="empty-row">No sessions match “{filter}”.</p>}
        </div>
      )}
    </section>
  )
}
