// Pi and omp (a fork of Pi) share a session format: one JSONL file per session in
// <agent dir>/sessions/<cwd>/<time>_<id>.jsonl, with a `session` header (omp puts a
// title line before it), then entries whose `message` carries user, assistant and
// tool-result messages. A small extension Outpost loads into either reports the
// conversation the terminal's tool is in; Pi's also adds Outpost's MCP servers.
import { randomUUID } from 'node:crypto'
import { mkdirSync, readFileSync } from 'node:fs'
import { basename, dirname, join, relative, sep } from 'node:path'
import type { SessionRecord } from '../../shared/model'
import type { Provider, ProviderApi } from '../../shared/providers'
import { machineExecutable, statePath, writeFile } from '../state'
import { glob, isRecord, lines, newest, timestamp } from '../stores'
import {
  Harness,
  historyMessage,
  pluginMcpCommand,
  type Launch,
  type McpServer,
  type NativeConversation,
  type ProviderLaunch,
} from './harness'

/** Entry types and roles that carry the conversation. */
const finished = new Set(['stop', 'length', 'error', 'aborted'])

/** Text blocks only: images, thinking and tool calls are not words. */
const textOf = (content: unknown) =>
  typeof content === 'string'
    ? content
    : Array.isArray(content)
      ? content
          .flatMap(block =>
            isRecord(block) && block.type === 'text' && typeof block.text === 'string' ? [block.text] : [],
          )
          .join('\n')
      : ''

/** The user's or the assistant's words in an entry, a tool's result, or a compaction summary. */
function spoken(record: Record<string, unknown>) {
  if (record.type === 'compaction' && typeof record.summary === 'string')
    return { role: 'assistant' as const, text: record.summary, kind: 'summary' as const }
  if (record.type !== 'message' || !isRecord(record.message)) return null
  const message = record.message
  if (message.role === 'user' && message.synthetic !== true)
    return { role: 'user' as const, text: textOf(message.content), kind: 'message' as const }
  if (message.role === 'assistant')
    return { role: 'assistant' as const, text: textOf(message.content), kind: 'message' as const }
  if (message.role === 'toolResult')
    return { role: 'tool' as const, text: textOf(message.content), kind: 'tool_result' as const }
  return null
}

/** The extension Outpost loads into Pi and omp. It reads its settings from the
 * environment a launch sets, so one file serves every session. */
const extension = `// Outpost's extension for Pi and omp (installed by Outpost machine service).
import { spawnSync } from 'node:child_process'

export default function outpost(pi) {
  const parse = name => {
    try {
      return JSON.parse(process.env[name] || 'null')
    } catch {
      return null
    }
  }
  // Pi: Outpost's MCP server and the session's own.
  const servers = parse('OUTPOST_PI_MCP')
  if (servers && typeof pi.registerMcpServer === 'function')
    for (const [name, config] of Object.entries(servers)) pi.registerMcpServer(name, config)
  // Pi and omp: optional 3rd-party provider selected for this session.
  const provider = parse('OUTPOST_PI_PROVIDER')
  if (provider && typeof pi.registerProvider === 'function') {
    const apiKey = process.env.OUTPOST_PROVIDER_API_KEY || ''
    if (provider.model) {
      pi.registerProvider('outpost', {
        baseUrl: provider.baseUrl,
        apiKey,
        api: provider.api,
        models: [
          {
            id: provider.model,
            name: provider.model,
            reasoning: true,
            input: ['text', 'image'],
            cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
            contextWindow: 200000,
            maxTokens: 16384,
          },
        ],
      })
    }
    if (provider.builtin) pi.registerProvider(provider.builtin, { baseUrl: provider.baseUrl, apiKey })
  }
  // A terminal: tell Outpost which conversation the tool is in.
  const hook = parse('OUTPOST_PI_HOOK')
  const report = (ctx, source) => {
    const id = ctx && ctx.sessionManager && ctx.sessionManager.getSessionId && ctx.sessionManager.getSessionId()
    if (!Array.isArray(hook) || typeof id !== 'string') return
    spawnSync(hook[0], hook.slice(1), {
      input: JSON.stringify({ session_id: id, hook_event_name: 'SessionStart', source }),
      stdio: ['pipe', 'ignore', 'ignore'],
      timeout: 3000,
    })
  }
  pi.on('session_start', (event, ctx) => report(ctx, (event && event.reason) || 'startup'))
  pi.on('session_switch', (event, ctx) => report(ctx, (event && event.reason) || 'switch'))
}
`

/** The installed extension's path, written when its content changed. */
export function piExtension() {
  const path = statePath('integrations', 'pi', 'outpost.js')
  try {
    if (readFileSync(path, 'utf8') === extension) return path
  } catch {
    /* Missing. */
  }
  mkdirSync(dirname(path), { recursive: true, mode: 0o700 })
  writeFile(path, extension, 0o600)
  return path
}

/** A server as the `mcpServers` entry Pi and omp read. */
const mcpEntry = (server: McpServer) =>
  'url' in server
    ? { type: 'http', url: server.url, headers: server.headers }
    : { type: 'stdio', command: server.command, args: server.args, env: server.env }

/** Pi's MCP servers: Outpost's tools are few and used often, so the model sees
 * them as its own tools rather than only through codemode. */
export const piServers = (servers: McpServer[]) =>
  Object.fromEntries(
    servers.map(server => [
      server.name,
      server.name === 'outpost' ? { ...mcpEntry(server), exposure: 'direct' } : mcpEntry(server),
    ]),
  )

abstract class PiFamily extends Harness {
  private conversation(path: string, home: string): NativeConversation {
    let header: Record<string, unknown> | null = null
    let index = 0
    for (const { record } of lines(path)) {
      if (record?.type === 'session') header = record
      if (header || ++index >= 2) break
    }
    if (!header || !this.validId(header.id)) throw new Error('Invalid session file')
    return {
      id: header.id,
      root: typeof header.cwd === 'string' ? header.cwd : '',
      created: timestamp(header.timestamp),
      updated: null,
      history: [path],
      storage: this.storage(home),
      format: String(header.version ?? ''),
      forkedFrom:
        typeof header.parentSession === 'string' ? basename(header.parentSession, '.jsonl').split('_').at(-1) : null,
    }
  }

  transcript(session: SessionRecord, conversation: string) {
    if (!this.validId(conversation)) return null
    return newest(glob(this.storeOf(session), `sessions/*/*_${conversation}.jsonl`))
  }

  *historyPaths(home: string) {
    yield* glob(home, 'sessions/*/*.jsonl')
  }

  historySession(path: string, home: string) {
    const parts = relative(home, path).split(sep)
    if (parts.length !== 3 || parts[0] !== 'sessions' || !parts[2].endsWith('.jsonl'))
      throw new Error('Invalid session history path')
    return this.conversation(path, home)
  }

  *historyMessages(record: Record<string, unknown>) {
    const words = spoken(record)
    if (words?.text.trim())
      yield historyMessage(words.role, words.text, timestamp(record.timestamp), null, words.kind, record.id)
  }

  /** An answer that calls no tool and stopped for good ends the turn. */
  endsTurn(record: Record<string, unknown>) {
    if (record.type !== 'message' || !isRecord(record.message) || record.message.role !== 'assistant') return false
    const { content, stopReason } = record.message
    const calls = Array.isArray(content) && content.some(block => isRecord(block) && block.type === 'toolCall')
    return !calls && finished.has(String(stopReason))
  }

  async hooks(_launch: Launch): Promise<string[]> {
    return []
  }
  settings({ session, provider }: Launch) {
    const options: string[] = []
    const instructions = session.config.instructions?.trim()
    if (instructions) options.push('--append-system-prompt', instructions)
    const model = session.config.model?.trim()
    if (model && !provider) options.push('--model', model)
    return options
  }

  override async provider(launch: Launch, provider: Provider): Promise<ProviderLaunch> {
    const map: Record<ProviderApi, { api: string; builtin: string }> = {
      anthropic: { api: 'anthropic-messages', builtin: 'anthropic' },
      'openai-completions': { api: 'openai-completions', builtin: 'openai' },
      'openai-responses': { api: 'openai-responses', builtin: 'openai' },
      gemini: { api: 'google-generative-ai', builtin: 'google' },
    }
    const { api, builtin } = map[provider.api]
    const model = launch.session.config.model?.trim() || provider.model?.trim() || null
    const args = model
      ? this.id === 'pi'
        ? ['--provider', 'outpost', '--model', model]
        : ['--model', `outpost/${model}`]
      : []
    return {
      env: {
        OUTPOST_PROVIDER_API_KEY: provider.apiKey,
        OUTPOST_PI_PROVIDER: JSON.stringify({
          baseUrl: provider.baseUrl,
          api,
          builtin,
          ...(model ? { model } : {}),
        }),
      },
      ...(args.length ? { args } : {}),
    }
  }
}

export class Pi extends PiFamily {
  readonly id = 'pi' as const

  /** Pi takes the ID of a new session (`--session-id`). */
  async create() {
    return randomUUID()
  }
  /** Outpost's extension adds the MCP servers and reports conversation moves. */
  async mcp() {
    return ['-e', piExtension()]
  }
  terminalEnvironment(launch: Launch) {
    return {
      OUTPOST_PI_MCP: JSON.stringify(piServers([launch.outpost, ...launch.servers])),
      OUTPOST_PI_HOOK: JSON.stringify(launch.hook),
    }
  }
  /** `--session-id` opens the session, or starts it when Pi never wrote it. */
  resume(_session: SessionRecord, conversation: string) {
    return ['--session-id', conversation]
  }
  chat(executable: string) {
    // Pi has no ACP server: Outpost's bridge drives Pi's RPC mode.
    return { command: [machineExecutable(), 'agent', 'pi', executable], env: {} }
  }

  override isInteractiveInvocation(args: readonly string[]) {
    if (!super.isInteractiveInvocation(args)) return false
    return !args.some(arg =>
      ['-p', '--print', '--mode', 'mcp', 'install', 'remove', 'update', 'list', 'config'].includes(arg),
    )
  }
}

export class Omp extends PiFamily {
  readonly id = 'omp' as const

  /** omp names a new session itself; its extension reports it when the session starts. */
  async create() {
    return null
  }
  /** A per-session plugin carries Outpost's MCP server and the session's own. */
  async mcp(launch: Launch) {
    const root = statePath('integrations', 'omp', launch.session.id)
    mkdirSync(root, { recursive: true, mode: 0o700 })
    writeFile(
      join(root, 'plugin.json'),
      JSON.stringify({ $schema: 'https://agent-plugins.org/schemas/1.0.0/plugin.schema.json', name: 'outpost' }) + '\n',
      0o600,
    )
    // A plugin's stdio server runs a command in the plugin itself (./name).
    const servers = [launch.outpost, ...launch.servers].map((server, index) => {
      if ('url' in server) return [server.name, mcpEntry(server)]
      const entry = pluginMcpCommand(root, `server-${index}`, server)
      return [server.name, { type: 'stdio', ...entry, env: server.env }]
    })
    writeFile(
      join(root, 'mcp.json'),
      JSON.stringify({
        $schema: 'https://agent-plugins.org/schemas/1.0.0/mcp.schema.json',
        mcpServers: Object.fromEntries(servers),
      }) + '\n',
      0o600,
    )
    return ['--plugin-dir', root]
  }
  override async hooks() {
    return ['-e', piExtension()]
  }
  terminalEnvironment(launch: Launch) {
    return { OUTPOST_PI_HOOK: JSON.stringify(launch.hook) }
  }
  override settings(launch: Launch) {
    // omp leaves a session in the home directory for a scratch one unless told not to.
    return [...super.settings(launch), '--allow-home']
  }
  /** omp writes a session once it has an answer; one it never wrote starts afresh. */
  resume(session: SessionRecord, conversation: string) {
    return this.transcript(session, conversation) ? ['--resume', conversation] : []
  }
  chatResumable(session: SessionRecord, conversation: string) {
    return this.transcript(session, conversation) !== null
  }
  chat(executable: string, launch?: Launch) {
    return {
      command: launch?.provider ? [executable, '--mode', 'acp', '-e', piExtension()] : [executable, 'acp'],
      env: {},
    }
  }

  override isInteractiveInvocation(args: readonly string[]) {
    if (!super.isInteractiveInvocation(args)) return false
    if (['acp', 'config', 'plugin', 'update', 'install'].includes(args[0] ?? '')) return false
    return !args.some(arg => ['-p', '--print', '--mode'].includes(arg))
  }
}
