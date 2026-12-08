// The coding harness adapter contract. Each harness (machine/harnesses/<id>.ts)
// owns its native identity, store format, and launch integration; nothing
// outside an adapter branches on harness names.
import type * as acp from '@agentclientprotocol/sdk'
import { createHash } from 'node:crypto'
import { existsSync, linkSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync } from 'node:fs'
import { homedir } from 'node:os'
import { isAbsolute, join, resolve } from 'node:path'
import { harnesses, type HarnessId } from '../../shared/harnesses'
import type { SessionRecord } from '../../shared/model'
import type { Provider } from '../../shared/providers'
import { shellJoin } from '../../shared/shell'
import { writeFile } from '../state'
import type { Scan } from '../stores'

export interface NativeConversation {
  id: string
  /** The directory the conversation runs in, as the tool recorded it. */
  root: string
  created: string | null
  updated: string | null
  /** Transcript files holding its messages (the main one first). */
  history: string[]
  storage: Record<string, string>
  /** Store format version, for adapters with several. */
  format: string
  /** The conversation this one was forked from, where the tool records it. */
  forkedFrom?: string | null
}

interface HistoryMessage {
  role: 'user' | 'assistant' | 'tool'
  text: string
  timestamp: string | null
  turnId: string | null
  /** A summary replaces the messages before it (a compaction). */
  kind: 'message' | 'tool_result' | 'summary'
  /** The tool's own ID for the message, which copies into forks keep. */
  identity: string | null
}

/** A neutral MCP server: a command, or a URL (streamable HTTP). */
export type McpServer =
  | { name: string; command: string; args: string[]; env: Record<string, string> }
  | { name: string; url: string; headers: Record<string, string> }
export type McpStdioServer = Extract<McpServer, { command: string }>

export interface Launch {
  session: SessionRecord
  conversation: string
  /** The coding tool on the login PATH. */
  executable: string
  /** The environment the tool runs with (session env and storage included). */
  environment: Record<string, string>
  /** Outpost's own server; its `env` is the launch's binding. */
  outpost: McpStdioServer
  /** The session's own servers. */
  servers: McpServer[]
  /** argv of the session-selection hook; it reads the binding from its environment. */
  hook: string[]
  /** The 3rd-party provider selected for this session, or null for the tool's own default. */
  provider: Provider | null
}

/** How a harness adapter enables a 3rd-party provider for one launch. */
export interface ProviderLaunch {
  /** Extra CLI arguments for terminal launches. */
  args?: string[]
  /** Extra environment variables for both terminal and chat launches. */
  env?: Record<string, string>
  /** Environment variables to unset so ambient credentials do not shadow the provider. */
  unset?: string[]
  /** Extra environment variables for chat (ACP) launches only. */
  chatEnv?: Record<string, string>
  /** Extra CLI arguments appended to the chat (ACP) adapter command. */
  chatArgs?: string[]
  /** Override the model name ChatHost selects via ACP configOptions (null skips selection). */
  chatModel?: string | null
}

export abstract class Harness {
  abstract readonly id: HarnessId

  get definition() {
    return harnesses.find(harness => harness.id === this.id)!
  }
  get command(): string {
    return this.definition.command
  }
  get terminal() {
    return this.definition.terminal
  }
  validId(value: unknown): value is string {
    return typeof value === 'string' && new RegExp(this.definition.nativeId).test(value)
  }
  /** The native store this environment selects (its storage variable or default). */
  home(environment: Record<string, string | undefined>, cwd?: string) {
    const home = environment.HOME || homedir()
    let path = environment[this.definition.storageKey] || join(home, this.definition.storageDirectory)
    if (path.startsWith('~/')) path = join(home, path.slice(2))
    return isAbsolute(path) ? resolve(path) : resolve(cwd ?? process.cwd(), path)
  }
  storage(home: string) {
    return { [this.definition.storageKey]: home }
  }
  /** The pinned store of a session. */
  storeOf(session: Pick<SessionRecord, 'storage'>) {
    return Object.values(session.storage)[0]
  }

  // Conversations ------------------------------------------------------------------

  /** Allocate a conversation the tool will use, without a model request; null for a
   * tool that names its conversation itself when it starts (see `openConversation`). */
  abstract create(root: string, environment: Record<string, string>, executable: string): Promise<string | null>
  /** The newest main transcript of a conversation in the session's store. */
  abstract transcript(session: SessionRecord, conversation: string): string | null

  // Hooks --------------------------------------------------------------------------

  /** For a tool with no session-selection hook: the conversation the running tool
   * process `pid` has open, once it has one. */
  openConversation?(pid: number, session: SessionRecord): string | null

  /** Translate a native session-selection hook into `{ session_id, hook_event_name }`, or null to ignore it. */
  hookPayload(_session: SessionRecord, payload: Record<string, unknown>): Record<string, unknown> | null {
    return payload
  }

  // History ------------------------------------------------------------------------

  abstract historyPaths(home: string): Iterable<string>
  abstract historySession(path: string, home: string, scan: Scan, cache: Map<string, unknown>): NativeConversation
  abstract historyMessages(record: Record<string, unknown>, format: string): Iterable<HistoryMessage>
  /** Whether a transcript record ends a turn: the tool has finished answering the prompt
   * before it. A message typed into a terminal takes the agent's last message in its turn
   * as its reply. Every tool that runs in a terminal records one. */
  endsTurn?(record: Record<string, unknown>, format: string): boolean
  /** The transcript's logical bytes (adapters with compressed stores decode). */
  historyBytes?(path: string): { data: Buffer; incomplete: boolean; sourceSize: number; modified: string }

  // Launch -------------------------------------------------------------------------

  /** Options that configure the launch's MCP servers natively (required);
   * the session's own servers where the registry says terminals apply them. */
  abstract mcp(launch: Launch): Promise<string[]>
  /** Options that add the session's instructions (where the registry says
   * terminals apply them) and select its model. */
  abstract settings(launch: Launch): string[]
  /** Variables a terminal launch sets for this tool, such as what makes it report its state. */
  terminalEnvironment?(launch: Launch): Record<string, string>
  /** Options that install conversation-switch hooks. A failure is ignored, never fatal. */
  abstract hooks(launch: Launch): Promise<string[]>
  /** Arguments that open exactly this conversation. */
  abstract resume(session: SessionRecord, conversation: string): string[]
  /** Configure a 3rd-party provider for this launch (terminal and chat). */
  async provider(_launch: Launch, _provider: Provider): Promise<ProviderLaunch> {
    return {}
  }
  /** The tool's Agent Client Protocol server for Outpost Chat. */
  abstract chat(executable: string, launch?: Launch): { command: string[]; env: Record<string, string> }
  /** Whether `session/load` can open it; otherwise chat starts it with `session/new`. */
  chatResumable(_session: SessionRecord, _conversation: string) {
    return true
  }
  /** ACP `mcpServers` for chat: Outpost's and the session's. */
  async chatServers(launch: Launch): Promise<acp.McpServer[]> {
    return [launch.outpost, ...launch.servers].map(acpServer)
  }

  /** Whether raw CLI arguments represent an interactive agent launch (not --help/--version/utility subcommands). */
  isInteractiveInvocation(args: readonly string[]): boolean {
    return !args.some(arg => arg === '-h' || arg === '--help' || arg === '-V' || arg === '--version')
  }

  /** Attach Outpost's standalone MCP server for an interactive SSH-wrapped run, returning the final argv. */
  async attachStandaloneMcp(
    _environment: Record<string, string>,
    _cwd: string,
    _outpost: McpStdioServer,
    _hook: string[],
    userArgs: readonly string[],
  ): Promise<string[]> {
    return [...userArgs]
  }
}

const pairs = (values: Record<string, string>) => Object.entries(values).map(([name, value]) => ({ name, value }))
export const acpServer = (server: McpServer): acp.McpServer =>
  'url' in server
    ? { type: 'http', name: server.name, url: server.url, headers: pairs(server.headers) }
    : { name: server.name, command: server.command, args: server.args, env: pairs(server.env) }

/** Format a hook command line for the target OS shell (POSIX sh vs Windows cmd.exe). */
export function hookCommand(words: string[], platform = process.platform): string {
  if (platform !== 'win32') return shellJoin(words)
  return words.map(word => (/^[A-Za-z0-9._-]+$/.test(word) ? word : `"${word.replaceAll('"', '\\"')}"`)).join(' ')
}

/** Materialize a plugin-local `./` entry for a stdio MCP server whose host requires
 * commands to resolve inside the plugin directory (Kimi Code, omp).
 *
 * - On POSIX: writes a tiny `#!/bin/sh` `exec` wrapper (single process, no `env` hack).
 * - On Windows: hard-links an existing `.exe` directly into `pluginRoot` (zero extra disk
 *   space, zero `cmd.exe` wrapper process, version-hashed so running older processes never
 *   block upgrades), falling back to a `.cmd` shim only for non-`.exe` or cross-volume targets. */
export function pluginMcpCommand(
  pluginRoot: string,
  baseName: string,
  server: Pick<McpStdioServer, 'command' | 'args'>,
  platform = process.platform,
): { command: string; args?: string[] } {
  mkdirSync(pluginRoot, { recursive: true, mode: 0o700 })
  if (platform !== 'win32') {
    const dest = join(pluginRoot, baseName)
    const content = `#!/bin/sh\nexec ${shellJoin([server.command, ...server.args])} "$@"\n`
    if (!existsSync(dest) || readFileSync(dest, 'utf8') !== content) writeFile(dest, content, 0o700)
    return { command: `./${baseName}` }
  }
  if (/\.exe$/i.test(server.command) && existsSync(server.command)) {
    try {
      const targetStat = statSync(server.command, { bigint: true })
      const hash = createHash('sha256')
        .update(`${server.command}:${targetStat.dev}:${targetStat.ino}`)
        .digest('hex')
        .slice(0, 8)
      const filename = `${baseName}-${hash}.exe`
      const dest = join(pluginRoot, filename)
      const alreadyLinked =
        existsSync(dest) &&
        (() => {
          try {
            const current = statSync(dest, { bigint: true })
            return current.dev === targetStat.dev && current.ino === targetStat.ino
          } catch {
            return false
          }
        })()
      if (!alreadyLinked) {
        try {
          rmSync(dest, { force: true })
        } catch {
          /* Best-effort before linking. */
        }
        linkSync(server.command, dest)
      }
      // Best-effort cleanup of stale hard links from earlier binary versions.
      for (const entry of readdirSync(pluginRoot)) {
        if (entry !== filename && entry.startsWith(`${baseName}-`) && entry.endsWith('.exe')) {
          try {
            rmSync(join(pluginRoot, entry), { force: true })
          } catch {
            /* Still in use by an earlier session. */
          }
        }
      }
      return { command: `./${filename}`, ...(server.args.length ? { args: [...server.args] } : {}) }
    } catch {
      /* Cross-volume (EXDEV) or unsupported filesystem: fall back to a plugin-local .cmd shim. */
    }
  }
  const filename = `${baseName}.cmd`
  const dest = join(pluginRoot, filename)
  const cmdTarget = /^[A-Za-z0-9._-]+$/.test(server.command)
    ? server.command
    : `"${server.command.replaceAll('%', '%%')}"`
  const content = `@echo off\r\n${cmdTarget} %*\r\n`
  if (!existsSync(dest) || readFileSync(dest, 'utf8') !== content) writeFile(dest, content, 0o700)
  return { command: `./${filename}`, ...(server.args.length ? { args: [...server.args] } : {}) }
}

/** A native record message with its text extracted. */
export function historyMessage(
  role: HistoryMessage['role'],
  text: string,
  timestamp: string | null,
  turnId: unknown,
  kind: HistoryMessage['kind'] = 'message',
  identity: unknown = null,
): HistoryMessage {
  return {
    role,
    text,
    timestamp,
    turnId: typeof turnId === 'string' ? turnId : null,
    kind,
    identity: typeof identity === 'string' && identity && identity.length <= 200 ? identity : null,
  }
}
