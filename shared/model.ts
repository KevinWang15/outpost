import type { Static } from 'typebox'
import type { SessionActivity } from './activity'
import { harnessDefinition, harnesses, type HarnessId } from './harnesses'
import { softwareIds } from './schemas'
import type * as schemas from './schemas'

// Inputs and stored records are derived from their validation schemas.
export type ExecutionEnvironment = Static<typeof schemas.environment>
export type TargetInput = Static<typeof schemas.targetInput>
export type OutboundEnrollmentInput = Static<typeof schemas.outboundEnrollment>
export type TargetUpdate = Static<typeof schemas.targetUpdate>
export type Target = Static<typeof schemas.targetRecord>
export const machineSetupLabels = {
  ssh: 'Connect over SSH',
  local: 'On the Outpost server',
  wsl: 'Local WSL',
  outbound: 'Run setup on the machine',
} as const satisfies Record<Target['kind'], string>

export type SessionInput = Static<typeof schemas.sessionInput>
export type SoftwareId = (typeof softwareIds)[number]
export type InstallationInput = Static<typeof schemas.installationInput>

/** A connection method currently available in "Add a machine", in wizard display order. */
export type MachineMethodOption =
  { kind: 'local' } | { kind: 'wsl'; distros: string[] } | { kind: 'ssh' } | { kind: 'outbound' }

export interface Environment {
  mode: 'local' | 'hosted'
  methods: MachineMethodOption[]
}

export type SessionUpdate = Static<typeof schemas.sessionUpdate>
type SessionConfig = Static<typeof schemas.sessionConfig>
/** What a session's coding tool starts with: its configuration, less the revision. */
export type LaunchSettings = Omit<SessionConfig, 'revision'>
export type SessionSettings = Static<typeof schemas.sessionSettings>
export type SessionRecord = Static<typeof schemas.sessionRecord>
type SessionStatus = 'ready' | 'attached' | 'detached' | 'stopped'
/** A conversation in a session's timeline. */
export interface Conversation {
  id: string
  tool: HarnessId
  startedAt: string
  /** The session that resumed this conversation since; it belongs there now. */
  movedTo: { id: string; name: string } | null
}
/** A session as Outpost shows it: its stored record and what runs it now. */
export interface Session extends Omit<SessionRecord, 'conversations'> {
  /** Remembered conversations across harnesses, oldest first. */
  conversations: Conversation[]
  status: SessionStatus
  /** What drives the current session now: a terminal, chat, or nothing. */
  driver: 'terminal' | 'chat' | null
  /** The configuration revision the running driver started with. */
  runningRevision: number | null
  activity: SessionActivity
  /** Number of non-empty pending prompts queued in this session's TODO list. */
  pendingPrompts?: number
}

/** Most recent real activity timestamp (`activity.updatedAt`), falling back to `lastConnectedAt`
 * only for sessions that have never recorded activity yet. */
export function sessionLastActivityAt(session: {
  lastConnectedAt?: string | null
  activity?: { updatedAt?: string | null } | null
}): string | null {
  return session.activity?.updatedAt ?? session.lastConnectedAt ?? null
}

/** Most recent usage timestamp for sorting sessions (most recently active first). */
export function sessionLastUsedAt(session: {
  lastConnectedAt?: string | null
  createdAt?: string | null
  activity?: { updatedAt?: string | null } | null
}): string {
  return sessionLastActivityAt(session) ?? session.createdAt ?? ''
}

/** Sort comparator ordering sessions most-recently-used first, tie-breaking by name. */
export function compareSessionsByRecency(
  a: {
    name: string
    lastConnectedAt?: string | null
    createdAt?: string | null
    activity?: { updatedAt?: string | null } | null
  },
  b: {
    name: string
    lastConnectedAt?: string | null
    createdAt?: string | null
    activity?: { updatedAt?: string | null } | null
  },
): number {
  const recency = sessionLastUsedAt(b).localeCompare(sessionLastUsedAt(a))
  if (recency !== 0) return recency
  return a.name.localeCompare(b.name)
}

export interface DirectorySuggestions {
  directories: string[]
  truncated: boolean
}

/** Core components required before a machine can run sessions. */
export const coreSoftware: readonly SoftwareId[] = ['bash', 'outpost-terminal']
/** Software that comes with the machine. Outpost never uses administrator rights, so
 * the execution account cannot install it: an administrator does. */
export const machineSoftware: readonly SoftwareId[] = ['bash']

/** Every software component Outpost inspects on a machine. */
export const allSoftware: readonly SoftwareId[] = softwareIds

/** Components installed when setting up a coding harness. */
export const harnessSoftware = (id: HarnessId): SoftwareId[] => {
  const adapter = harnessDefinition(id).chatAdapter
  return adapter ? [id, adapter] : [id]
}

/** Filter out bundled helper adapters when their parent harness is already listed. */
export const visibleSoftware = (ids: readonly SoftwareId[]): SoftwareId[] =>
  ids.filter(id => !harnesses.some(h => h.chatAdapter === id && ids.includes(h.id)))

/** Deduplicated software IDs ensured by a setup run: always core requirements, plus any requested items. */
export const setupTargets = (requested?: readonly SoftwareId[]): SoftwareId[] => [
  ...new Set<SoftwareId>([...coreSoftware, ...(requested ?? [])]),
]

const systemLabels: Record<string, string> = {
  bash: 'Bash',
  'outpost-terminal': 'Outpost machine service',
  'claude-agent-acp': 'Claude Code chat adapter',
}
/** Software as the interface names it. */
export const softwareLabel = (id: SoftwareId) => harnesses.find(harness => harness.id === id)?.label ?? systemLabels[id]
export interface SoftwareStatus {
  id: SoftwareId
  status: 'installed' | 'missing' | 'broken'
  path: string | null
  version: string | null
  detail: string | null
}
export interface Installation {
  id: string
  software: SoftwareId[]
  status: 'running' | 'succeeded' | 'failed'
  startedAt: string
  finishedAt: string | null
  exitCode: number | null
  error: string | null
}
export interface SoftwareReport {
  environment: ExecutionEnvironment
  checkedAt: string
  software: SoftwareStatus[]
  /** Optional non-blocking warnings about missing system capabilities. */
  warnings?: string[]
}
export type InstallationEvent =
  { type: 'output'; text: string } | { type: 'status' | 'complete'; installation: Installation }

export interface SessionTodoPrompt {
  id: string
  text: string
}

export interface SessionTodo {
  scratchpad: string
  prompts: SessionTodoPrompt[]
  updatedAt?: string
}

export interface SessionTodoInput {
  scratchpad: string
  prompts: SessionTodoPrompt[]
}

export function countPendingPrompts(prompts: readonly SessionTodoPrompt[]): number {
  return prompts.filter(prompt => prompt.text.trim().length > 0).length
}
