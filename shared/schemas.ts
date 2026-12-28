// Request and stored-record schemas. Validation uses these directly, and the
// matching types in shared/model.ts are derived from them, so the two cannot
// drift. Strings exclude control characters unless they carry free text.
import Type from 'typebox'
import { proxyId } from './proxies'
import { providerId } from './providers'
import { harnesses, harnessIds } from './harnesses'

const strict = { additionalProperties: false } as const
const uuidPattern = '^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$'
export const uuidRegex = new RegExp(uuidPattern)
export const uuidRegexCaseInsensitive = new RegExp(uuidPattern, 'i')
export const uuidSchema = Type.String({ pattern: uuidPattern })
const keyIdPattern = '^[A-Za-z0-9_-]{1,80}$'
export const keyIdRegex = new RegExp(keyIdPattern)
export const keyIdSchema = Type.String({ pattern: keyIdPattern })
export const targetIdSchema = Type.String({ minLength: 1, maxLength: 80, pattern: '^[^\\u0000-\\u001f\\u007f]+$' })
const text = (maxLength: number) => Type.String({ minLength: 1, maxLength, pattern: '^[^\\u0000-\\u001f\\u007f]+$' })
const absolutePath = Type.String({
  minLength: 1,
  maxLength: 4096,
  pattern: String.raw`^(?:/|[A-Za-z]:[\\/])[^\u0000-\u001f\u007f]*$`,
})

export const name = Type.String({ minLength: 1, maxLength: 80, pattern: '^(?=.*\\S)[^\\u0000-\\u001f\\u007f]+$' })
const harnessId = Type.Enum(harnessIds)

// Targets ---------------------------------------------------------------------
const sshAddress = {
  host: Type.String({ minLength: 1, maxLength: 253, pattern: '^(?:[a-zA-Z0-9][a-zA-Z0-9._:-]*|::[a-fA-F0-9:]*)$' }),
  /** The Linux user sessions run as; root is allowed, never assumed. */
  user: Type.String({ minLength: 1, maxLength: 32, pattern: '^[A-Za-z_][A-Za-z0-9._-]*$' }),
  port: Type.Optional(Type.Integer({ minimum: 1, maximum: 65535 })),
}
const ssh = {
  kind: Type.Literal('ssh'),
  name,
  ...sshAddress,
  jump: Type.Optional(Type.Object(sshAddress, strict)),
  identityFile: Type.Optional(
    Type.String({ minLength: 1, maxLength: 1024, pattern: '^(~/|/)[^\\u0000-\\u001f\\u007f]+$' }),
  ),
}
const local = { kind: Type.Literal('local'), name }
const wsl = {
  kind: Type.Literal('wsl'),
  name,
  distro: Type.String({ minLength: 1, maxLength: 128, pattern: '^[A-Za-z0-9._ -]+$' }),
  /** Optional Linux user (`wsl.exe -u <user>`); omitted uses the distribution's default user. */
  user: Type.Optional(Type.String({ minLength: 1, maxLength: 32, pattern: '^[A-Za-z_][A-Za-z0-9._-]*$' })),
}
const outbound = { kind: Type.Literal('outbound'), name }
export const environment = Type.Object(
  {
    home: absolutePath,
    username: text(256),
    uid: Type.Union([Type.Integer({ minimum: 0 }), Type.Null()]),
    shell: absolutePath,
  },
  strict,
)
const metadata = { id: text(80), createdAt: text(80), environment: Type.Optional(environment) }

export const targetInput = Type.Union([
  Type.Object(ssh, strict),
  Type.Object(local, strict),
  Type.Object(wsl, strict),
  Type.Object(outbound, strict),
])
export const outboundEnrollment = Type.Object(
  {
    targetId: Type.String({ pattern: '^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$', maxLength: 36 }),
    code: Type.String({ pattern: '^[A-Za-z0-9_-]{43}$', maxLength: 43 }),
    secret: Type.String({ pattern: '^[A-Za-z0-9_-]{43}$', maxLength: 43 }),
  },
  strict,
)
export const targetRecord = Type.Union([
  Type.Object({ ...ssh, ...metadata }, strict),
  Type.Object({ ...local, ...metadata }, strict),
  Type.Object({ ...wsl, ...metadata }, strict),
  Type.Object({ ...outbound, ...metadata }, strict),
])
export const targetUpdate = Type.Object({ name }, strict)

// Sessions --------------------------------------------------------------------
const rootDir = Type.String({
  minLength: 1,
  maxLength: 4096,
  pattern: String.raw`^(?:~[\\/]|/|[A-Za-z]:[\\/])[^\u0000-\u001f\u007f]*$`,
})
const args = Type.String({ maxLength: 8192, pattern: '^[^\\u0000]*$' })
const env = Type.Record(Type.String(), Type.String({ maxLength: 4096, pattern: '^[^\\u0000]*$' }), {
  maxProperties: 32,
  propertyNames: { maxLength: 128, pattern: '^[A-Za-z_][A-Za-z0-9_]*(?![\\s\\S])' },
})
const instructions = Type.Union([Type.String({ maxLength: 32_000 }), Type.Null()])
/** The tool's own name for a model or mode, e.g. "opus" or "plan". */
const choice = Type.Union([text(200), Type.Null()])
/** Max context window override in tokens (1,000..100,000,000), or null for tool default. */
const contextWindow = Type.Union([Type.Integer({ minimum: 1_000, maximum: 100_000_000 }), Type.Null()])
/** Reasoning effort / thinking level override (e.g. "low", "medium", "high", "xhigh", "max"), or null for tool default. */
const reasoningEffort = Type.Union([
  Type.String({ minLength: 1, maxLength: 64, pattern: '^[^\\s\\u0000-\\u001f\\u007f]+$' }),
  Type.Null(),
])
const headers = Type.Record(Type.String(), Type.String({ maxLength: 4096, pattern: '^[^\\u0000\\r\\n]*$' }), {
  maxProperties: 16,
  propertyNames: { maxLength: 100, pattern: "^[!#$%&'*+.^_`|~0-9A-Za-z-]+(?![\\s\\S])" },
})
/** An MCP server the coding tool connects to, in the common mcpServers format.
 * "outpost" is Outpost's own server. */
const mcpServer = Type.Union([
  Type.Object(
    {
      type: Type.Optional(Type.Literal('stdio')),
      command: text(4096),
      args: Type.Optional(Type.Array(Type.String({ maxLength: 4096, pattern: '^[^\\u0000]*$' }), { maxItems: 64 })),
      env: Type.Optional(env),
    },
    strict,
  ),
  Type.Object(
    {
      type: Type.Literal('http'),
      url: Type.String({ maxLength: 2048, pattern: '^https?://[^\\s]+$' }),
      headers: Type.Optional(headers),
    },
    strict,
  ),
])
const mcpServers = Type.Record(Type.String(), mcpServer, {
  maxProperties: 16,
  propertyNames: { pattern: '^(?!outpost(?![\\s\\S]))[A-Za-z0-9_-]{1,64}(?![\\s\\S])' },
})
/** One of the machine's proxies, or null for none. */
const proxy = Type.Union([proxyId, Type.Null()])
/** One of the machine's 3rd-party providers, or null for the tool's own default. */
const provider = Type.Union([providerId, Type.Null()])
/** What a session's coding tool starts with. */
const launch = {
  instructions,
  model: choice,
  contextWindow,
  reasoningEffort,
  mode: choice,
  mcpServers,
  args,
  env,
  proxy,
  provider,
}
/** Native store location, e.g. { CLAUDE_CONFIG_DIR: '/home/me/.claude' }. */
const storage = Type.Record(Type.String(), absolutePath, { minProperties: 1, maxProperties: 1 })
// Each harness pins its own storage variable.
const perHarness = harnesses.map(harness => ({
  if: { properties: { tool: { const: harness.id } } },
  then: { properties: { storage: { type: 'object', propertyNames: { const: harness.storageKey } } } },
}))

/** A new session, which starts its own conversation. */
export const sessionInput = Type.Object(
  {
    name,
    rootDir,
    createDirectory: Type.Optional(Type.Boolean()),
    tool: harnessId,
    ...Type.Partial(Type.Object(launch)).properties,
    /** Fork: a new session from this one's settings, with a fresh conversation, in the
     * same directory or, given a branch, in a new Git worktree at `rootDir`. */
    fork: Type.Optional(Type.Object({ session: uuidSchema, branch: Type.Optional(text(256)) }, strict)),
  },
  strict,
)

/** What a session runs with. Each change is a new revision; a running driver
 * keeps the revision it started with until the session restarts. */
export const sessionConfig = Type.Object({ revision: Type.Integer({ minimum: 1 }), ...launch }, strict)

/** How messages from other sessions, channels and schedules reach a terminal:
 * typed in when the agent is idle, or held until you deliver them. */
const delivery = Type.Union([Type.Literal('auto'), Type.Literal('manual')])
/** The harness conversation ID to resume on start, or null to start fresh automatically. */
const conversationChoice = Type.Union([Type.String({ minLength: 1, maxLength: 128 }), Type.Null()])

/** Everything about a session you can edit, as Edit source shows it. */
export const sessionSettings = Type.Object(
  { name, tool: harnessId, rootDir, conversation: conversationChoice, delivery, ...launch },
  strict,
)

/** An edit names the revision it was based on; a concurrent edit is refused. */
export const sessionUpdate = Type.Object(
  { revision: Type.Integer({ minimum: 1 }), ...Type.Partial(sessionSettings).properties },
  { ...strict, minProperties: 2 },
)

/** One native conversation in a session's timeline. `tool` records which harness
 * owns it; `movedTo` names the session that resumed it since. */
const sessionConversation = Type.Object(
  {
    id: Type.String({ minLength: 1, maxLength: 128 }),
    tool: harnessId,
    startedAt: text(80),
    movedTo: Type.Union([Type.String(), Type.Null()]),
  },
  strict,
)

/** A session as its machine stores it. `conversation` is the active ID for `tool`
 * (or null to start fresh automatically). */
export const sessionRecord = Type.Object(
  {
    id: uuidSchema,
    name,
    tool: harnessId,
    rootDir: absolutePath,
    createdAt: text(80),
    lastConnectedAt: Type.Union([text(80), Type.Null()]),
    storage,
    delivery,
    config: sessionConfig,
    conversation: conversationChoice,
    conversations: Type.Array(sessionConversation, { minItems: 0, maxItems: 200 }),
  },
  { ...strict, allOf: perHarness },
)

export const acknowledgeInput = Type.Object({ completionId: Type.String({ pattern: '^[0-9a-f]{64}$' }) }, strict)
export const directoryQuery = Type.Object(
  {
    path: Type.String({
      maxLength: 4096,
      pattern: String.raw`^(?:|~|(?:~[\\/]|/|[A-Za-z]:[\\/])[^\u0000-\u001f\u007f]*)$`,
    }),
  },
  strict,
)

// Software ----------------------------------------------------------------------
export const softwareIds = ['bash', 'outpost-terminal', ...harnessIds, 'claude-agent-acp'] as const
const softwareId = Type.Enum(softwareIds)
export const installationInput = Type.Object(
  {
    software: Type.Optional(Type.Array(softwareId, { minItems: 1, maxItems: softwareIds.length, uniqueItems: true })),
  },
  strict,
)
