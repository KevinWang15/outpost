import { isAbsolute } from 'node:path'
// Codex: rollout files, its thread index, launch-scoped MCP and trusted hooks.
import { existsSync, lstatSync, realpathSync, statSync } from 'node:fs'
import { join, relative, sep } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import type { SessionRecord } from '../../shared/model'
import type { Provider } from '../../shared/providers'
import { terminalService } from '../../shared/terminalService'
import { machineExecutable } from '../state'
import { withRpc } from '../rpc'
import { glob, isRecord, lines, strings, timestamp } from '../stores'
import {
  Harness,
  historyMessage,
  hookCommand,
  type Launch,
  type McpServer,
  type McpStdioServer,
  type NativeConversation,
  type ProviderLaunch,
} from './harness'

/** The small JSON-shaped subset of TOML that Codex's -c overrides take. */
export function toml(value: unknown): string {
  if (typeof value === 'string') return JSON.stringify(value)
  if (typeof value === 'boolean' || typeof value === 'number') return String(value)
  if (Array.isArray(value)) return `[${value.map(toml).join(',')}]`
  if (isRecord(value))
    return `{${Object.entries(value)
      .map(([key, item]) => `${JSON.stringify(key)}=${toml(item)}`)
      .join(',')}}`
  throw new Error('Unsupported Codex configuration value')
}

/** Context Codex adds as a user message (its environment, AGENTS.md, goals): every part
 * of it records a provenance other than the user. */
function injected(payload: Record<string, unknown>) {
  const metadata = payload.internal_chat_message_metadata_passthrough
  const parts =
    isRecord(metadata) && Array.isArray(metadata.content_item_metadata) ? metadata.content_item_metadata : []
  return (
    parts.length > 0 &&
    parts.every(part => isRecord(part) && isRecord(part.provenance) && part.provenance.type !== 'user')
  )
}

export class Codex extends Harness {
  readonly id = 'codex' as const

  terminalEnvironment() {
    // Desktop displays Codex's direct PNG previews. Advertise that transport
    // even if the server was launched from a different terminal application.
    return { TERM_PROGRAM: 'Outpost', KITTY_WINDOW_ID: '0' }
  }

  private meta(path: string) {
    for (const { record } of lines(path)) {
      const payload = record?.type === 'session_meta' ? record.payload : null
      return isRecord(payload) && this.validId(payload.id) ? payload : null
    }
    return null
  }

  private conversation(path: string, home: string, meta: Record<string, unknown>): NativeConversation {
    const id = meta.id as string
    let updated: string | null = null
    try {
      updated = timestamp(statSync(path).mtimeMs)
    } catch {
      /* Removed meanwhile. */
    }
    return {
      id,
      root: typeof meta.cwd === 'string' ? meta.cwd : '',
      created: timestamp(meta.timestamp),
      updated,
      history: [path],
      storage: this.storage(home),
      format: '',
      forkedFrom: this.validId(meta.forked_from_id) ? meta.forked_from_id : null,
    }
  }

  /** The rollout Codex's own thread index selects; reverts leave obsolete
   * segments behind, so filenames and modification times are never used. */
  transcript(session: SessionRecord, conversation: string) {
    const home = this.storeOf(session)
    const database = join(home, 'state_5.sqlite')
    if (!existsSync(database) || lstatSync(database).isSymbolicLink()) return null
    let row: { rollout_path?: unknown } | undefined
    const connection = new DatabaseSync(database, { readOnly: true, timeout: 100 })
    try {
      row = connection.prepare('SELECT rollout_path FROM threads WHERE id = ?').get(conversation) as typeof row
    } finally {
      connection.close()
    }
    const path = row?.rollout_path
    if (typeof path !== 'string' || !isAbsolute(path)) return null
    try {
      if (lstatSync(path).isSymbolicLink() || !realpathSync(path).startsWith(realpathSync(home) + sep)) return null
    } catch {
      return null // A new thread can run before its rollout exists.
    }
    return path
  }

  *historyPaths(home: string) {
    for (const folder of ['sessions', 'archived_sessions']) yield* glob(home, `${folder}/**/rollout-*.jsonl`)
  }

  historySession(path: string, home: string) {
    const parts = relative(home, path).split(sep)
    if (parts.length < 2 || !['sessions', 'archived_sessions'].includes(parts[0]))
      throw new Error('Invalid Codex history path')
    const meta = this.meta(path)
    if (!meta) throw new Error('Invalid Codex history metadata')
    return this.conversation(path, home, meta)
  }

  *historyMessages(record: Record<string, unknown>) {
    const payload = record.payload
    const at = timestamp(record.timestamp)
    if (record.type === 'response_item' && isRecord(payload)) {
      if (
        payload.type === 'message' &&
        (payload.role === 'assistant' || (payload.role === 'user' && !injected(payload)))
      )
        yield historyMessage(
          payload.role,
          [...strings(payload.content)].join('\n'),
          at,
          payload.turn_id,
          'message',
          payload.id,
        )
      else if (payload.type === 'function_call_output' || payload.type === 'custom_tool_call_output')
        yield historyMessage(
          'tool',
          [...strings(payload.output)].join('\n'),
          at,
          payload.call_id,
          'tool_result',
          payload.id,
        )
    } else if (record.type === 'compacted' && isRecord(payload))
      yield historyMessage('assistant', [...strings(payload.message)].join('\n'), at, null, 'summary')
  }

  /** Codex records a completed task after its last message. */
  endsTurn(record: Record<string, unknown>) {
    return record.type === 'event_msg' && isRecord(record.payload) && record.payload.type === 'task_complete'
  }

  /** Codex names a new conversation itself. Its SessionStart hook reports it with
   * the first turn, when Codex also saves it; before that there is nothing to resume. */
  async create() {
    return null
  }

  private mcpConfigArgs(list: McpServer[]) {
    return list.flatMap(server => [
      '-c',
      `mcp_servers.${server.name}=${toml(
        'url' in server
          ? { url: server.url, http_headers: server.headers }
          : { command: server.command, args: server.args, env: server.env },
      )}`,
    ])
  }

  async mcp(launch: Launch) {
    return this.mcpConfigArgs([launch.outpost, ...launch.servers])
  }

  override isInteractiveInvocation(args: readonly string[]): boolean {
    if (!super.isInteractiveInvocation(args)) return false
    const first = args[0]
    if (
      first &&
      [
        'exec',
        'e',
        'login',
        'logout',
        'mcp',
        'mcp-server',
        'app-server',
        'completion',
        'features',
        'sandbox',
        'execpolicy',
        'cloud',
        'debug',
        'help',
        'apply',
        'a',
        'review',
      ].includes(first)
    )
      return false
    return true
  }

  override async attachStandaloneMcp(
    _environment: Record<string, string>,
    _cwd: string,
    outpost: McpStdioServer,
    _hook: string[],
    userArgs: readonly string[],
  ): Promise<string[]> {
    return [...this.mcpConfigArgs([outpost]), ...userArgs]
  }

  settings({ session: { config } }: Launch) {
    return [
      ...(config.instructions ? ['-c', `developer_instructions=${toml(config.instructions)}`] : []),
      // Root -c overrides reach `resume` too.
      ...(config.model ? ['-c', `model=${toml(config.model)}`] : []),
    ]
  }

  override async provider(launch: Launch, provider: Provider): Promise<ProviderLaunch> {
    const entry = {
      name: provider.name,
      base_url: provider.baseUrl,
      wire_api: 'responses',
      env_key: 'OUTPOST_PROVIDER_API_KEY',
    }
    const model = !launch.session.config.model && provider.model ? provider.model : null
    return {
      env: { OUTPOST_PROVIDER_API_KEY: provider.apiKey },
      unset: ['OPENAI_API_KEY', 'CODEX_API_KEY', 'OPENAI_BASE_URL'],
      args: [
        '-c',
        `model_provider=${toml('outpost')}`,
        '-c',
        `model_providers.outpost=${toml(entry)}`,
        ...(model ? ['-c', `model=${toml(model)}`] : []),
      ],
      chatEnv: {
        MODEL_PROVIDER: 'outpost',
        CODEX_CONFIG: JSON.stringify({
          model_provider: 'outpost',
          model_providers: { outpost: entry },
          ...(model ? { model } : {}),
        }),
      },
    }
  }

  /** Hooks from the command line need Codex's trust. Ask Codex for the keys and
   * hashes of exactly these hooks, and trust only them, never user hooks. */
  async hooks(launch: Launch) {
    const command = hookCommand(launch.hook)
    const options = ['-c', `hooks.SessionStart=${toml([{ hooks: [{ type: 'command', command, timeout: 2 }] }])}`]
    const listed = await withRpc(
      [launch.executable, 'app-server', ...options],
      launch.environment,
      launch.session.rootDir,
      async rpc => {
        await rpc.call('initialize', {
          clientInfo: { name: 'outpost', version: terminalService.version },
          capabilities: { experimentalApi: true },
        })
        rpc.send({ method: 'initialized', params: {} })
        return rpc.call('hooks/list', { cwds: [launch.session.rootDir] })
      },
    )
    const trusted: Record<string, { enabled: true; trusted_hash: string }> = {}
    for (const entry of Array.isArray(listed.data) ? listed.data : [])
      for (const hook of isRecord(entry) && Array.isArray(entry.hooks) ? entry.hooks : [])
        if (isRecord(hook) && hook.source === 'sessionFlags' && hook.command === command) {
          if (
            typeof hook.key !== 'string' ||
            typeof hook.currentHash !== 'string' ||
            !hook.currentHash.startsWith('sha256:')
          )
            throw new Error('Codex returned invalid hook metadata')
          trusted[hook.key] = { enabled: true, trusted_hash: hook.currentHash }
        }
    if (Object.keys(trusted).length !== 1) throw new Error('This Codex version does not expose the SessionStart hook')
    // Dotted -c keys are not parsed as TOML keys, and hook IDs contain dots.
    return [...options, '-c', `hooks.state=${toml(trusted)}`]
  }

  resume(_session: SessionRecord, conversation: string) {
    return ['resume', conversation]
  }

  chat(executable: string) {
    // The pinned Codex ACP adapter is bundled in Outpost machine service.
    return { command: [machineExecutable(), 'agent', 'codex'], env: { CODEX_PATH: executable, NO_BROWSER: '1' } }
  }
}
