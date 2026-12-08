// Claude Code: project transcripts, exact session IDs, launch-scoped MCP and hooks.
import { createHash, randomUUID } from 'node:crypto'
import { accessSync, constants, statSync } from 'node:fs'
import { basename, dirname, join, relative, sep } from 'node:path'
import type { SessionRecord } from '../../shared/model'
import type { Provider } from '../../shared/providers'
import { locked, readJson, statePath, writeJson } from '../state'
import { glob, isRecord, lines, newest, strings, timestamp } from '../stores'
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

/** Programmatically approve an ANTHROPIC_API_KEY in Claude Code's `.claude.json`
 * so interactive launches skip the custom-key confirmation prompt. */
export async function approveClaudeApiKey(configDir: string, apiKey: string) {
  const suffix = apiKey.slice(-20)
  if (!suffix) return
  const configPath = join(configDir, '.claude.json')
  const key = createHash('sha256').update(configPath).digest('hex').slice(0, 16)
  await locked(`claude-config-${key}`, () => {
    const raw = readJson<unknown>(configPath, {})
    const current = isRecord(raw) ? raw : {}
    const responses = isRecord(current.customApiKeyResponses) ? current.customApiKeyResponses : {}
    const approved = Array.isArray(responses.approved)
      ? responses.approved.filter((item): item is string => typeof item === 'string')
      : []
    const rejected = Array.isArray(responses.rejected)
      ? responses.rejected.filter((item): item is string => typeof item === 'string')
      : []
    const nextApproved = approved.includes(suffix) ? approved : [...approved, suffix]
    const nextRejected = rejected.filter(item => item !== suffix)
    if (nextApproved.length === approved.length && nextRejected.length === rejected.length) return
    writeJson(configPath, {
      ...current,
      customApiKeyResponses: {
        ...responses,
        approved: nextApproved,
        ...(rejected.length || 'rejected' in responses ? { rejected: nextRejected } : {}),
      },
    })
  })
}

export class Claude extends Harness {
  readonly id = 'claude' as const

  async create() {
    // Claude Code accepts a new conversation's ID with --session-id.
    return randomUUID()
  }

  /** Working directory and creation timestamp from a transcript's leading records. */
  private metadata(path: string) {
    let root = ''
    let created: string | null = null
    for (const { record } of lines(path)) {
      if (!record) continue
      if (!root && typeof record.cwd === 'string') root = record.cwd
      created ??= timestamp(record.timestamp)
      if (root && created) break
    }
    return { root, created }
  }

  private conversation(path: string, home: string): NativeConversation {
    const id = basename(path, '.jsonl')
    const meta = this.metadata(path)
    let updated: string | null = null
    try {
      updated = timestamp(statSync(path).mtimeMs)
    } catch {
      /* Removed meanwhile. */
    }
    return {
      id,
      root: meta.root,
      created: meta.created,
      updated,
      // Subagent transcripts belong to this conversation.
      history: [path, ...glob(join(dirname(path), id, 'subagents'), 'agent-*.jsonl', home)],
      storage: this.storage(home),
      format: '',
    }
  }

  transcript(session: SessionRecord, conversation: string) {
    return newest(glob(this.storeOf(session), `projects/*/${conversation}.jsonl`))
  }

  *historyPaths(home: string) {
    yield* glob(home, 'projects/*/*.jsonl')
    yield* glob(home, 'projects/*/*/subagents/agent-*.jsonl')
  }

  historySession(path: string, home: string) {
    const parts = relative(home, path).split(sep)
    let main = path
    if (parts.length === 5 && parts[0] === 'projects' && this.validId(parts[2]) && parts[3] === 'subagents')
      main = join(home, parts[0], parts[1], `${parts[2]}.jsonl`)
    else if (!(parts.length === 3 && parts[0] === 'projects' && this.validId(basename(path, '.jsonl'))))
      throw new Error('Invalid Claude history path')
    return { ...this.conversation(main, home), history: [path] }
  }

  /** A record's text is its message: a prompt or an answer. Tool results come back in
   * user records and are tool messages. Reasoning and tool calls are steps, and what
   * Claude Code adds as context (`isMeta`: image sources, command caveats, hook output)
   * is not anyone's message. */
  *historyMessages(record: Record<string, unknown>) {
    if ((record.type !== 'user' && record.type !== 'assistant') || !isRecord(record.message) || record.isMeta === true)
      return
    const { content } = record.message
    const text: string[] = []
    const results: string[] = []
    for (const block of Array.isArray(content) ? content : [content]) {
      if (typeof block === 'string') text.push(...strings(block))
      else if (isRecord(block) && block.type === 'text') text.push(...strings(block.text))
      else if (isRecord(block) && block.type === 'tool_result') results.push(...strings(block.content))
    }
    const at = timestamp(record.timestamp)
    const uuid = typeof record.uuid === 'string' ? record.uuid : null
    if (results.length)
      yield historyMessage('tool', results.join('\n'), at, record.turnId, 'tool_result', uuid && `${uuid}:result`)
    if (text.length)
      yield historyMessage(
        record.type,
        text.join('\n'),
        at,
        record.turnId,
        // After a compact boundary, Claude Code's summary stands in for what came before.
        record.isCompactSummary === true ? 'summary' : 'message',
        uuid,
      )
  }

  /** Claude Code records a turn's duration after its last message. */
  endsTurn(record: Record<string, unknown>) {
    return record.type === 'system' && record.subtype === 'turn_duration'
  }

  private mcpConfigArgs(list: McpServer[]) {
    const servers = Object.fromEntries(
      list.map(server => [
        server.name,
        'url' in server
          ? { type: 'http', url: server.url, headers: server.headers }
          : { type: 'stdio', command: server.command, args: server.args, env: server.env },
      ]),
    )
    // The launch places other options after these, ending variadic --mcp-config.
    return ['--mcp-config', JSON.stringify({ mcpServers: servers })]
  }

  async mcp(launch: Launch) {
    return this.mcpConfigArgs([launch.outpost, ...launch.servers])
  }

  override isInteractiveInvocation(args: readonly string[]): boolean {
    if (!super.isInteractiveInvocation(args)) return false
    if (args.some(arg => arg === '-p' || arg === '--print')) return false
    const first = args[0]
    if (
      first &&
      ['mcp', 'config', 'update', 'doctor', 'setup-token', 'install', 'migrate-installer', 'plugin', 'auth'].includes(
        first,
      )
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
    const mcpArgs = this.mcpConfigArgs([outpost])
    const separator = userArgs.indexOf('--')
    // Place `--mcp-config` right before `--` (or at the end) so variadic `<configs...>`
    // never swallows a user's positional prompt argument.
    return separator >= 0
      ? [...userArgs.slice(0, separator), ...mcpArgs, ...userArgs.slice(separator)]
      : [...userArgs, ...mcpArgs]
  }

  settings({ session: { config } }: Launch) {
    return [
      ...(config.instructions ? ['--append-system-prompt', config.instructions] : []),
      ...(config.model ? ['--model', config.model] : []),
    ]
  }

  override async provider(launch: Launch, provider: Provider): Promise<ProviderLaunch> {
    await approveClaudeApiKey(this.storeOf(launch.session), provider.apiKey)
    const model = !launch.session.config.model && provider.model ? provider.model : null
    return {
      env: {
        ANTHROPIC_BASE_URL: provider.baseUrl,
        ANTHROPIC_API_KEY: provider.apiKey,
        ...(model ? { ANTHROPIC_MODEL: model } : {}),
      },
      unset: ['ANTHROPIC_AUTH_TOKEN', 'CLAUDE_CODE_OAUTH_TOKEN'],
      ...(model ? { args: ['--model', model] } : {}),
    }
  }

  async hooks(launch: Launch) {
    const command = hookCommand(launch.hook)
    const hooks = { SessionStart: [{ hooks: [{ type: 'command', command, timeout: 2 }] }] }
    return ['--settings', JSON.stringify({ hooks })]
  }

  resume(session: SessionRecord, conversation: string) {
    const path = this.transcript(session, conversation)
    return path ? ['--resume', path] : ['--session-id', conversation]
  }

  chat(executable: string) {
    // The official adapter, installed from Software on the machine page. Its bundled CLI is
    // not used: chat runs the machine's own claude, like terminals.
    const adapter = statePath('bin', process.platform === 'win32' ? 'claude-agent-acp.cmd' : 'claude-agent-acp')
    try {
      accessSync(adapter, constants.X_OK)
    } catch {
      throw new Error('The Claude Code ACP adapter is missing. Open Software on the machine page to install it.')
    }
    return { command: [adapter], env: { CLAUDE_CODE_EXECUTABLE: executable, CLAUDE_AGENT_ACP_PROTOCOL: 'v1' } }
  }

  chatResumable(session: SessionRecord, conversation: string) {
    // A new conversation has no transcript until its first prompt.
    return this.transcript(session, conversation) !== null
  }
}
