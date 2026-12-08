// A session's settings as forms edit them, shared by the web's dialogs and Outpost
// Desktop: a draft of the launch settings, checks that say in words what is wrong, and
// what an edit changes. Both check what they send the same way; the server validates again.
import { Value } from 'typebox/value'
import { harnessIds, harnessLabel, nativeIdHint, validNativeId } from './harnesses'
import type { LaunchSettings, Session, SessionInput, SessionSettings, SessionUpdate } from './model'
import { sessionSettings } from './schemas'
import { errorField, FieldError } from './errors'

/** A form's copy of launch settings: text as typed, environment as rows. */
export interface LaunchDraft {
  instructions: string
  model: string
  mode: string
  /** The mcpServers JSON object, or empty for none. */
  servers: string
  args: string
  env: EnvRow[]
  /** The machine proxy's ID, or empty for none. */
  proxy: string
  /** The machine 3rd-party provider's ID, or empty for none. */
  provider: string
}
interface EnvRow {
  /** Identifies the row while it is edited; never sent. */
  id: number
  name: string
  value: string
}
/** A draft as a form outside the web holds it: the same, without row identities. */
type LaunchDraftValues = Omit<LaunchDraft, 'env'> & { env: readonly Pick<EnvRow, 'name' | 'value'>[] }

let nextRow = 0
export const envRow = (name = '', value = ''): EnvRow => ({ id: nextRow++, name, value })

export const launchDraft = (settings?: LaunchSettings): LaunchDraft => ({
  instructions: settings?.instructions ?? '',
  model: settings?.model ?? '',
  mode: settings?.mode ?? '',
  servers: settings && Object.keys(settings.mcpServers).length ? JSON.stringify(settings.mcpServers, null, 2) : '',
  args: settings?.args ?? '',
  env: Object.entries(settings?.env ?? {}).map(([name, value]) => envRow(name, value)),
  proxy: settings?.proxy ?? '',
  provider: settings?.provider ?? '',
})

/** The settings a draft holds. Throws when the form cannot express them. */
export function readDraft(draft: LaunchDraftValues): LaunchSettings {
  const names = draft.env.map(row => row.name)
  if (new Set(names).size !== names.length) throw new FieldError('Environment variable names must be unique.', 'env')
  let mcpServers: LaunchSettings['mcpServers'] = {}
  if (draft.servers.trim())
    try {
      mcpServers = JSON.parse(draft.servers)
    } catch (error) {
      throw new FieldError(`MCP servers are not valid JSON: ${(error as Error).message}`, 'mcpServers')
    }
  return {
    instructions: draft.instructions.trim() || null,
    model: draft.model.trim() || null,
    mode: draft.mode.trim() || null,
    mcpServers,
    args: draft.args,
    env: Object.fromEntries(draft.env.map(row => [row.name, row.value])),
    proxy: draft.proxy || null,
    provider: draft.provider || null,
  }
}

const hints: Record<string, string> = {
  name: 'name is 1 to 80 characters, not only spaces',
  tool: `tool is one of ${harnessIds.join(', ')}`,
  rootDir: 'rootDir is an absolute or ~/ directory path',
  conversation: 'conversation is a harness conversation ID string, or null to start fresh',
  delivery: 'delivery is "auto" or "manual"',
  instructions: 'instructions is text up to 32,000 characters, or null',
  model: 'model is the coding tool’s name for a model, or null',
  mode: 'mode is the coding tool’s name for a mode, or null',
  args: 'args is one string of Bash arguments',
  env: 'env maps variable names (letters, digits and _) to string values',
  mcpServers: 'mcpServers maps names (letters, digits, _ and -; not “outpost”, Outpost’s own) to servers, at most 16',
  proxy: "proxy is the ID of one of this machine's proxies, or null for none",
  provider: "provider is the ID of one of this machine's 3rd-party providers, or null for none",
}

/** What is wrong with session settings, in words and naming the field, or null when
 * they are valid. */
function settingsProblem(value: unknown): FieldError | null {
  const problem = settingsWords(value)
  if (!problem) return null
  const [message, field] = problem
  return new FieldError(message, errorField(field) ? field : undefined)
}

function settingsWords(value: unknown): [message: string, field?: string] | null {
  if (Value.Check(sessionSettings, value)) {
    const settings = value as SessionSettings
    if (settings.conversation !== null && !validNativeId(settings.tool, settings.conversation))
      return [
        `Invalid conversation ID for ${harnessLabel(settings.tool)}: expected ${nativeIdHint(settings.tool)}.`,
        'conversation',
      ]
    return null
  }
  // Unions report every branch they tried; skip those summaries.
  const errors = Value.Errors(sessionSettings, value).filter(item => !['anyOf', 'boolean'].includes(item.keyword))
  const error = errors[0]
  if (!error) return ['These settings are not valid.']
  const [field, server] = error.instancePath.split('/').slice(1)
  if (!field) {
    const params = error.params as { additionalProperties?: string[]; requiredProperties?: string[] }
    if (params.additionalProperties)
      return [
        `Unknown setting ${params.additionalProperties.join(', ')}. The settings are ${Object.keys(hints).join(', ')}.`,
      ]
    if (params.requiredProperties) return [`Missing setting ${params.requiredProperties.join(', ')}.`]
    return ['The settings must be one JSON object.']
  }
  if (field === 'mcpServers' && server) {
    const detail = errors.find(
      item => item.instancePath.startsWith(`/mcpServers/${server}/`) && !['const', 'required'].includes(item.keyword),
    )
    return [
      `MCP server ${server} needs a "command" (with optional "args" and "env"), or "type": "http" with a "url" and optional "headers".` +
        (detail
          ? ` Its ${detail.instancePath.split('/').slice(3).join('.')} ${detail.keyword === 'pattern' ? 'is not valid' : detail.message}.`
          : ''),
      field,
    ]
  }
  return [`Invalid ${field}: ${hints[field] ?? error.message}.`, field]
}

/** Settings from Edit source, checked. */
export function parseSource(text: string): SessionSettings {
  let value: unknown
  try {
    value = JSON.parse(text)
  } catch (error) {
    throw new Error(`This is not valid JSON: ${(error as Error).message}`, { cause: error })
  }
  const problem = settingsProblem(value)
  if (problem) throw problem
  return value as SessionSettings
}

/** A session's settings, as Edit session shows them. */
export const settingsOf = ({
  name,
  tool,
  rootDir,
  conversation,
  delivery,
  config: { revision: _, ...launch },
}: Session): SessionSettings => ({ name, tool, rootDir, conversation, delivery, ...launch })

/** A form's settings: its fields and its launch draft, checked. Throws with what is wrong. */
export function formSettings(
  fields: Pick<SessionSettings, 'name' | 'tool' | 'rootDir' | 'conversation' | 'delivery'>,
  draft: LaunchDraftValues,
): SessionSettings {
  const settings = { ...fields, ...readDraft(draft) }
  const problem = settingsProblem(settings)
  if (problem) throw problem
  return settings
}

/** Settings that apply only when the coding tool next starts; the name and delivery apply at once. */
const restartKeys = new Set<keyof SessionSettings>([
  'tool',
  'rootDir',
  'conversation',
  'instructions',
  'model',
  'mode',
  'mcpServers',
  'args',
  'env',
  'proxy',
  'provider',
])

/** What saving `settings` changes on `session`: the update to send, null when nothing
 * changed, and whether its coding tool must restart for the change to apply. */
export function settingsChange(session: Session, settings: SessionSettings) {
  const before = settingsOf(session)
  const update: SessionUpdate = { revision: session.config.revision }
  let restart = false
  for (const key of Object.keys(settings) as (keyof SessionSettings)[])
    if (JSON.stringify(settings[key]) !== JSON.stringify(before[key])) {
      Object.assign(update, { [key]: settings[key] })
      if (restartKeys.has(key)) restart = true
    }
  return Object.keys(update).length > 1 ? { update, restart } : { update: null, restart: false }
}

/** What the fork forms on the web and in Outpost Desktop say. */
export const forkDescription =
  'A new session with the same machine, coding tool, directory and launch settings, and a fresh conversation.'
export const forkBranchHint =
  'Leave it empty to work in the same directory. A branch gives the fork its own Git worktree, ' +
  "from the source directory's current commit; uncommitted changes stay in the source."

/** A fork's suggested name: `name (fork)`, then `name (fork 2)`, … until no session
 * in `taken` has it, ignoring case as the machine does, within 80 characters. */
export function forkName(name: string, taken: readonly string[]) {
  const used = new Set(taken.map(item => item.toLowerCase()))
  for (let n = 1; ; n++) {
    const suffix = n === 1 ? ' (fork)' : ` (fork ${n})`
    const candidate =
      [...name]
        .slice(0, 80 - suffix.length)
        .join('')
        .trimEnd() + suffix
    if (!used.has(candidate.toLowerCase())) return candidate
  }
}

/** A fork's suggested worktree: the source directory with the branch, in dash case,
 * after it: `~/app` and `feature/NewLogin` give `~/app-feature-new-login`. */
export function worktreePath(root: string, branch: string) {
  const suffix = branch
    .trim()
    .replace(/([a-z0-9])([A-Z])/g, '$1-$2')
    .replace(/([A-Z])([A-Z][a-z])/g, '$1-$2')
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]+/gu, '-')
    .replace(/^-+|-+$/g, '')
  return suffix ? `${root.replace(/\/+$/, '') || '/'}-${suffix}` : ''
}

/** A new session's input from a form, checked as an edit is. Throws with what is wrong. */
export function newSessionInput(
  fields: Pick<SessionInput, 'name' | 'tool' | 'rootDir' | 'createDirectory' | 'fork'>,
  draft: LaunchDraftValues,
): SessionInput {
  const launch = readDraft(draft)
  const problem = settingsProblem({
    name: fields.name,
    tool: fields.tool,
    rootDir: fields.rootDir,
    conversation: null,
    delivery: 'auto',
    ...launch,
  })
  if (problem) throw problem
  return { ...fields, ...launch }
}
