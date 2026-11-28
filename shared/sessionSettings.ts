// A session's settings as forms edit them, shared by the web's dialogs and Outpost
// Desktop: a draft of the launch settings, checks that say in words what is wrong, and
// what an edit changes. Both check what they send the same way; the server validates again.
import { Value } from 'typebox/value'
import { harnessIds, harnessLabel, nativeIdHint, validNativeId } from './harnesses'
import type { LaunchSettings, Session, SessionInput, SessionSettings, SessionUpdate } from './model'
import { sessionSettings } from './schemas'

/** A form's copy of launch settings: text as typed, environment as rows. */
export interface LaunchDraft {
  instructions: string
  model: string
  mode: string
  /** The mcpServers JSON object, or empty for none. */
  servers: string
  args: string
  env: EnvRow[]
}
interface EnvRow {
  /** Identifies the row while it is edited; never sent. */
  id: number
  name: string
  value: string
}
/** A draft as a form outside the web holds it: the same, without row identities. */
export type LaunchDraftValues = Omit<LaunchDraft, 'env'> & { env: readonly Pick<EnvRow, 'name' | 'value'>[] }

let nextRow = 0
export const envRow = (name = '', value = ''): EnvRow => ({ id: nextRow++, name, value })

export const launchDraft = (settings?: LaunchSettings): LaunchDraft => ({
  instructions: settings?.instructions ?? '',
  model: settings?.model ?? '',
  mode: settings?.mode ?? '',
  servers: settings && Object.keys(settings.mcpServers).length ? JSON.stringify(settings.mcpServers, null, 2) : '',
  args: settings?.args ?? '',
  env: Object.entries(settings?.env ?? {}).map(([name, value]) => envRow(name, value)),
})

/** The settings a draft holds. Throws when the form cannot express them. */
export function readDraft(draft: LaunchDraftValues): LaunchSettings {
  const names = draft.env.map(row => row.name)
  if (new Set(names).size !== names.length) throw new Error('Environment variable names must be unique.')
  let mcpServers: LaunchSettings['mcpServers'] = {}
  if (draft.servers.trim())
    try {
      mcpServers = JSON.parse(draft.servers)
    } catch (error) {
      throw new Error(`MCP servers are not valid JSON: ${(error as Error).message}`, { cause: error })
    }
  return {
    instructions: draft.instructions.trim() || null,
    model: draft.model.trim() || null,
    mode: draft.mode.trim() || null,
    mcpServers,
    args: draft.args,
    env: Object.fromEntries(draft.env.map(row => [row.name, row.value])),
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
}

/** What is wrong with session settings, in words, or null when they are valid. */
export function settingsProblem(value: unknown): string | null {
  if (Value.Check(sessionSettings, value)) {
    const settings = value as SessionSettings
    if (settings.conversation !== null && !validNativeId(settings.tool, settings.conversation))
      return `Invalid conversation ID for ${harnessLabel(settings.tool)}: expected ${nativeIdHint(settings.tool)}.`
    return null
  }
  // Unions report every branch they tried; skip those summaries.
  const errors = Value.Errors(sessionSettings, value).filter(item => !['anyOf', 'boolean'].includes(item.keyword))
  const error = errors[0]
  if (!error) return 'These settings are not valid.'
  const [field, server] = error.instancePath.split('/').slice(1)
  if (!field) {
    const params = error.params as { additionalProperties?: string[]; requiredProperties?: string[] }
    if (params.additionalProperties)
      return `Unknown setting ${params.additionalProperties.join(', ')}. The settings are ${Object.keys(hints).join(', ')}.`
    if (params.requiredProperties) return `Missing setting ${params.requiredProperties.join(', ')}.`
    return 'The settings must be one JSON object.'
  }
  if (field === 'mcpServers' && server) {
    const detail = errors.find(
      item => item.instancePath.startsWith(`/mcpServers/${server}/`) && !['const', 'required'].includes(item.keyword),
    )
    return (
      `MCP server ${server} needs a "command" (with optional "args" and "env"), or "type": "http" with a "url" and optional "headers".` +
      (detail
        ? ` Its ${detail.instancePath.split('/').slice(3).join('.')} ${detail.keyword === 'pattern' ? 'is not valid' : detail.message}.`
        : '')
    )
  }
  return `Invalid ${field}: ${hints[field] ?? error.message}.`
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
  if (problem) throw new Error(problem)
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
  if (problem) throw new Error(problem)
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

/** A new session's input from a form, checked as an edit is. Throws with what is wrong. */
export function newSessionInput(
  fields: Pick<SessionInput, 'name' | 'tool' | 'rootDir' | 'createDirectory' | 'conversation' | 'storage'>,
  draft: LaunchDraftValues,
): SessionInput {
  const launch = readDraft(draft)
  const problem = settingsProblem({
    name: fields.name,
    tool: fields.tool,
    rootDir: fields.rootDir,
    conversation: fields.conversation ?? null,
    delivery: 'auto',
    ...launch,
  })
  if (problem) throw new Error(problem)
  return { ...fields, ...launch }
}
