import { useEffect, useLayoutEffect, useRef, useState, type FormEvent } from 'react'
import {
  ArrowLeft,
  ArrowUpRight,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  ChevronUp,
  Folder,
  LoaderCircle,
  MessagesSquare,
  Search,
  SearchX,
} from 'lucide-react'
import { harnesses, harnessLabel, type HarnessId } from '../../shared/harnesses'
import { api } from '../api'
import type { HistoryMode } from '../types/generated/HistoryMode'
import type { HistoryRole } from '../types/generated/HistoryRole'
import type { HistorySort } from '../types/generated/HistorySort'
import { Link } from '../ui/Link'
import { ToolIcon } from '../ui/ToolIcon'
import { chatHref } from './labels'
import { useWorkspaceHistory } from './useHistory'
import '../styles/history.scss'

interface Turn {
  cursor: string
  role: HistoryRole
  timestamp: string | null
  text: string
  sourceTruncated: boolean
}
interface Hit extends Turn {
  machine: { id: string; name: string }
  tool: HarnessId
  title: string
  cwd: string
  sessionId: string
  outpostSessionId?: string
  nativeSessionId: string
  snippetOffset: number
  matchingMessages: number
  matchType: 'text' | 'semantic' | 'both'
  similarity?: number
}
interface SearchPage {
  results: Hit[]
  nextOffset: number | null
  semanticStatus: string
  partial: boolean
}
interface ContextPage {
  messages: (Turn & { truncated: boolean; totalChars: number })[]
  beforeCursor: string | null
  afterCursor: string | null
}
interface MessagePage {
  text: string
  nextOffset: number | null
  totalChars: number
}
interface Filters {
  mode: HistoryMode
  role?: HistoryRole
  machine?: string
  tool?: HarnessId
  sort: HistorySort
}
interface Query extends Filters {
  query: string
}

const modes: Record<HistoryMode, [string, string]> = {
  mixed: ['Mixed', 'Combine exact words and related ideas, even across languages.'],
  keyword: ['Keyword', 'Find every search term anywhere in the same message.'],
  substring: ['Exact phrase', 'Find a continuous phrase, including punctuation and spaces.'],
  semantic: ['Semantic', 'Search by meaning using the local embedding model.'],
}
const roles = { user: 'User', assistant: 'Assistant', tool: 'Tool output' }
const matchLabels = { text: 'Text match', semantic: 'Semantic match', both: 'Text + semantic' }
const pageSize = 10

// Each page owns its request. A new query, cursor or unmount cancels the old
// request and a late response can never appear under another session's title.
function useHistoryRead<T>(path: string, body: object | null) {
  const [reply, setReply] = useState<{ body: object; data?: T; error?: string }>()
  useEffect(() => {
    if (!body) return
    const controller = new AbortController()
    const { signal } = controller
    // Let synchronous cleanup cancel a superseded request before starting an expensive search.
    queueMicrotask(() => {
      if (signal.aborted) return
      api<T>(`/history/${path}`, 'POST', body, signal).then(
        data => {
          if (!signal.aborted) setReply({ body, data })
        },
        (error: Error) => {
          if (!signal.aborted) setReply({ body, error: error.message })
        },
      )
    })
    return () => controller.abort()
  }, [body, path])
  return reply?.body === body ? reply : undefined
}

function Time({ value }: { value: string | null }) {
  if (!value) return null
  const date = new Date(value)
  return (
    <time dateTime={value} title={date.toLocaleString()}>
      {date.toLocaleString(undefined, {
        month: 'short',
        day: 'numeric',
        hour: '2-digit',
        minute: '2-digit',
      })}
    </time>
  )
}

function matchPattern({ query, mode }: Query) {
  const terms = mode === 'keyword' || mode === 'mixed' ? query.split(/\s+/) : [query]
  const literals = [...new Set(terms)].filter(Boolean).sort((a, b) => b.length - a.length)
  return new RegExp('(' + literals.map(s => s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|') + ')', 'iu')
}

function Highlight({ text, pattern, preview }: { text: string; pattern: RegExp; preview?: boolean }) {
  if (preview) {
    text = text.replace(/\s+/g, ' ').trim()
    const start = Math.max(0, text.search(pattern) - 35)
    text = (start ? '…' : '') + text.slice(start, start + 220)
  }
  return text.split(pattern).map((part, i) => (i % 2 ? <mark key={i}>{part}</mark> : part))
}

function Loading({ children }: { children: string }) {
  return (
    <div className="history-loading" role="status">
      <LoaderCircle className="spin" size={16} />
      {children}
    </div>
  )
}

function Message({ turn, hit, pattern }: { turn: ContextPage['messages'][number]; hit?: Hit; pattern: RegExp }) {
  const [request, setRequest] = useState<{ cursor: string; offset: number; limit: number } | null>(null)
  const reply = useHistoryRead<MessagePage>('message', request)
  const element = useRef<HTMLElement>(null)
  // Context starts at character zero. A matching tool output may be hundreds
  // of pages long, so start at the search snippet when its prefix was cut off.
  const snippet =
    hit &&
    ((turn.truncated && (hit.snippetOffset > 0 || hit.text.length > turn.text.length)) ||
      (hit.matchType === 'semantic' && hit.snippetOffset > 0))
      ? hit
      : null
  const page = reply?.data
  const text = page?.text ?? snippet?.text ?? turn.text
  const offset = page && request ? request.offset : (snippet?.snippetOffset ?? 0)
  const total = page?.totalChars ?? turn.totalChars
  const end = offset + Array.from(text).length
  const next = page ? page.nextOffset : end < total ? end : null
  const loading = Boolean(request && !reply)

  useLayoutEffect(() => {
    const article = element.current
    if (!article || (!page && !hit)) return
    const mark = !page && article.querySelector('mark')
    if (mark) mark.scrollIntoView({ block: 'center' })
    else article.scrollIntoView({ block: 'start' })
  }, [page, hit])

  function read(offset: number, limit = 3000) {
    setRequest({ cursor: turn.cursor, offset, limit })
  }

  return (
    <article ref={element} className={hit ? 'history-turn is-match' : 'history-turn'}>
      <header>
        <strong>{roles[turn.role]}</strong>
        {hit && <span className="history-match-tag">{matchLabels[hit.matchType]}</span>}
        <Time value={turn.timestamp} />
      </header>
      {(turn.truncated || snippet) && (
        <div className="history-pager">
          <button
            className="link"
            disabled={loading || offset === 0}
            onClick={() => read(Math.max(0, offset - 3000), Math.min(offset, 3000))}
          >
            <ChevronLeft size={13} />
            Previous part
          </button>
          <span>{loading ? 'Loading…' : `${offset + 1}–${end} of ${total.toLocaleString()}`}</span>
          <button className="link" disabled={loading || next === null} onClick={() => next !== null && read(next)}>
            Next part
            <ChevronRight size={13} />
          </button>
        </div>
      )}
      {reply?.error && (
        <p className="error" role="alert">
          {reply.error}
        </p>
      )}
      <div className="history-text" data-role={turn.role} dir="auto">
        <Highlight text={text} pattern={pattern} />
      </div>
      {turn.sourceTruncated && (
        <small className="muted">Reading past the indexed text requires the machine to be online.</small>
      )}
    </article>
  )
}

function Conversation({
  hit,
  pattern,
  onBack,
  onClose,
  onMatches,
}: {
  hit: Hit
  pattern: RegExp
  onBack: () => void
  onClose: () => void
  onMatches?: () => void
}) {
  const [request, setRequest] = useState({ cursor: hit.cursor, direction: 'around' })
  const reply = useHistoryRead<ContextPage>('context', request)
  const page = reply?.data
  const earlier = page?.beforeCursor
  const later = page?.afterCursor
  return (
    <section className="history-context" aria-label="Conversation context">
      <header>
        <button className="link history-back" onClick={onBack}>
          <ArrowLeft size={14} />
          Results
        </button>
        <div className="history-line">
          <ToolIcon tool={hit.tool} />
          <h3 title={hit.title}>{hit.title || hit.nativeSessionId}</h3>
          {hit.outpostSessionId && (
            <Link className="link" href={chatHref(hit.machine.id, hit.outpostSessionId)} onClick={onClose}>
              Open in Chat
              <ArrowUpRight size={14} />
            </Link>
          )}
        </div>
        <div className="history-line history-meta">
          <span>
            {harnessLabel(hit.tool)} · {hit.machine.name}
          </span>
          {hit.cwd && (
            <span title={hit.cwd}>
              <Folder size={12} /> {hit.cwd}
            </span>
          )}
        </div>
        <div className="history-line history-meta">
          <code title={hit.nativeSessionId}>{hit.nativeSessionId}</code>
          {request.direction !== 'around' ? (
            <button className="link" onClick={() => setRequest({ cursor: hit.cursor, direction: 'around' })}>
              Back to match
            </button>
          ) : (
            onMatches &&
            hit.matchingMessages > 1 && (
              <button className="link" onClick={onMatches}>
                View {hit.matchingMessages} matches
                <ChevronRight size={13} />
              </button>
            )
          )}
        </div>
      </header>
      {!reply && <Loading>Loading context…</Loading>}
      {reply?.error && (
        <div className="history-notice" role="alert">
          {reply.error}{' '}
          <button className="link" onClick={() => setRequest({ ...request })}>
            Retry
          </button>
        </div>
      )}
      {page && (
        <div className="history-turns">
          {earlier && (
            <button className="link" onClick={() => setRequest({ cursor: earlier, direction: 'before' })}>
              <ChevronUp size={14} />
              Earlier messages
            </button>
          )}
          {page.messages.map(turn => (
            <Message
              key={turn.cursor}
              turn={turn}
              hit={turn.cursor === hit.cursor ? hit : undefined}
              pattern={pattern}
            />
          ))}
          {later && (
            <button className="link" onClick={() => setRequest({ cursor: later, direction: 'after' })}>
              Later messages
              <ChevronDown size={14} />
            </button>
          )}
        </div>
      )}
    </section>
  )
}

function Results({ query, onClose }: { query: Query; onClose: () => void }) {
  const [scope, setScope] = useState<Hit>()
  const [selected, setSelected] = useState<number | null>(null)
  const [compact, setCompact] = useState(() => window.matchMedia('(max-width: 740px)').matches)
  useEffect(() => {
    const media = window.matchMedia('(max-width: 740px)')
    const resize = () => setCompact(media.matches)
    media.addEventListener('change', resize)
    return () => media.removeEventListener('change', resize)
  }, [])
  const [request, setRequest] = useState(() => ({ ...query, limit: pageSize, offset: 0 }))
  const { offset } = request
  const reply = useHistoryRead<SearchPage>('search', request)
  const page = reply?.data
  const hit = page?.results[selected ?? 0]
  const pattern = matchPattern(query)

  function load(offset: number, session?: Hit) {
    setScope(session)
    setSelected(null)
    setRequest({
      ...query,
      limit: pageSize,
      offset,
      ...(session && {
        machine: session.machine.id,
        sessionId: session.outpostSessionId ?? session.sessionId,
        groupBy: 'message',
      }),
    })
  }

  const status = page?.semanticStatus
  const method =
    status === 'used'
      ? query.mode === 'mixed'
        ? 'Text + semantic'
        : 'Semantic'
      : status === 'unavailable' || status === 'pending'
        ? 'Text only · Semantic search unavailable'
        : status === 'literal_query'
          ? 'Text only · Identifier'
          : modes[query.mode][0]

  return (
    <div className="history-results">
      <div className="history-summary" role="status">
        {scope && (
          <button className="link" onClick={() => load(0)}>
            <ArrowLeft size={14} />
            All sessions
          </button>
        )}
        {page && (
          <>
            <span>{method}</span>
            {page.partial && <span className="warning">Index incomplete</span>}
          </>
        )}
      </div>
      {!reply ? (
        <Loading>Searching history…</Loading>
      ) : reply.error ? (
        <div className="history-notice" role="alert">
          {reply.error}{' '}
          <button className="link" onClick={() => setRequest({ ...request })}>
            Retry
          </button>
        </div>
      ) : page && !hit ? (
        <div className="history-empty">
          <SearchX size={28} />
          <h3>No matches found</h3>
          <p>Try fewer words or broaden the filters.</p>
          {offset > 0 && (
            <button className="link" onClick={() => load(0, scope)}>
              First page
            </button>
          )}
        </div>
      ) : (
        page &&
        hit && (
          <div className="history-split" data-detail={selected !== null}>
            <section className="history-matches" aria-label="Search results">
              <div className="history-hit-list">
                {page.results.map((item, i) => (
                  <button
                    key={item.cursor}
                    aria-pressed={hit === item && (!compact || selected !== null)}
                    onClick={() => setSelected(i)}
                  >
                    <span className="history-line">
                      <ToolIcon tool={item.tool} size={14} />
                      <strong title={item.title}>{item.title || item.nativeSessionId}</strong>
                      <Time value={item.timestamp} />
                    </span>
                    <span className="history-preview" dir="auto">
                      <Highlight text={item.text} pattern={pattern} preview />
                    </span>
                    <span className="history-line history-meta">
                      <span>
                        {item.machine.name} · {roles[item.role]}
                      </span>
                      {item.similarity !== undefined && (
                        <span title="Cosine similarity to your query">
                          {matchLabels[item.matchType]} · {item.similarity.toFixed(3)}
                        </span>
                      )}
                    </span>
                  </button>
                ))}
              </div>
              <div className="history-pager">
                <button
                  className="icon-button"
                  disabled={!offset}
                  aria-label="Previous results"
                  onClick={() => load(Math.max(0, offset - pageSize), scope)}
                >
                  <ChevronLeft size={16} />
                </button>
                <span>
                  {offset || page.nextOffset !== null
                    ? `${offset + 1}–${offset + page.results.length} · ${scope ? 'Messages' : 'Sessions'}`
                    : `${page.results.length} ${scope ? 'message' : 'session'}${page.results.length === 1 ? '' : 's'}`}
                </span>
                <button
                  className="icon-button"
                  disabled={page.nextOffset === null}
                  aria-label="Next results"
                  onClick={() => page.nextOffset !== null && load(page.nextOffset, scope)}
                >
                  <ChevronRight size={16} />
                </button>
              </div>
            </section>
            {(!compact || selected !== null) && (
              <Conversation
                key={hit.cursor}
                hit={hit}
                pattern={pattern}
                onBack={() => setSelected(null)}
                onClose={onClose}
                onMatches={scope ? undefined : () => load(0, hit)}
              />
            )}
          </div>
        )
      )}
    </div>
  )
}

export default function HistorySearch({ onClose }: { onClose: () => void }) {
  const { status } = useWorkspaceHistory()
  const [text, setText] = useState('')
  const [filters, setFilters] = useState<Filters>({ mode: 'mixed', sort: 'relevance' })
  const [submitted, setSubmitted] = useState<{ id: number; query: Query }>()
  const input = useRef<HTMLInputElement>(null)
  useEffect(() => {
    const frame = requestAnimationFrame(() => input.current?.focus())
    return () => cancelAnimationFrame(frame)
  }, [])

  function search(options: Filters) {
    if (!text.trim()) return
    const query = options.mode === 'substring' ? text : text.trim()
    setSubmitted({ id: (submitted?.id ?? 0) + 1, query: { ...options, query } })
  }
  function submit(event: FormEvent) {
    event.preventDefault()
    search(filters)
  }
  function filter(key: keyof Filters, value: string) {
    const next = { ...filters, [key]: value || undefined }
    setFilters(next)
    if (submitted) search(next)
  }

  return (
    <>
      <form className="history-form" role="search" onSubmit={submit}>
        <div className="history-input">
          <Search size={18} />
          <input
            ref={input}
            type="search"
            aria-label="Search history"
            autoComplete="off"
            maxLength={1024}
            placeholder="Search conversations and tool output"
            value={text}
            onChange={e => {
              setText(e.target.value)
              if (!e.target.value.trim()) setSubmitted(undefined)
            }}
          />
          <button className="button primary" disabled={!text.trim()}>
            Search
          </button>
        </div>
        <div className="history-filters">
          <select
            aria-label="Search mode"
            title={modes[filters.mode][1]}
            value={filters.mode}
            onChange={e => filter('mode', e.target.value)}
          >
            {Object.entries(modes).map(([value, [label]]) => (
              <option key={value} value={value}>
                {label}
              </option>
            ))}
          </select>
          <select aria-label="Machine" value={filters.machine ?? ''} onChange={e => filter('machine', e.target.value)}>
            <option value="">All machines</option>
            {status?.machines.map(m => (
              <option key={m.id} value={m.id}>
                {m.name}
              </option>
            ))}
          </select>
          <select aria-label="Agent" value={filters.tool ?? ''} onChange={e => filter('tool', e.target.value)}>
            <option value="">All agents</option>
            {harnesses.map(h => (
              <option key={h.id} value={h.id}>
                {h.label}
              </option>
            ))}
          </select>
          <select aria-label="Role" value={filters.role ?? ''} onChange={e => filter('role', e.target.value)}>
            <option value="">All roles</option>
            {Object.entries(roles).map(([value, label]) => (
              <option key={value} value={value}>
                {label}
              </option>
            ))}
          </select>
          <select aria-label="Sort results" value={filters.sort} onChange={e => filter('sort', e.target.value)}>
            <option value="relevance">Relevance</option>
            <option value="newest">Newest first</option>
            <option value="oldest">Oldest first</option>
          </select>
        </div>
      </form>
      {submitted ? (
        <Results key={submitted.id} query={submitted.query} onClose={onClose} />
      ) : (
        <div className="history-empty">
          <MessagesSquare size={30} />
          <h3>Find a past conversation</h3>
          <p>{modes[filters.mode][1]}</p>
        </div>
      )}
    </>
  )
}
