import { useEffect, useState } from 'react'
import { Activity, ChevronRight, LoaderCircle, Plus, Webhook as WebhookIcon } from 'lucide-react'
import type { LogView, Webhook } from '../../shared/logs'
import { api } from '../api'
import { useAuth } from '../auth/useAuth'
import { useLocation } from '../router'
import { SidebarBody } from '../ui/AppSidebar'
import { getCachedLogs, setCachedLogs } from '../workspace/cache'
import { Link } from '../ui/Link'
import ActivityLog from './ActivityLog'
import WebhookDialog from './WebhookDialog'
import '../styles/logs.scss'

/** The account's activity log, in the log viewer, and its webhooks. */
export default function LogsPage() {
  const { user } = useAuth()
  const accountKey = user?.id ?? 'local'
  const cached = getCachedLogs(accountKey)
  const [view, setView] = useState<LogView | null>(cached?.view ?? null)
  const [webhooks, setWebhooks] = useState<Webhook[] | null>(cached?.webhooks ?? null)
  const [error, setError] = useState('')
  const { search, hash } = useLocation()
  const query = new URLSearchParams(search)
  const showWebhooks = query.get('tab') === 'webhooks'
  query.delete('tab')
  const activityHref = '/logs' + (query.size ? '?' + query : '') + hash
  query.set('tab', 'webhooks')
  const webhooksHref = '/logs?' + query + hash
  const [editing, setEditing] = useState<Webhook | 'new' | null>(null)

  useEffect(() => {
    document.title = (showWebhooks ? 'Webhooks' : 'Activity log') + ' · Outpost'
  }, [showWebhooks])

  useEffect(() => {
    const controller = new AbortController()
    Promise.all([
      api<LogView>('/logs', 'GET', undefined, controller.signal),
      api<Webhook[]>('/webhooks', 'GET', undefined, controller.signal),
    ]).then(
      ([logView, list]) => {
        setCachedLogs(accountKey, { view: logView, webhooks: list })
        setView(logView)
        setWebhooks(list)
      },
      problem => !controller.signal.aborted && setError((problem as Error).message),
    )
    return () => controller.abort()
  }, [accountKey])

  return (
    <>
      <SidebarBody>
        <nav className="logs-nav" aria-label="Logs and webhooks">
          <Link href={activityHref} className="sidebar-link" aria-current={showWebhooks ? undefined : 'page'}>
            <Activity size={16} />
            Activity log
          </Link>
          <Link href={webhooksHref} className="sidebar-link" aria-current={showWebhooks ? 'page' : undefined}>
            <WebhookIcon size={16} />
            Webhooks
          </Link>
        </nav>
      </SidebarBody>
      <main className="content logs-content">
        <header className="page-header">
          <div className="page-title">
            <div>
              <h1>{showWebhooks ? 'Webhooks' : 'Activity log'}</h1>
              <p>
                {showWebhooks
                  ? 'Send matching events to your HTTP endpoints.'
                  : 'Events from your machines, sessions, and coding tools.'}
              </p>
            </div>
          </div>
          {showWebhooks && webhooks && webhooks.length > 0 && (
            <button className="button primary" onClick={() => setEditing('new')}>
              <Plus size={15} />
              New webhook
            </button>
          )}
        </header>
        {error ? (
          <p className="banner error" role="alert">
            {error}
          </p>
        ) : showWebhooks && webhooks ? (
          <WebhookList webhooks={webhooks} onEdit={setEditing} />
        ) : !showWebhooks && view ? (
          <ActivityLog key={view.channel} view={view} search={search} />
        ) : (
          <div className="empty page-empty">
            <LoaderCircle className="spin" size={20} aria-label="Loading" />
          </div>
        )}
      </main>
      {editing && (
        <WebhookDialog
          webhook={editing === 'new' ? null : editing}
          onClose={() => setEditing(null)}
          onSaved={saved => {
            setWebhooks(list => {
              const rest = (list ?? []).filter(item => item.id !== saved.id)
              const next =
                editing === 'new' ? [...rest, saved] : (list ?? []).map(item => (item.id === saved.id ? saved : item))
              if (view) setCachedLogs(accountKey, { view, webhooks: next })
              return next
            })
            setEditing(null)
          }}
          onDeleted={id => {
            setWebhooks(list => {
              const next = (list ?? []).filter(item => item.id !== id)
              if (view) setCachedLogs(accountKey, { view, webhooks: next })
              return next
            })
            setEditing(null)
          }}
        />
      )}
    </>
  )
}

function WebhookList({ webhooks, onEdit }: { webhooks: Webhook[]; onEdit: (hook: Webhook | 'new') => void }) {
  if (!webhooks.length)
    return (
      <div className="webhook-empty">
        <span className="webhook-mark">
          <WebhookIcon size={21} />
        </span>
        <h2>No webhooks yet</h2>
        <p>Choose an endpoint and the events it should receive.</p>
        <button className="button primary" onClick={() => onEdit('new')}>
          <Plus size={15} />
          New webhook
        </button>
      </div>
    )
  return (
    <ul className="webhook-list" aria-label="Webhook endpoints">
      {webhooks.map(hook => {
        const status = !hook.enabled
          ? 'Paused'
          : hook.lastDelivery && !hook.lastDelivery.ok
            ? 'Last delivery failed'
            : 'Enabled'
        return (
          <li key={hook.id}>
            <button onClick={() => onEdit(hook)}>
              <span className="webhook-mark">
                <WebhookIcon size={18} />
              </span>
              <span className="webhook-identity">
                <strong>{hook.name}</strong>
                <small>{new URL(hook.url).host}</small>
              </span>
              <span className="webhook-status" data-state={status}>
                {status}
              </span>
              <ChevronRight size={15} aria-hidden="true" />
            </button>
          </li>
        )
      })}
    </ul>
  )
}
