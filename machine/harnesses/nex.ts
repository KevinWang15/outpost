// Nex: one JSONL file per session in ~/.config/nex/sessions/<id>.jsonl, with
// the working directory on its first line. Nex names a session itself when it
// starts and offers no hooks, so a terminal learns its conversation from the
// session file the running process holds open. Chat uses `nex acp`.
import { createHash } from 'node:crypto'
import { existsSync, lstatSync, mkdirSync, readdirSync, readFileSync, readlinkSync, symlinkSync } from 'node:fs'
import { basename, dirname, join, relative, sep } from 'node:path'
import type { SessionRecord } from '../../shared/model'
import type { Provider } from '../../shared/providers'
import { machineExecutable, statePath, writeFile } from '../state'
import { glob, isRecord, lines, strings, timestamp } from '../stores'
import { Harness, historyMessage, type Launch, type NativeConversation, type ProviderLaunch } from './harness'

function ensureSymlink(target: string, linkPath: string) {
  try {
    lstatSync(linkPath)
    return
  } catch {
    /* Does not exist yet. */
  }
  try {
    const isDir = lstatSync(target).isDirectory()
    symlinkSync(target, linkPath, process.platform === 'win32' && isDir ? 'junction' : undefined)
  } catch {
    /* Best-effort mirror of non-essential entries. */
  }
}

/** Build a content-hashed overlay HOME for Nex whose `.config/nex/config.json`
 * points at the 3rd-party provider (referencing `${OUTPOST_PROVIDER_API_KEY}` so
 * no token is written to disk) while symlinking `.config/nex/sessions` and other
 * home entries back to the real store. */
export function prepareNexProviderHome(realHome: string, provider: Provider, model: string | null): string {
  const realNexDir = join(realHome, '.config', 'nex')
  const realConfigPath = join(realNexDir, 'config.json')
  let base: Record<string, unknown> = {}
  if (existsSync(realConfigPath)) {
    try {
      const parsed = JSON.parse(readFileSync(realConfigPath, 'utf8'))
      if (isRecord(parsed)) base = parsed
    } catch {
      /* Ignore unreadable user config; build minimal provider config. */
    }
  }
  const existingProvider = isRecord(base.provider) ? { ...base.provider } : {}
  const nextProvider: Record<string, unknown> = {
    ...existingProvider,
    base_url: provider.baseUrl,
    api_key: '${OUTPOST_PROVIDER_API_KEY}',
  }
  if (model) nextProvider.model = model
  else delete nextProvider.model
  const content = JSON.stringify({ ...base, provider: nextProvider }, null, 2) + '\n'
  const hash = createHash('sha256').update(content).digest('hex').slice(0, 16)
  const overlay = statePath('providers', 'nex', hash)
  const overlayConfigDir = join(overlay, '.config')
  const overlayNexDir = join(overlayConfigDir, 'nex')
  mkdirSync(overlayNexDir, { recursive: true, mode: 0o700 })
  const overlayConfigPath = join(overlayNexDir, 'config.json')
  if (!existsSync(overlayConfigPath) || readFileSync(overlayConfigPath, 'utf8') !== content)
    writeFile(overlayConfigPath, content, 0o600)

  // Keep sessions in the real store so history scanning and openConversation work seamlessly.
  const realSessions = join(realNexDir, 'sessions')
  mkdirSync(realSessions, { recursive: true })
  ensureSymlink(realSessions, join(overlayNexDir, 'sessions'))
  for (const dir of [
    [realNexDir, overlayNexDir, 'config.json'],
    [join(realHome, '.config'), overlayConfigDir, 'nex'],
    [realHome, overlay, '.config'],
  ] as const) {
    const [src, dst, skip] = dir
    if (!existsSync(src)) continue
    try {
      for (const entry of readdirSync(src)) {
        if (entry === skip) continue
        ensureSymlink(join(src, entry), join(dst, entry))
      }
    } catch {
      /* Ignore unreadable directories. */
    }
  }
  return overlay
}

const sessions = (home: string) => join(home, '.config', 'nex', 'sessions')
const sessionFile = /^([0-9a-f]{8})\.jsonl$/
/** User messages Nex writes for itself are marked synthetic; steering is the user's own. */
const steering = /^\[steer\]\n/

type NexMessage = Record<string, unknown> & { id?: unknown; role?: unknown; content?: unknown }

/** The user's or the assistant's words in a message, or null for tool traffic and Nex's own input. */
function spoken(message: NexMessage): { role: 'user' | 'assistant'; text: string } | null {
  if (message.tool_result !== undefined || typeof message.content !== 'string' || !message.content.trim()) return null
  if (message.role === 'assistant') return { role: 'assistant', text: message.content }
  if (message.role !== 'user') return null
  if (message.synthetic !== true) return { role: 'user', text: message.content }
  return steering.test(message.content) ? { role: 'user', text: message.content.replace(steering, '') } : null
}

export class Nex extends Harness {
  readonly id = 'nex' as const

  private conversation(path: string, home: string): NativeConversation {
    let header: Record<string, unknown> | null = null
    for (const { record } of lines(path)) {
      header = record
      break
    }
    if (header?.type !== 'session') throw new Error('Invalid Nex session file')
    return {
      id: basename(path, '.jsonl'),
      root: typeof header.cwd === 'string' ? header.cwd : '',
      created: timestamp(header.time),
      updated: null,
      history: [path],
      storage: this.storage(home),
      format: '',
    }
  }

  transcript(session: SessionRecord, conversation: string) {
    if (!this.validId(conversation)) return null
    for (const path of glob(sessions(this.storeOf(session)), `${conversation}.jsonl`)) return path
    return null
  }

  *historyPaths(home: string) {
    for (const path of glob(sessions(home), '*.jsonl')) if (sessionFile.test(basename(path))) yield path
  }

  historySession(path: string, home: string) {
    const parts = relative(sessions(home), path).split(sep)
    if (parts.length !== 1 || !sessionFile.test(parts[0])) throw new Error('Invalid Nex history path')
    return this.conversation(path, home)
  }

  *historyMessages(record: Record<string, unknown>) {
    const at = timestamp(record.time)
    if (record.type === 'compact' && isRecord(record.summary)) {
      const text = [...strings(record.summary.content)].join('\n')
      if (text.trim()) yield historyMessage('assistant', text, at, null, 'summary', record.summary.id)
      return
    }
    if (record.type !== 'message' || !isRecord(record.msg)) return
    const message = record.msg as NexMessage
    if (isRecord(message.tool_result)) {
      const text = [...strings(message.tool_result.content)].join('\n')
      if (text.trim()) yield historyMessage('tool', text, at, null, 'tool_result', message.id)
      return
    }
    const words = spoken(message)
    if (words) yield historyMessage(words.role, words.text, at, null, 'message', message.id)
  }

  /** A turn ends with an assistant message that calls no tool. Nex continues one
   * that is empty or ends with a colon, so that is not the end yet. */
  endsTurn(record: Record<string, unknown>) {
    if (record.type !== 'message' || !isRecord(record.msg)) return false
    const message = record.msg as NexMessage
    const text = typeof message.content === 'string' ? message.content.trim() : ''
    return (
      message.role === 'assistant' &&
      !(Array.isArray(message.tool_calls) && message.tool_calls.length) &&
      text !== '' &&
      !text.endsWith(':')
    )
  }

  /** The conversation as Nex shows it now: clears, compactions and undos applied. */
  *messages(home: string, conversation: string) {
    const path = this.validId(conversation) ? [...glob(sessions(home), `${conversation}.jsonl`)][0] : undefined
    if (!path) return
    let view: NexMessage[] = []
    let summary: NexMessage | null = null
    for (const { record } of lines(path)) {
      if (!record) continue
      if (record.type === 'clear') view = []
      else if (record.type === 'message' && isRecord(record.msg)) view.push(record.msg as NexMessage)
      else if (record.type === 'compact' && isRecord(record.summary)) {
        // The summary stands for what came before its tail.
        summary = record.summary as NexMessage
        const from = view.findIndex(message => message.id === record.tail_from)
        view = [summary, ...(record.tail_from && from >= 0 ? view.slice(from) : [])]
      } else if (record.type === 'undo') {
        const at = view.findIndex(message => message.id === record.anchor_id)
        if (at >= 0) view = view.slice(0, at)
      }
    }
    for (const message of view) {
      const words = spoken(message)
      if (words) yield words
      else if (message === summary && typeof message.content === 'string' && message.content.trim())
        yield { role: 'assistant' as const, text: message.content }
    }
  }

  /** Nex creates its session file when it starts, and removes one left empty. */
  async create() {
    return null
  }

  /** The conversation a running Nex holds open: its session file in this store. */
  openConversation(pid: number, session: SessionRecord) {
    const directory = sessions(this.storeOf(session))
    const visit = (process: number, depth: number): string | null => {
      let descriptors: string[]
      try {
        descriptors = readdirSync(`/proc/${process}/fd`)
      } catch {
        return null
      }
      for (const descriptor of descriptors) {
        let target: string
        try {
          target = readlinkSync(`/proc/${process}/fd/${descriptor}`)
        } catch {
          continue
        }
        const match = sessionFile.exec(basename(target))
        if (match && dirname(target) === directory) return match[1]
      }
      if (depth >= 2) return null
      let children: string[] = []
      try {
        children = readdirSync(`/proc/${process}/task`).flatMap(task => {
          try {
            return readFileSync(`/proc/${process}/task/${task}/children`, 'utf8').split(' ').filter(Boolean)
          } catch {
            return []
          }
        })
      } catch {
        /* Gone. */
      }
      for (const child of children) {
        const found = visit(Number(child), depth + 1)
        if (found) return found
      }
      return null
    }
    return visit(pid, 0)
  }

  async mcp() {
    return []
  }
  async hooks() {
    return []
  }
  settings() {
    return []
  }

  override async provider(launch: Launch, provider: Provider): Promise<ProviderLaunch> {
    const model = launch.session.config.model?.trim() || provider.model?.trim() || null
    const overlayHome = prepareNexProviderHome(this.storeOf(launch.session), provider, model)
    return {
      env: {
        HOME: overlayHome,
        OUTPOST_PROVIDER_API_KEY: provider.apiKey,
      },
    }
  }
  /** Nex reports its state (OSC 7501) to a terminal that asks for it this way. */
  terminalEnvironment(launch: Launch) {
    return { HC_TERMINAL_ID: `outpost-${launch.session.id}` }
  }
  /** A session Nex discarded because nothing was said in it starts afresh. */
  resume(session: SessionRecord, conversation: string) {
    return this.transcript(session, conversation) ? ['-r', conversation] : []
  }
  chatResumable(session: SessionRecord, conversation: string) {
    return this.transcript(session, conversation) !== null
  }
  chat(executable: string) {
    // A small transport reopens conversations with session/resume and replays them,
    // since Nex's own load replays after it has answered.
    return { command: [machineExecutable(), 'agent', 'nex', executable], env: {} }
  }

  override isInteractiveInvocation(args: readonly string[]) {
    if (!super.isInteractiveInvocation(args) || args.some(arg => arg === '-v' || arg === '-version')) return false
    if (['acp', 'ls', 'update'].includes(args[0] ?? '')) return false
    // A message argument runs one prompt and exits (print mode).
    for (let index = 0; index < args.length; index++) {
      const arg = args[index]
      if (arg === '-p' || arg === '--profile') index++
      else if ((arg === '-r' || arg === '--resume') && /^[0-9a-f]{8}$/.test(args[index + 1] ?? '')) index++
      else if (!arg.startsWith('-')) return false
    }
    return true
  }
}
