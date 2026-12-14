import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { ChevronDown, ChevronRight, Filter, LoaderCircle, Pause, Radio } from 'lucide-react'
import type { LogEvent } from '../types/generated/LogEvent'
import type { LogPage } from '../types/generated/LogPage'
import { useWorkspace } from '../workspace/useWorkspace'
import LogFiltersBar from './LogFiltersBar'
import { fieldPairs, filterParams, groupFields, navigateToFilters, readFilters } from './filters'

const PAGE_LIMIT = 150
const MAX_VISIBLE_ROWS = 2000

const levelLabel: Record<string, string> = {
  info: 'INFO',
  warning: 'WARN',
  error: 'ERROR',
}

function formatTime(iso: string): string {
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) return iso
  return date.toLocaleTimeString([], {
    hour12: false,
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
  })
}

function formatFullTime(iso: string): string {
  const date = new Date(iso)
  if (Number.isNaN(date.getTime())) return iso
  return date.toLocaleString()
}

function eventFields(event: LogEvent): [string, string][] {
  const entries: [string, string][] = [['type', event.type]]
  if (event.machine) entries.push(['machine', event.machine.name])
  if (event.session) entries.push(['session', event.session.name])
  for (const [key, value] of Object.entries(event.details ?? {})) {
    if (value !== null && value !== undefined) {
      entries.push([key, String(value)])
    }
  }
  return entries
}

export default function ActivityLog({ search }: { search: string }) {
  const { api, client } = useWorkspace()
  const filters = useMemo(() => readFilters(search), [search])
  const queryString = useMemo(() => filterParams(filters).toString(), [filters])

  const [events, setEvents] = useState<LogEvent[]>([])
  const [hasMore, setHasMore] = useState(false)
  const [loadedQuery, setLoadedQuery] = useState<string | null>(null)
  const [loadingMore, setLoadingMore] = useState(false)
  const [errorState, setErrorState] = useState<{ query: string; message: string } | null>(null)
  const [following, setFollowing] = useState(true)
  const [selectedId, setSelectedId] = useState<string | null>(null)
  const listRef = useRef<HTMLDivElement>(null)
  const loading = loadedQuery !== queryString
  const error = errorState?.query === queryString ? errorState.message : ''

  // Fetch initial page whenever filter criteria change.
  useEffect(() => {
    const controller = new AbortController()
    const qs = new URLSearchParams(queryString)
    qs.set('limit', String(PAGE_LIMIT))
    api<LogPage>(`/logs/events?${qs.toString()}`, 'GET', undefined, controller.signal).then(
      page => {
        if (controller.signal.aborted) return
        setEvents(page.events)
        setHasMore(page.hasMore)
        setErrorState(null)
        setLoadedQuery(queryString)
      },
      problem => {
        if (controller.signal.aborted) return
        setErrorState({ query: queryString, message: (problem as Error).message })
        setLoadedQuery(queryString)
      },
    )
    return () => controller.abort()
  }, [api, queryString])

  // Subscribe to live filtered SSE stream while following is enabled.
  useEffect(() => {
    if (!following) return
    const streamUrl = queryString ? `/api/logs/stream?${queryString}` : '/api/logs/stream'
    const source = new EventSource(client.url(streamUrl))
    const onLog = (ev: MessageEvent) => {
      try {
        const parsed = JSON.parse(ev.data) as LogEvent
        setEvents(prev => {
          if (prev.some(item => item.id === parsed.id)) return prev
          const next = [parsed, ...prev]
          return next.length > MAX_VISIBLE_ROWS ? next.slice(0, MAX_VISIBLE_ROWS) : next
        })
      } catch {
        // Ignore malformed frame.
      }
    }
    source.addEventListener('log', onLog)
    return () => {
      source.removeEventListener('log', onLog)
      source.close()
    }
  }, [client, following, queryString])

  const loadOlder = useCallback(async () => {
    const oldest = events.at(-1)?.seq
    if (!oldest || loadingMore) return
    setLoadingMore(true)
    try {
      const qs = new URLSearchParams(queryString)
      qs.set('limit', String(PAGE_LIMIT))
      qs.set('beforeSeq', String(oldest))
      const page = await api<LogPage>(`/logs/events?${qs.toString()}`, 'GET')
      setEvents(prev => {
        const seen = new Set(prev.map(item => item.id))
        const added = page.events.filter(item => !seen.has(item.id))
        return [...prev, ...added]
      })
      setHasMore(page.hasMore)
    } catch (problem) {
      setErrorState({ query: queryString, message: (problem as Error).message })
    } finally {
      setLoadingMore(false)
    }
  }, [api, events, loadingMore, queryString])

  const addFieldFilter = useCallback(
    (key: string, value: string) => {
      const pairs = fieldPairs(filters.fields)
      if (!pairs.some(([k, v]) => k === key && v === value)) {
        navigateToFilters({ ...filters, fields: groupFields([...pairs, [key, value]]) })
      }
    },
    [filters],
  )

  const recordCountText = `${events.length}${hasMore ? '+' : ''} ${events.length === 1 && !hasMore ? 'record' : 'records'}`

  return (
    <div className="log-console">
      <LogFiltersBar filters={filters} />
      <div className="log-toolbar">
        <span className="log-status" role="status">
          {loading ? 'Loading…' : recordCountText}
        </span>
        <button
          type="button"
          className="log-follow-toggle"
          data-active={following}
          aria-pressed={following}
          aria-label="Follow new entries"
          onClick={() => setFollowing(f => !f)}
        >
          {following ? <Radio size={13} /> : <Pause size={13} />}
          <span>{following ? 'Following live' : 'Paused'}</span>
        </button>
      </div>
      {error && (
        <p className="banner error log-inline-error" role="alert">
          {error}
        </p>
      )}
      <div ref={listRef} className="log-stream" role="region" aria-label="Activity log">
        {loading && events.length === 0 ? (
          <div className="log-empty">
            <LoaderCircle className="spin" size={18} aria-label="Loading" />
          </div>
        ) : events.length === 0 ? (
          <div className="log-empty">No matching activity events.</div>
        ) : (
          <>
            <ul className="log-rows">
              {events.map(event => {
                const expanded = selectedId === event.id
                const fields = expanded ? eventFields(event) : []
                return (
                  <li key={event.id} className="log-row-item" data-level={event.level} data-expanded={expanded}>
                    <button
                      type="button"
                      className="log-row"
                      aria-expanded={expanded}
                      onClick={() => setSelectedId(id => (id === event.id ? null : event.id))}
                    >
                      <span className="log-chevron" aria-hidden="true">
                        {expanded ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
                      </span>
                      <time className="log-time" dateTime={event.time} title={formatFullTime(event.time)}>
                        {formatTime(event.time)}
                      </time>
                      <span className="log-level" data-level={event.level}>
                        {levelLabel[event.level] ?? event.level.toUpperCase()}
                      </span>
                      <span className="log-kind">{event.kind}</span>
                      <span className="log-source">{event.machine?.name ?? 'Outpost'}</span>
                      <span className="log-message">{event.message}</span>
                    </button>
                    {expanded && (
                      <div className="log-detail">
                        <div className="log-detail-meta">
                          <span>{formatFullTime(event.time)}</span>
                          <span className="log-detail-id">{event.id}</span>
                        </div>
                        <dl className="log-detail-fields">
                          {fields.map(([key, value]) => (
                            <div key={`${key}:${value}`} className="log-detail-field">
                              <dt>{key}</dt>
                              <dd>
                                <span>{value}</span>
                                <button
                                  type="button"
                                  className="log-detail-filter"
                                  title={`Filter by ${key} = ${value}`}
                                  aria-label={`Filter by ${key} = ${value}`}
                                  onClick={() => addFieldFilter(key, value)}
                                >
                                  <Filter size={12} />
                                </button>
                              </dd>
                            </div>
                          ))}
                        </dl>
                      </div>
                    )}
                  </li>
                )
              })}
            </ul>
            {hasMore && (
              <div className="log-load-more">
                <button type="button" className="button" disabled={loadingMore} onClick={() => void loadOlder()}>
                  {loadingMore ? 'Loading…' : 'Load older events'}
                </button>
              </div>
            )}
          </>
        )}
      </div>
    </div>
  )
}
