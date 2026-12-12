// Coding harness registry, shared by the UI, the server and the machine adapters
// in machine/harnesses/<id>.ts; see docs/ARCHITECTURE.md → "Add a coding harness".
import { quote } from './shell'

const uuid = '^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
const formatPreviewArg = (arg: string) => (/^[A-Za-z0-9_./:@=+-]+$|^<[a-z-]+>$/.test(arg) ? arg : quote(arg))

/** How a coding tool receives pasted images in a managed terminal:
 * - `'clipboard'`: prefers the session clipboard (Ctrl+V) when available,
 *   falling back to a saved file path when the machine lacks clipboard support or delivery fails.
 * - `'path'`: saves the image on the machine and pastes its file path directly.
 * - `'none'`: no terminal interface (images go through Outpost Chat / ACP). */
export type HarnessImagePaste = 'clipboard' | 'path' | 'none'

export const harnesses = [
  {
    id: 'claude',
    label: 'Claude Code',
    command: 'claude',
    installer: { url: 'https://claude.ai/install.sh', shell: 'bash' },
    nativeId: uuid,
    nativeIdHint: 'a UUID (e.g. 550e8400-e29b-41d4-a716-446655440000)',
    selectionOptions: [
      '--session-id',
      '--resume',
      '-r',
      '--continue',
      '-c',
      '--fork-session',
      '--no-session-persistence',
    ],
    storageKey: 'CLAUDE_CONFIG_DIR',
    storageDirectory: '.claude',
    instructions: ['terminal', 'chat'],
    servers: ['terminal', 'chat'],
    terminal: true,
    imagePaste: 'clipboard',
    chatAdapter: 'claude-agent-acp',
    preview: {
      instructions: (value: string) => ['--append-system-prompt', value],
      model: (value: string) => ['--model', value],
      reasoningEffort: (value: string) => ['--effort', value],
      resume: (id: string) => ['--resume', id],
      fresh: () => ['--session-id', '<new-id>'],
    },
  },
  {
    id: 'codex',
    label: 'Codex',
    command: 'codex',
    installer: { url: 'https://chatgpt.com/codex/install.sh', shell: 'sh' },
    nativeId: uuid,
    nativeIdHint: 'a UUID (e.g. 019d0000-0000-7000-8000-000000000000)',
    selectionOptions: ['resume', '--last'],
    storageKey: 'CODEX_HOME',
    storageDirectory: '.codex',
    instructions: ['terminal', 'chat'],
    servers: ['terminal', 'chat'],
    terminal: true,
    imagePaste: 'clipboard',
    chatAdapter: null,
    preview: {
      instructions: (value: string) => ['-c', `developer_instructions=${JSON.stringify(value)}`],
      model: (value: string) => ['-c', `model=${JSON.stringify(value)}`],
      contextWindow: (value: number) => ['-c', `model_context_window=${value}`],
      reasoningEffort: (value: string) => [
        '-c',
        `model_reasoning_effort=${JSON.stringify(value.toLowerCase() === 'off' ? 'none' : value)}`,
      ],
      resume: (id: string) => ['resume', id],
      fresh: () => [] as string[],
    },
  },
  {
    id: 'kimi',
    label: 'Kimi Code',
    command: 'kimi',
    installer: { url: 'https://code.kimi.com/kimi-code/install.sh', shell: 'bash' },
    nativeId: '^session_[A-Za-z0-9_-]{1,120}$',
    nativeIdHint: 'a Kimi session ID starting with "session_"',
    selectionOptions: ['--session', '-S', '--continue', '-c'],
    storageKey: 'KIMI_CODE_HOME',
    storageDirectory: '.kimi-code',
    instructions: [],
    // Terminals get Outpost's server from a plugin shared by every Kimi session.
    servers: ['chat'],
    terminal: true,
    imagePaste: 'clipboard',
    chatAdapter: null,
    preview: {
      instructions: null,
      model: (value: string) => ['--model', value],
      resume: (id: string) => ['--session', id],
      fresh: () => ['--session', '<new-id>'],
    },
  },
  {
    id: 'deepseek',
    label: 'DeepSeek Harness',
    command: 'dsh',
    installer: { npm: '@deepseek-ai/dsh@0.2.2-rc.1', node: '24.9' },
    nativeId: '^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$',
    nativeIdHint: 'a DeepSeek session ID (letters, digits, ., _, -)',
    selectionOptions: ['--resume', '--session', '--session-id', '--profile', '--from-default-profile', '--patch'],
    storageKey: 'DSH_HOME',
    storageDirectory: '.dsh',
    instructions: [],
    servers: ['chat'],
    terminal: false,
    imagePaste: 'none',
    chatAdapter: null,
    acpArgs: ['--profile', 'acp'],
    preview: null,
  },
  {
    id: 'antigravity',
    label: 'Antigravity CLI',
    command: 'agy',
    installer: { url: 'https://antigravity.google/cli/install.sh', shell: 'bash' },
    nativeId: uuid,
    nativeIdHint: 'a UUID (e.g. 550e8400-e29b-41d4-a716-446655440000)',
    selectionOptions: ['--conversation', '--continue', '-c'],
    storageKey: 'ANTIGRAVITY_GEMINI_DIR',
    storageDirectory: '.gemini',
    instructions: ['chat'],
    // Terminals get Outpost's server from a plugin shared by every Antigravity session.
    servers: ['chat'],
    terminal: true,
    imagePaste: 'path',
    chatAdapter: null,
    preview: {
      instructions: null,
      model: (value: string) => ['--model', value],
      reasoningEffort: (value: string) => ['--effort', value.toLowerCase() === 'off' ? 'none' : value],
      resume: (id: string) => ['--conversation', id],
      fresh: () => [] as string[],
    },
  },
  {
    id: 'pi',
    label: 'Pi',
    command: 'pi',
    installer: { npm: '@earendil-works/pi-coding-agent@1.7.0', node: '22.19' },
    nativeId: '^[A-Za-z0-9](?:[A-Za-z0-9._-]{0,126}[A-Za-z0-9])?$',
    nativeIdHint: 'a Pi session ID (letters, digits, ., _, -), e.g. a UUID',
    selectionOptions: ['--session', '--session-id', '--continue', '-c', '--resume', '-r', '--fork', '--no-session'],
    storageKey: 'PI_CODING_AGENT_DIR',
    storageDirectory: '.pi/agent',
    instructions: ['terminal', 'chat'],
    servers: ['terminal', 'chat'],
    terminal: true,
    imagePaste: 'clipboard',
    chatAdapter: null,
    preview: {
      instructions: (value: string) => ['--append-system-prompt', value],
      model: (value: string) => ['--model', value],
      reasoningEffort: (value: string) => ['--thinking', value.toLowerCase() === 'none' ? 'off' : value],
      resume: (id: string) => ['--session-id', id],
      fresh: () => ['--session-id', '<new-id>'],
    },
  },
  {
    id: 'omp',
    label: 'omp',
    command: 'omp',
    installer: { url: 'https://omp.sh/install', shell: 'sh' },
    nativeId: uuid,
    nativeIdHint: 'a UUID (e.g. 019c0000-0000-7000-8000-000000000000)',
    selectionOptions: ['--resume', '-r', '--session', '--continue', '-c', '--restore', '--fork', '--no-session'],
    storageKey: 'PI_CODING_AGENT_DIR',
    storageDirectory: '.omp/agent',
    // Chat: omp's ACP server takes no system prompt.
    instructions: ['terminal'],
    servers: ['terminal', 'chat'],
    terminal: true,
    imagePaste: 'clipboard',
    chatAdapter: null,
    preview: {
      instructions: (value: string) => ['--append-system-prompt', value],
      model: (value: string) => ['--model', value],
      reasoningEffort: (value: string) => ['--thinking', value.toLowerCase() === 'none' ? 'off' : value],
      resume: (id: string) => ['--resume', id],
      // omp names a new session itself when it starts.
      fresh: () => [] as string[],
    },
  },
  {
    id: 'opencode',
    label: 'OpenCode',
    command: 'opencode',
    installer: { npm: 'opencode-ai@1.19.6', node: '22.19' },
    nativeId: '^ses_[A-Za-z0-9_-]{1,124}$',
    nativeIdHint: 'an OpenCode session ID starting with ses_',
    selectionOptions: ['--session', '-s', '--continue', '-c', '--fork'],
    storageKey: 'OPENCODE_DB',
    storageDirectory: '.local/share/opencode/opencode.db',
    instructions: ['terminal', 'chat'],
    servers: ['terminal', 'chat'],
    terminal: true,
    imagePaste: 'path',
    chatAdapter: null,
    preview: {
      instructions: null,
      model: (value: string) => ['--model', value],
      resume: (id: string) => ['--session', id],
      fresh: () => [] as string[],
    },
  },
  {
    id: 'nex',
    label: 'Nex',
    command: 'nex',
    // Installed on the machine beforehand: Outpost has no installer for it.
    installer: null,
    nativeId: '^[0-9a-f]{8}$',
    nativeIdHint: 'an 8-character Nex session ID (e.g. 0e90f078)',
    selectionOptions: ['-r', '--resume'],
    // Nex keeps its store in ~/.config/nex: the home directory selects it.
    storageKey: 'HOME',
    storageDirectory: '',
    instructions: [],
    // A Nex terminal connects MCP servers only when the user turns them on (/mcp).
    servers: ['chat'],
    terminal: true,
    imagePaste: 'path',
    chatAdapter: null,
    preview: {
      instructions: null,
      model: null,
      resume: (id: string) => ['-r', id],
      // Nex names a new session itself when it starts.
      fresh: () => [] as string[],
    },
  },
] as const

export type HarnessId = (typeof harnesses)[number]['id']
export const harnessIds = harnesses.map(harness => harness.id) as HarnessId[]
export const isHarnessId = (value: unknown): value is HarnessId =>
  typeof value === 'string' && (harnessIds as string[]).includes(value)
export const harnessDefinition = (id: HarnessId) => harnesses.find(harness => harness.id === id)!
export const harnessLabel = (id: HarnessId) => harnessDefinition(id).label
export const validNativeId = (id: HarnessId, value: string) => new RegExp(harnessDefinition(id).nativeId).test(value)
export const nativeIdHint = (id: HarnessId) => harnessDefinition(id).nativeIdHint
export const supportsTerminal = (id: HarnessId) => harnessDefinition(id).terminal
export const harnessImagePaste = (id: HarnessId): HarnessImagePaste => harnessDefinition(id).imagePaste

type Driver = 'terminal' | 'chat'
/** Where a session's instructions or extra MCP servers apply for this tool. */
export const appliesIn = (id: HarnessId, setting: 'instructions' | 'servers'): readonly Driver[] =>
  harnessDefinition(id)[setting]

/** Tokenize a shell argument string enough to detect explicit session-selection flags. */
function shellTokens(args: string): string[] {
  return args.match(/(?:[^\s'"]+|'[^']*'|"[^"]*")+/g) ?? []
}

/** Whether raw user arguments already supply a session/resume selection flag for this harness. */
export function argsSelectSession(id: HarnessId, args: string): boolean {
  const options: readonly string[] = harnessDefinition(id).selectionOptions
  for (const token of shellTokens(args)) {
    if (token === '--') break
    if (
      options.some(
        option =>
          token === option ||
          token.startsWith(`${option}=`) ||
          (option.startsWith('-') && option.length === 2 && token.startsWith(option)),
      )
    )
      return true
  }
  return false
}

/** Human-readable preview of the command Outpost runs when this session starts. */
export function previewStartCommand(
  tool: HarnessId,
  settings: {
    instructions: string | null
    model: string | null
    contextWindow?: number | null
    reasoningEffort?: string | null
    args: string
  },
  conversation: string | null,
): { command: string; note: string } {
  const def = harnessDefinition(tool)
  const extra = settings.args.trim()
  if (!def.terminal || !def.preview) {
    const acpArgs = 'acpArgs' in def ? def.acpArgs : ['acp']
    const command = [def.command, ...acpArgs].join(' ')
    const note = conversation
      ? `Runs over ACP and loads conversation ${conversation}.`
      : 'Runs over ACP and starts a new conversation automatically on next start.'
    return { command, note }
  }
  const parts: string[] = [def.command]
  const instructions = settings.instructions?.trim()
  const model = settings.model?.trim()
  const reasoningEffort = settings.reasoningEffort?.trim().toLowerCase()
  if (instructions && def.preview.instructions) parts.push(...def.preview.instructions(instructions))
  if (model && def.preview.model) parts.push(...def.preview.model(model))
  if (
    typeof settings.contextWindow === 'number' &&
    'contextWindow' in def.preview &&
    typeof def.preview.contextWindow === 'function'
  ) {
    parts.push(...def.preview.contextWindow(settings.contextWindow))
  }
  if (reasoningEffort && 'reasoningEffort' in def.preview && typeof def.preview.reasoningEffort === 'function') {
    parts.push(...def.preview.reasoningEffort(reasoningEffort))
  }

  const customSelection = !conversation && argsSelectSession(tool, extra)
  if (conversation) parts.push(...def.preview.resume(conversation))
  else if (!customSelection) parts.push(...def.preview.fresh())

  const base = parts.map(formatPreviewArg).join(' ')
  const command = extra ? `${base} ${extra}` : base
  const attached = 'Outpost adds its MCP server and hooks where the tool supports them.'
  const note = conversation
    ? `Resumes this conversation on start and remembers new IDs when you /new or /resume inside the tool. ${attached}`
    : customSelection
      ? 'Uses your session arguments directly without adding an Outpost resume flag; Outpost remembers the active conversation once started.'
      : def.preview.fresh().length
        ? `Allocates a fresh conversation ID on next start and remembers it for future restarts. ${attached}`
        : `Starts a new conversation on next start and remembers the ID the tool gives it. ${attached}`
  return { command, note }
}
