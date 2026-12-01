// Session operations on the machine: the registry plus what drives each
// session now. Creation is idempotent per request key; edits name the revision
// they were based on.
import { createHash, randomUUID } from 'node:crypto'
import { spawnSync } from 'node:child_process'
import { existsSync, mkdirSync, realpathSync, rmSync, statSync } from 'node:fs'
import { isAbsolute, resolve } from 'node:path'
import { argsSelectSession, nativeIdHint } from '../shared/harnesses'
import {
  compareSessionsByRecency,
  type Conversation,
  type Session,
  type LaunchSettings,
  type SessionInput,
  type SessionRecord,
  type SessionUpdate,
} from '../shared/model'
import { acknowledgeResting, restingActivity } from './activity'
import { driverStatus, request, stopDriver } from './drivers'
import { removeSessionFiles } from './files'
import { harness } from './harnesses'
import { which } from './launch'
import {
  changeRegistry,
  current,
  findConversationOwner,
  latestConversationFor,
  readRegistry,
  RegistryError,
  session as findSession,
  sessionStorageFor,
  switchConversation,
  withSessionLock,
  type Registry,
} from './registry'
import { chatSocket, expandHomePath, locked, now, statePath, terminalSocket, validateBashArgs } from './state'
import { Scan } from './stores'
import { sessionProxy } from './proxies'

async function describe(record: SessionRecord, registry: Registry): Promise<Session> {
  const { terminal, chat } = await driverStatus(record.id)
  const running = terminal ?? chat
  const conversations: Conversation[] = record.conversations.map(item => {
    const owner = item.movedTo ? registry.sessions.find(session => session.id === item.movedTo) : null
    return {
      id: item.id,
      tool: item.tool,
      startedAt: item.startedAt,
      movedTo: item.movedTo ? { id: item.movedTo, name: owner?.name ?? 'another session' } : null,
    }
  })
  return {
    ...record,
    conversation: current(record)?.id ?? null,
    conversations,
    status: running ? (running.clients ? 'attached' : 'detached') : record.lastConnectedAt ? 'stopped' : 'ready',
    driver: terminal ? 'terminal' : chat ? 'chat' : null,
    runningRevision: running?.revision ?? null,
    activity: running?.activity ?? restingActivity(record.id),
  }
}

export async function listSessions() {
  const registry = readRegistry()
  const sessions = await Promise.all(registry.sessions.map(record => describe(record, registry)))
  return sessions.sort(compareSessionsByRecency)
}

export async function getSession(id: unknown) {
  const registry = readRegistry()
  return describe(findSession(registry, id), registry)
}

function validLaunch({ env, args, mcpServers, proxy }: LaunchSettings) {
  if (proxy) sessionProxy(proxy)
  if (Buffer.byteLength(JSON.stringify({ env, args, mcpServers })) > 32 * 1024)
    throw new RegistryError('Environment variables, arguments and MCP servers must fit within 32 KiB.', 400)
  const problem = validateBashArgs(args)
  if (problem?.missing) throw new RegistryError('Bash is missing on this machine. Ask an administrator to install it.')
  if (problem?.error !== undefined)
    throw new RegistryError(`Invalid Bash argument syntax: ${problem.error}`, 400, { field: 'args' })
}

function uniqueName(registry: Registry, name: string, except?: string) {
  if (registry.sessions.some(item => item.id !== except && item.name.toLowerCase() === name.toLowerCase()))
    throw new RegistryError('A session with this name already exists on this machine. Choose another name.', 409, {
      field: 'name',
    })
}

function createWorktree(source: string, destination: string, branch: string) {
  const git = which('git')
  if (!git) throw new RegistryError('Git is missing on this machine. Install Git before forking a session.')
  if (existsSync(destination))
    throw new RegistryError('The worktree directory already exists. Choose a new directory.', 409, { field: 'rootDir' })
  const run = (...args: string[]) => {
    const result = spawnSync(git, ['-C', source, ...args], {
      encoding: 'utf8',
      timeout: 90_000,
      stdio: ['ignore', 'pipe', 'pipe'],
    })
    if (result.error)
      throw new RegistryError('Git worktree creation timed out. Check the machine before retrying.', 504)
    if (result.status !== 0)
      throw new RegistryError(
        `Could not create Git worktree: ${(result.stderr.trim() || result.stdout.trim()).slice(-4096)}`,
        409,
        { field: 'branch' },
      )
    return result.stdout.trim()
  }
  // --branch accepts checkout shorthand such as @{-1}; require a literal name.
  if (run('check-ref-format', '--branch', branch) !== branch)
    throw new RegistryError('Enter a literal new Git branch name.', 400, { field: 'branch' })
  run('worktree', 'add', '-b', branch, '--', destination, 'HEAD')
}

const launchKeys = ['instructions', 'model', 'mode', 'mcpServers', 'args', 'env', 'proxy'] as const
const launchOf = (source: Partial<LaunchSettings>): LaunchSettings => ({
  instructions: source.instructions?.trim() || null,
  model: source.model?.trim() || null,
  mode: source.mode?.trim() || null,
  mcpServers: source.mcpServers ?? {},
  args: source.args ?? '',
  env: source.env ?? {},
  proxy: source.proxy ?? null,
})

interface Creation {
  name: string
  rootDir: string
  createDirectory?: boolean
  tool: SessionInput['tool']
  launch: LaunchSettings
  conversation?: string
  storage?: Record<string, string>
  /** Fork: a new worktree for this branch from the source session's directory. */
  worktree?: { source: string; branch: string }
}

/** Serialize creations, without holding the registry lock through Git or CLI work. */
async function create(input: Creation, creationKey?: string): Promise<Session> {
  if (creationKey !== undefined && !/^[0-9a-f]{64}$/.test(creationKey))
    throw new RegistryError('Invalid creation request identity.', 400)
  const fingerprint = createHash('sha256').update(JSON.stringify(input)).digest('hex')
  return locked('creation', async () => {
    const before = readRegistry()
    const receipt = creationKey ? before.creations[creationKey] : undefined
    if (receipt) {
      if (receipt.fingerprint !== fingerprint)
        throw new RegistryError('This creation request was already used with different session settings.', 409)
      const existing = before.sessions.find(item => item.id === receipt.sessionId)
      if (!existing) throw new RegistryError('The session from this creation request has been deleted.', 410)
      return describe(existing, before)
    }
    const name = input.name.trim()
    uniqueName(before, name)
    validLaunch(input.launch)
    const path = expandHomePath(input.rootDir)
    if (!isAbsolute(path))
      throw new RegistryError('Root directory must be absolute or begin with ~/', 400, { field: 'rootDir' })
    const adapter = harness(input.tool)
    const environment = { ...(process.env as Record<string, string>), ...input.launch.env, ...(input.storage ?? {}) }
    const executable = which(adapter.command, environment.PATH)
    if (!executable)
      throw new RegistryError(
        `${adapter.command} is missing on this machine. Check Software on the machine page and your login PATH.`,
      )
    // A Git failure never allocates a conversation or a session.
    if (input.worktree) createWorktree(input.worktree.source, resolve(path), input.worktree.branch)
    if (input.createDirectory) mkdirSync(path, { recursive: true })
    if (!existsSync(path) || !statSync(path).isDirectory())
      throw new RegistryError(
        'The directory does not exist on this machine. Create it, or choose an existing one.',
        400,
        { code: 'directory-missing', field: 'rootDir' },
      )
    const root = realpathSync(path)
    let conversation: string | null = null
    let storage: Record<string, string>
    try {
      if (input.conversation) {
        const found = adapter.find(input.conversation, environment, root, new Scan())
        if (!found)
          throw new RegistryError('The conversation was not found on this machine. Search again to refresh it.')
        if (!found.root || realpathSync(found.root) !== root)
          throw new RegistryError('Use the conversation’s working directory when linking it to a session.', 400)
        conversation = found.id
        storage = found.storage
      } else {
        storage = adapter.storage(adapter.home(environment, root))
        conversation = argsSelectSession(input.tool, input.launch.args)
          ? null
          : await adapter.create(root, environment, executable)
      }
    } catch (error) {
      if (input.worktree)
        throw new RegistryError(`Worktree created at ${root}, but session creation failed: ${(error as Error).message}`)
      throw error
    }
    const record: SessionRecord = {
      id: randomUUID(),
      name,
      tool: input.tool,
      rootDir: root,
      createdAt: now(),
      lastConnectedAt: null,
      storage,
      delivery: 'auto',
      config: { revision: 1, ...input.launch },
      conversation,
      conversations: conversation ? [{ id: conversation, tool: input.tool, startedAt: now(), movedTo: null }] : [],
    }
    return changeRegistry(registry => {
      // Re-check after slow external work; never overwrite concurrent changes.
      uniqueName(registry, name)
      if (
        conversation &&
        findConversationOwner(registry.sessions, record.tool, Object.values(storage)[0], conversation)
      )
        throw new RegistryError('This conversation already has an Outpost session on this machine.', 409)
      registry.sessions.push(record)
      if (creationKey) registry.creations[creationKey] = { fingerprint, sessionId: record.id }
      return record
    }).then(async created => describe(created, readRegistry()))
  })
}

export async function createSession(input: SessionInput, creationKey?: string) {
  // A fork starts from another session on this machine with its own conversation and,
  // given a branch, its own Git worktree made from the source's directory.
  let worktree: Creation['worktree']
  if (input.fork) {
    if (input.conversation !== undefined) throw new RegistryError('A fork starts its own conversation.', 400)
    const source = findSession(readRegistry(), input.fork.session)
    const branch = input.fork.branch
    if (branch !== undefined && (!branch || branch !== branch.trim() || branch.length > 256))
      throw new RegistryError('Enter a valid new Git branch name.', 400, { field: 'branch' })
    if (branch) worktree = { source: source.rootDir, branch }
  }
  return create(
    {
      name: input.name,
      rootDir: input.rootDir,
      createDirectory: worktree ? undefined : input.createDirectory,
      tool: input.tool,
      launch: launchOf(input),
      conversation: input.conversation,
      storage: input.storage,
      ...(worktree ? { worktree } : {}),
    },
    creationKey,
  )
}

/** Edit a session. Name and delivery apply at once; harness, directory, conversation
 * and launch settings apply when the session next starts. */
export async function updateSession(id: unknown, update: SessionUpdate) {
  let resolvedRootDir: string | undefined
  if (update.rootDir !== undefined) {
    const expanded = expandHomePath(update.rootDir)
    if (!isAbsolute(expanded))
      throw new RegistryError('Root directory must be absolute or begin with ~/', 400, { field: 'rootDir' })
    if (!existsSync(expanded) || !statSync(expanded).isDirectory())
      throw new RegistryError('Root directory does not exist.', 400, { field: 'rootDir' })
    resolvedRootDir = realpathSync(expanded)
  }
  const record = await changeRegistry(registry => {
    const record = findSession(registry, id)
    if (record.config.revision !== update.revision)
      throw new RegistryError('This session changed; review the new settings.', 409)
    if (update.name !== undefined) {
      uniqueName(registry, update.name.trim(), record.id)
      record.name = update.name.trim()
    }
    if (update.delivery !== undefined) record.delivery = update.delivery

    const { revision, ...currentLaunch } = record.config
    const launch = launchOf({ ...currentLaunch, ...pick(update, launchKeys) })
    const launchChanged = JSON.stringify(launch) !== JSON.stringify(launchOf(currentLaunch))
    if (launchChanged) validLaunch(launch)

    const previousTool = record.tool
    const nextTool = update.tool ?? record.tool
    const toolChanged = nextTool !== previousTool
    const nextRootDir = resolvedRootDir ?? record.rootDir
    const rootDirChanged = nextRootDir !== record.rootDir
    const previousConversation = current(record)?.id ?? null

    if (toolChanged) record.tool = nextTool
    record.rootDir = nextRootDir

    const nextAdapter = harness(nextTool)
    const storageKey = nextAdapter.definition.storageKey
    if (toolChanged || launch.env[storageKey] !== currentLaunch.env[storageKey]) {
      const env = { ...(process.env as Record<string, string>), ...launch.env }
      record.storage = nextAdapter.storage(nextAdapter.home(env, nextRootDir))
    }

    const nextConversation =
      update.conversation !== undefined
        ? update.conversation
        : toolChanged
          ? (latestConversationFor(record, nextTool)?.id ?? null)
          : previousConversation

    if (nextConversation !== null && !nextAdapter.validId(nextConversation))
      throw new RegistryError(
        `Invalid conversation ID for ${nextAdapter.definition.label}: expected ${nativeIdHint(nextTool)}.`,
        400,
      )

    const conversationChanged = nextConversation !== previousConversation
    if (nextConversation === null) {
      record.conversation = null
    } else if (conversationChanged || toolChanged) {
      switchConversation(registry, record.id, nextConversation)
    }

    // Any change that affects how the process starts bumps the revision so a running
    // session knows it needs a restart to take effect.
    if (toolChanged || rootDirChanged || launchChanged || conversationChanged) {
      record.config = { revision: revision + 1, ...launch }
    }
    return record
  })
  return describe(record, readRegistry())
}

function pick<T extends object, K extends keyof T>(value: T, keys: readonly K[]) {
  return Object.fromEntries(keys.filter(key => value[key] !== undefined).map(key => [key, value[key]])) as Pick<T, K>
}

/** Make an earlier conversation current; it is resumed at the next start.
 * With `reclaim: true`, a conversation that moved to another stopped session
 * can be moved back here. Switching to a conversation from an earlier harness
 * also switches the session back to that harness. */
export async function switchSession(id: unknown, conversation: unknown, options: { reclaim?: boolean } = {}) {
  return withSessionLock(id, async () => {
    const { terminal, chat } = await driverStatus(String(id))
    if (terminal || chat) throw new RegistryError('Stop the session before switching its conversation.')
    if (options.reclaim) {
      const snapshot = readRegistry()
      const currentRecord = findSession(snapshot, id)
      const entry = currentRecord.conversations.find(item => item.id === conversation)
      if (entry) {
        const storageHome = sessionStorageFor(currentRecord, entry.tool)
        const holder = findConversationOwner(snapshot.sessions, entry.tool, storageHome, entry.id, currentRecord.id)
        if (holder) {
          const holderDriver = await driverStatus(holder.id)
          if (holderDriver.terminal || holderDriver.chat)
            throw new RegistryError(`Stop "${holder.name}" before moving this conversation back here.`, 409)
        }
      }
    }
    const record = await changeRegistry(registry => {
      const record = findSession(registry, id)
      const entry = record.conversations.find(item => item.id === conversation)
      if (!entry) throw new RegistryError('This conversation is not in the session.', 404)
      if (entry.movedTo && !options.reclaim) throw new RegistryError('This conversation moved to another session.')
      if (entry.tool !== record.tool) {
        record.tool = entry.tool
        const adapter = harness(entry.tool)
        record.storage = adapter.storage(sessionStorageFor(record, entry.tool))
        record.config = { ...record.config, revision: record.config.revision + 1 }
      }
      switchConversation(registry, record.id, entry.id)
      return record
    })
    return describe(record, readRegistry())
  })
}

/** Allocate and select a brand-new conversation for a stopped session. */
export async function newSessionConversation(id: unknown) {
  return withSessionLock(id, async record => {
    const { terminal, chat } = await driverStatus(record.id)
    if (terminal || chat) throw new RegistryError('Stop the session before starting a new conversation.')
    const adapter = harness(record.tool)
    const environment = {
      ...(process.env as Record<string, string>),
      ...record.config.env,
      ...record.storage,
    }
    const executable = which(adapter.command, environment.PATH)
    if (!executable)
      throw new RegistryError(
        `${adapter.command} is missing on this machine. Check Software on the machine page and your login PATH.`,
      )
    const conversation = await adapter.create(record.rootDir, environment, executable)
    const updated = await changeRegistry(registry => {
      const latest = findSession(registry, record.id)
      // A tool that names its conversation itself gets a new one when it next starts.
      if (conversation) switchConversation(registry, latest.id, conversation)
      else latest.conversation = null
      return latest
    })
    return describe(updated, readRegistry())
  })
}

export async function deleteSession(id: unknown) {
  return withSessionLock(id, async () => {
    const { terminal, chat } = await driverStatus(String(id))
    if (terminal || chat) throw new RegistryError('Stop the session or exit the coding tool before deleting it.')
    const record = await changeRegistry(registry => {
      const record = findSession(registry, id)
      registry.sessions = registry.sessions.filter(item => item !== record)
      // Reconcile any conversations in surviving sessions that pointed to the deleted session.
      const orphaned = new Map<
        string,
        Array<{ session: SessionRecord; entry: SessionRecord['conversations'][number]; isCurrent: boolean }>
      >()
      for (const other of registry.sessions) {
        const active = current(other)
        for (const entry of other.conversations) {
          if (entry.movedTo !== record.id) continue
          const storage = sessionStorageFor(other, entry.tool)
          const k = JSON.stringify([entry.tool, storage, entry.id])
          const list = orphaned.get(k) ?? []
          list.push({ session: other, entry, isCurrent: active?.id === entry.id && entry.tool === other.tool })
          orphaned.set(k, list)
        }
      }
      for (const refs of orphaned.values()) {
        const sample = refs[0]!
        const sampleStorage = sessionStorageFor(sample.session, sample.entry.tool)
        const activeHolder = findConversationOwner(registry.sessions, sample.entry.tool, sampleStorage, sample.entry.id)
        if (activeHolder) {
          for (const ref of refs) ref.entry.movedTo = activeHolder.id
          continue
        }
        // Restore ownership to the single best surviving session (preferring one whose current conversation it is).
        refs.sort((a, b) => {
          if (a.isCurrent !== b.isCurrent) return a.isCurrent ? -1 : 1
          return b.entry.startedAt.localeCompare(a.entry.startedAt)
        })
        const [winner, ...rest] = refs
        winner!.entry.movedTo = null
        for (const ref of rest) ref.entry.movedTo = winner!.session.id
      }
      return record
    })
    for (const path of [
      terminalSocket(record.id),
      chatSocket(record.id),
      `logs/${record.id}.log`,
      `logs/${record.id}.chat.log`,
      `activity/${record.id}.json`,
      `deliveries/${record.id}.json`,
      `clipboard/${record.id}`,
    ])
      rmSync(statePath(path), { recursive: true, force: true })
    await removeSessionFiles(record.id)
  })
}

export async function terminateSession(id: unknown) {
  return withSessionLock(id, async record => {
    await stopDriver(record.id)
    return getSession(record.id)
  })
}

export async function acknowledgeSession(id: unknown, completionId: unknown) {
  if (typeof completionId !== 'string' || !/^[0-9a-f]{64}$/.test(completionId))
    throw new RegistryError('Invalid completion ID', 400)
  const record = findSession(readRegistry(), id)
  const { terminal, chat } = await driverStatus(record.id)
  if (terminal) await request(terminalSocket(record.id), { type: 'acknowledge', completionId })
  else if (chat) await request(chatSocket(record.id), { type: 'seen', completionId })
  else acknowledgeResting(record.id, completionId)
  return getSession(record.id)
}

export const touchSession = (id: string) =>
  changeRegistry(registry => {
    findSession(registry, id).lastConnectedAt = now()
  })
