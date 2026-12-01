// Child-process adapter for V3's shared protocol and account services. Stdin/stdout
// are private inherited pipes. Credentials stay here and never enter the terminal grid.
import { createInterface } from 'node:readline'
import { join } from 'node:path'
import { mkdir } from 'node:fs/promises'
import { randomUUID } from 'node:crypto'
import {
  desktopSessionId,
  parseDesktopEntry,
  validDesktopId,
  type DesktopSessionChoice,
  type DesktopSessionReference,
} from '../../shared/desktopAuth'
import { harnessIds, harnessLabel, previewStartCommand } from '../../shared/harnesses'
import {
  defaultNoProxy,
  proxyDefaultPorts,
  proxyFormInput,
  proxyProblem,
  proxySummary,
  proxyTestMessage,
} from '../../shared/proxies'
import { softwareLabel, type Session, type SessionSettings } from '../../shared/model'
import { uuidRegexCaseInsensitive } from '../../shared/schemas'
import { serverOrigin } from '../../shared/serverOrigin'
import {
  formSettings,
  launchDraft,
  newSessionInput,
  parseSource,
  readDraft,
  settingsChange,
  settingsOf,
} from '../../shared/sessionSettings'
import { errorMessage, type EditForm, type HelperCommand } from './helper-protocol'
import { PaneRegistry } from './pane-session'
import { Preferences } from './preferences'
import { RecentSessions } from './recent-sessions'
import { ServerAccounts } from './server-accounts'
import { ServerTrust } from './server-trust'
import { shellProfiles } from './shell-profiles'
import { errorDetails } from '../../shared/errors'

const dir = process.argv[2]
let closing = false
const emit = (event: string, payload: object = {}) => {
  if (!closing) process.stdout.write(JSON.stringify({ event, ...payload }) + '\n')
}
const pending = new Set<Promise<unknown>>()
function run(work: Promise<unknown>, context: object = {}) {
  const task = work.catch(error => {
    if (closing) console.error(errorMessage(error))
    else {
      emit('error', { ...context, message: errorMessage(error), ...errorDetails(error) })
    }
  })
  pending.add(task)
  void task.finally(() => pending.delete(task))
}

const prompts = new Map<number, (answer: boolean) => void>()
let serial = 0
const trust = new ServerTrust(
  join(dir, 'server-trust.json'),
  origin =>
    new Promise(resolve => {
      if (closing) return resolve(false)
      const id = ++serial
      prompts.set(id, resolve)
      emit('trust', { id, origin })
    }),
)
const accounts = new ServerAccounts(join(dir, 'server-logins.json'), trust, {
  openBrowser: async url => {
    emit('browser', { url })
  },
  changed: () => snapshot(),
  accountRemoved: removeAccount,
  failed: error => emit('error', { message: error.message }),
})
const recent = new RecentSessions(join(dir, 'recent-sessions.json'))
const prefs = new Preferences(join(dir, 'preferences.json'))
const profiles = shellProfiles()
let catalogue: DesktopSessionChoice[] = []
/** Sessions open in Edit session, by pane, as the form loaded them: saving changes what
 * the form showed, against that revision, as the web's dialog does. */
const editing = new Map<number, Session>()
/** A form's fields as the settings take them: name and directory trimmed, as on the web. */
const trimmed = <T extends { name: string; rootDir: string }>(fields: T) => ({
  ...fields,
  name: fields.name.trim(),
  rootDir: fields.rootDir.trim(),
})
/** Edit session's fields as the settings take them; an empty conversation starts fresh. */
const editFields = <T extends Omit<EditForm, 'draft'>>(fields: T) => ({
  ...trimmed(fields),
  conversation: fields.conversation.trim() || null,
})
/** Settings as Edit session's form shows them: its fields and launch draft. */
function formOf(settings: SessionSettings) {
  const { env, ...draft } = launchDraft(settings)
  return {
    name: settings.name,
    tool: settings.tool,
    rootDir: settings.rootDir,
    conversation: settings.conversation ?? '',
    delivery: settings.delivery,
    draft: { ...draft, env: env.map(({ name, value }) => ({ name, value })) },
  }
}
let listing: AbortController | undefined

const ownsSession = (ref: DesktopSessionReference) => accounts.hasAccount(ref.server, ref.accountId)
const effectiveLastUsedAt = (session: DesktopSessionChoice) =>
  Math.max(session.lastUsedAt ?? 0, recent.get(session.id)?.lastConnectedAt ?? 0)
const snapshot = () =>
  emit('accounts', {
    ...accounts.snapshot(),
    recent: recent.list(ownsSession),
    sessions: catalogue
      .filter(ownsSession)
      .map(session => ({ ...session, lastUsedAt: effectiveLastUsedAt(session) }))
      .sort((a, b) => b.lastUsedAt - a.lastUsedAt || a.title.localeCompare(b.title)),
  })

const refresh = async () => {
  if (closing) return
  listing?.abort()
  const controller = (listing = new AbortController())
  await accounts.refresh()
  await accounts.sessions(
    controller.signal,
    data => {
      catalogue = data.sessions
      snapshot()
      if (data.errors.length) emit('error', { message: data.errors.join('\n') })
    },
    catalogue,
  )
}

const panes = new PaneRegistry({
  emit,
  nextId: () => ++serial,
  closing: () => closing,
  ownsSession,
  launch: (ref, signal) => accounts.launch(ref, signal),
  scrollback: () => prefs.scrollback,
  knownTool: key => (catalogue.find(session => session.id === key) ?? recent.get(key))?.tool,
  rememberSession: entry => run(recent.remember(entry).then(snapshot)),
})

interface TrackedLookup {
  origin: string
  accountId: string
  controller: AbortController
}
const creations = new Map<number, { origin: string; accountId: string; key: string; id: string }>()
const targetLookups = new Map<number, TrackedLookup>()
const optionLookups = new Map<number, TrackedLookup>()
const directoryLookups = new Map<number, TrackedLookup>()

function startLookup(map: Map<number, TrackedLookup>, window: number, origin: string, accountId: string) {
  map.get(window)?.controller.abort()
  const entry: TrackedLookup = { origin, accountId, controller: new AbortController() }
  map.set(window, entry)
  return entry
}

function finishLookup(map: Map<number, TrackedLookup>, window: number, entry: TrackedLookup) {
  if (map.get(window) === entry) map.delete(window)
}

function abortAllLookups(filter?: (entry: TrackedLookup) => boolean) {
  for (const map of [targetLookups, optionLookups, directoryLookups]) {
    for (const [window, entry] of map) {
      if (filter && !filter(entry)) continue
      entry.controller.abort()
      map.delete(window)
    }
  }
}

async function removeAccount(origin: string, accountId: string) {
  const keep = (ref: DesktopSessionReference) => ref.server !== origin || ref.accountId !== accountId
  listing?.abort()
  catalogue = catalogue.filter(keep)
  for (const [window, item] of creations) {
    if (item.origin === origin && item.accountId === accountId) creations.delete(window)
  }
  abortAllLookups(entry => entry.origin === origin && entry.accountId === accountId)
  panes.removeAccount(keep)
  await recent.retain(keep)
}

async function openSessionCommand(c: Extract<HelperCommand, { op: 'openSession' }>) {
  const sessionId = typeof c.sessionId === 'string' ? c.sessionId.trim() : ''
  if (!uuidRegexCaseInsensitive.test(sessionId)) throw new Error('Invalid open-session request.')
  let preferredOrigin: string | undefined
  if (typeof c.origin === 'string' && c.origin.trim()) {
    try {
      preferredOrigin = serverOrigin(c.origin)
    } catch {
      preferredOrigin = undefined
    }
  }
  const targetId = typeof c.targetId === 'string' && c.targetId.trim() ? c.targetId.trim() : undefined
  const paneServer = typeof c.paneServer === 'string' && c.paneServer.trim() ? c.paneServer.trim() : undefined
  const signedIn = accounts.snapshot().accounts
  // Fast path: outbound-enrolled machine told us its exact Outpost server origin and target ID.
  if (preferredOrigin && targetId) {
    const account = signedIn.find(entry => entry.origin === preferredOrigin)
    if (account) {
      try {
        const launch = await accounts.launch({
          server: preferredOrigin,
          accountId: account.account.id,
          targetId,
          sessionId,
        })
        await panes.attach(launch, c.window)
        void refresh().catch(() => {})
        return
      } catch {
        // Fall through to catalogue discovery across all signed-in servers.
      }
    }
  }
  const findMatch = () => {
    const matches = catalogue.filter(item => item.sessionId === sessionId && ownsSession(item))
    if (!matches.length) return undefined
    if (preferredOrigin) {
      const byOrigin = matches.find(item => item.server === preferredOrigin)
      if (byOrigin) return byOrigin
    }
    if (paneServer) {
      const byPaneServer = matches.find(item => item.server === paneServer)
      if (byPaneServer) return byPaneServer
    }
    if (targetId) {
      const byTarget = matches.find(item => item.targetId === targetId)
      if (byTarget) return byTarget
    }
    return matches[0]
  }
  let match = findMatch()
  if (!match) {
    await refresh()
    match = findMatch()
  }
  if (match) {
    await panes.attach(await accounts.launch(match), c.window)
    return
  }
  if (!signedIn.length) throw new Error('Sign in to an Outpost server first to open sessions from the CLI.')
  const label = typeof c.name === 'string' && c.name.trim() ? `"${c.name.trim()}"` : sessionId
  const hint = preferredOrigin ? ` (${preferredOrigin})` : c.hostname ? ` on ${c.hostname}` : ''
  throw new Error(`Could not find session ${label}${hint} in your signed-in Outpost servers.`)
}

/** The session a saved tab's pane showed, from its `desktopSessionId`, if it is one. */
function savedSession(key: string): DesktopSessionReference | null {
  let value: unknown
  try {
    value = JSON.parse(key)
  } catch {
    return null
  }
  if (!Array.isArray(value) || value.length !== 4 || !value.every(part => typeof part === 'string')) return null
  const [server, accountId, targetId, sessionId] = value as string[]
  if (![accountId, targetId, sessionId].every(validDesktopId)) return null
  try {
    if (serverOrigin(server) !== server) return null
  } catch {
    return null
  }
  return { server, accountId, targetId, sessionId }
}

/** The title of the error window for a command a person started, such as Create session
 * or a paste. Commands that run on their own (refresh, terminal input, suggestions while
 * typing) have none: Desktop shows their errors in its status bar instead of a window. */
function actionTitle(c: HelperCommand): string | undefined {
  switch (c.op) {
    case 'link':
      return 'Could not open the link'
    case 'login':
      return 'Could not sign in'
    case 'logout':
      return 'Could not sign out'
    case 'forget':
      return 'Could not clear recent sessions'
    case 'choose':
    case 'openSession':
      return 'Could not open the session'
    case 'prefs':
      return 'Could not save settings'
    case 'targets':
      return 'Could not load machines'
    case 'options':
      return 'Could not check the machine'
    case 'create':
      return c.form.fork ? 'Could not fork the session' : 'Could not create the session'
    case 'editSession':
      return 'Could not load the session settings'
    case 'saveSession':
      return 'Could not save the session'
    case 'restartSession':
      return 'Could not restart the session'
    case 'sessionSource':
      return 'Could not show the settings source'
    case 'readSessionSource':
      return 'Could not read the settings'
    case 'proxies':
      return 'Could not load the proxies'
    case 'saveProxy':
      return c.id === undefined ? 'Could not add the proxy' : 'Could not save the proxy'
    case 'removeProxy':
      return 'Could not remove the proxy'
    case 'testProxy':
      return 'Could not reach the network through the proxy'
    case 'submit':
    case 'deliver':
      return 'Could not send the message'
    case 'image':
      return 'Could not paste the image'
    case 'files':
      return 'Could not list the session files'
    case 'saveFile':
      return 'Could not save the file'
    case 'upload':
      return c.files.length > 1 ? 'Could not upload the files' : 'Could not upload the file'
    case 'deleteFile':
      return 'Could not delete the file'
    case 'deleteFiles':
      return 'Could not remove the session files'
    case 'reconnect':
      return 'Could not reconnect'
    default:
      return undefined
  }
}

async function handle(c: HelperCommand) {
  switch (c.op) {
    case 'answer':
      prompts.get(c.id)?.(c.answer)
      prompts.delete(c.id)
      return
    case 'link':
      if (c.value.startsWith('outpost://login/')) {
        for (const ref of (await accounts.complete(c.value)) ?? [])
          await panes.attach(await accounts.launch(ref), c.window)
      } else {
        const launch = await accounts.connect(parseDesktopEntry(c.value))
        if (launch) await panes.attach(launch, c.window)
      }
      return refresh()
    case 'login':
      await accounts.connect({ server: c.origin })
      return refresh()
    case 'cancel':
      accounts.cancel(c.origin)
      return
    case 'logout':
      await accounts.logout(c.origin)
      return refresh()
    case 'refresh':
      return refresh()
    case 'forget':
      await recent.clear()
      return snapshot()
    case 'choose': {
      const ref = catalogue.find(s => s.id === c.value) ?? recent.get(c.value)
      if (!ref) throw new Error('Session is no longer available')
      return panes.attach(await accounts.launch(ref), c.window)
    }
    case 'openSession':
      return openSessionCommand(c)
    case 'reopen': {
      const ref = savedSession(c.session)
      if (!ref) throw new Error('The tab names no session Outpost can open.')
      if (!ownsSession(ref)) throw new Error(`Sign in to ${ref.server} again to reopen this session.`)
      if (panes.isOpen(desktopSessionId(ref))) return emit('reopened', { window: c.window, slot: c.slot })
      return panes.attach(await accounts.launch(ref), c.window, c.slot)
    }
    case 'prefs':
      await prefs.set(
        {
          fontSize: c.fontSize,
          sound: c.sound,
          scrollbackLines: c.scrollbackLines,
          unlimitedScrollback: c.unlimitedScrollback,
        },
        c.localShell,
      )
      panes.setScrollback(prefs.scrollback)
      emit('prefs', { ...prefs.value, localShell: prefs.localShell, profiles })
      return
    case 'targets':
    case 'options': {
      const map = c.op === 'targets' ? targetLookups : optionLookups
      const lookup = startLookup(map, c.window, c.origin, c.accountId)
      const context = { window: c.window, origin: c.origin, accountId: c.accountId }
      try {
        const server = accounts.sessionServer(c.origin, c.accountId)
        if (c.op === 'targets') {
          const targets = await server.targets(lookup.controller.signal)
          if (!lookup.controller.signal.aborted) emit('targets', { ...context, targets })
        } else {
          const { tools, missing, proxies } = await server.options(c.target, lookup.controller.signal)
          if (!lookup.controller.signal.aborted)
            emit('options', { ...context, target: c.target, tools, missing: missing.map(softwareLabel), proxies })
        }
      } catch (error) {
        if (!lookup.controller.signal.aborted) throw error
      } finally {
        finishLookup(map, c.window, lookup)
      }
      return
    }
    case 'directories': {
      const lookup = startLookup(directoryLookups, c.window, c.origin, c.accountId)
      const context = {
        window: c.window,
        id: c.id,
        origin: c.origin,
        accountId: c.accountId,
        target: c.target,
        path: c.path,
      }
      try {
        const server = accounts.sessionServer(c.origin, c.accountId)
        const result = await server.directories(c.target, c.path ?? '', lookup.controller.signal)
        if (!lookup.controller.signal.aborted) emit('directories', { ...context, ...result })
      } catch (error) {
        if (!lookup.controller.signal.aborted) emit('directories', { ...context, error: errorMessage(error) })
      } finally {
        finishLookup(directoryLookups, c.window, lookup)
      }
      return
    }
    case 'create': {
      const server = accounts.sessionServer(c.origin, c.accountId)
      const { draft, fork, ...fields } = c.form
      // A fork names its source by pane; the server takes the session it shows.
      let source: { session: string; branch?: string } | undefined
      if (fork) {
        const ref = panes.session(fork.pane)
        if (ref.server !== c.origin || ref.accountId !== c.accountId || ref.targetId !== c.target)
          throw new Error('A fork runs on the same machine as its session.')
        const branch = fork.branch.trim()
        source = { session: ref.sessionId, ...(branch ? { branch } : {}) }
      }
      const input = newSessionInput({ ...trimmed(fields), ...(source ? { fork: source } : {}) }, draft)
      const key = JSON.stringify([c.origin, c.accountId, c.target, input])
      let request = creations.get(c.window)
      if (request?.key !== key) {
        request = { origin: c.origin, accountId: c.accountId, key, id: randomUUID() }
        creations.set(c.window, request)
      }
      const item = await server.create(c.target, input, request.id)
      await panes.attach(await accounts.launch(item), c.window)
      creations.delete(c.window)
      return
    }
    case 'editSession': {
      const ref = panes.session(c.pane)
      const session = await accounts.sessionServer(ref.server, ref.accountId).session(ref.targetId, ref.sessionId)
      editing.set(c.pane, session)
      // The conversation each coding tool would resume here, for when the form switches tool.
      const conversations: Record<string, string> = {}
      for (const item of session.conversations) if (!item.movedTo) conversations[item.tool] = item.id
      conversations[session.tool] = session.conversation ?? ''
      // Every conversation each tool has had here, newest first: the IDs the field suggests.
      const remembered: Record<string, string[]> = {}
      for (const item of [...session.conversations].reverse()) (remembered[item.tool] ??= []).push(item.id)
      // Names on this machine, for a fork's suggested name, and the machine's own name,
      // for Manage proxies. Titles are "name · machine".
      const here = catalogue.filter(
        item => item.server === ref.server && item.accountId === ref.accountId && item.targetId === ref.targetId,
      )
      const taken = here.map(item => item.title.slice(0, Math.max(0, item.title.lastIndexOf(' · '))) || item.title)
      const titled = here.find(item => item.title.includes(' · '))?.title ?? ''
      const machine = titled.slice(titled.lastIndexOf(' · ') + 3)
      emit('sessionSettings', {
        pane: c.pane,
        origin: ref.server,
        accountId: ref.accountId,
        target: ref.targetId,
        ...formOf(settingsOf(session)),
        conversations,
        remembered,
        taken,
        machine,
      })
      return
    }
    case 'saveSession': {
      const loaded = editing.get(c.pane)
      if (!loaded) throw new Error('Open Edit session again to save it.')
      const ref = panes.session(c.pane)
      const settings = c.source === undefined ? formSettings(editFields(c.form), c.form.draft) : parseSource(c.source)
      const { update, restart } = settingsChange(loaded, settings)
      const saved = update
        ? await accounts.sessionServer(ref.server, ref.accountId).update(ref.targetId, ref.sessionId, update)
        : loaded
      editing.delete(c.pane)
      emit('session', { pane: c.pane, title: saved.name, tool: saved.tool })
      // A running session asks whether to restart now, showing what the restart runs.
      emit('sessionSaved', {
        pane: c.pane,
        restart: restart && saved.driver !== null,
        name: saved.name,
        tool: harnessLabel(saved.tool),
        rootDir: saved.rootDir,
        command: previewStartCommand(saved.tool, saved.config, saved.conversation).command,
        working: ['working', 'waiting'].includes(saved.activity.state),
      })
      return
    }
    case 'startCommand': {
      if (!harnessIds.includes(c.tool)) return
      const { command, note } = previewStartCommand(
        c.tool,
        { instructions: c.draft.instructions.trim() || null, model: c.draft.model.trim() || null, args: c.draft.args },
        c.conversation.trim() || null,
      )
      emit('startCommand', { pane: c.pane, seq: c.seq, command, note })
      return
    }
    case 'sessionSource': {
      // As the web's Edit source shows it: the form's settings, unchecked, in field order.
      const { draft, ...fields } = c.form
      const { name, tool, rootDir, conversation, delivery } = editFields(fields)
      const settings = { name, tool, rootDir, conversation, delivery, ...readDraft(draft) }
      emit('sessionSource', { pane: c.pane, source: JSON.stringify(settings, null, 2) })
      return
    }
    case 'readSessionSource': {
      emit('sessionSourceRead', { pane: c.pane, ...formOf(parseSource(c.source)) })
      return
    }
    case 'proxies':
    case 'saveProxy':
    case 'removeProxy':
    case 'testProxy': {
      const scope = { window: c.window, origin: c.origin, accountId: c.accountId, target: c.target }
      const server = accounts.sessionServer(c.origin, c.accountId)
      if (c.op === 'testProxy') {
        const result = await server.testProxy(c.target, c.id)
        emit('proxyTested', { ...scope, id: c.id, message: proxyTestMessage({ name: c.name }, result) })
        return
      }
      if (c.op === 'saveProxy') {
        const input = proxyFormInput(c.form, c.id !== undefined)
        const problem = proxyProblem(input)
        if (problem) throw new Error(problem)
        const saved = await server.saveProxy(c.target, input, c.id)
        emit('proxySaved', { ...scope, id: saved.id, added: c.id === undefined })
      }
      if (c.op === 'removeProxy') await server.removeProxy(c.target, c.id)
      const list = await server.proxies(c.target)
      emit('proxies', {
        ...scope,
        proxies: list.map(item => ({ ...item, summary: proxySummary(item) })),
        defaults: { noProxy: defaultNoProxy, ports: proxyDefaultPorts },
      })
      return
    }
    case 'restartSession': {
      const ref = panes.session(c.pane)
      await accounts.sessionServer(ref.server, ref.accountId).terminate(ref.targetId, ref.sessionId)
      return panes.reconnect(c.pane)
    }
    default:
      if (c.op === 'close') editing.delete(c.pane)
      return panes.handle(c)
  }
}

async function main() {
  await mkdir(dir, { recursive: true, mode: 0o700 })
  await trust.load()
  await accounts.load()
  await recent.load()
  await recent.retain(ownsSession)
  await prefs.load()
  emit('prefs', { ...prefs.value, localShell: prefs.localShell, profiles })
  snapshot()
  const lines = createInterface({ input: process.stdin })
  lines.on('line', line => {
    try {
      const c = JSON.parse(line) as HelperCommand
      const context: Record<string, unknown> = {}
      if ('window' in c && c.window !== undefined) context.window = c.window
      if ('pane' in c && c.pane !== undefined) context.pane = c.pane
      if (c.op === 'reopen') context.slot = c.slot
      context.op = c.op
      const title = actionTitle(c)
      if (title) context.title = title
      run(handle(c), context)
    } catch (error) {
      emit('error', { message: errorMessage(error) })
    }
  })
  lines.on('close', async () => {
    closing = true
    for (const answer of prompts.values()) answer(false)
    prompts.clear()
    abortAllLookups()
    creations.clear()
    accounts.dispose()
    panes.closeAll()
    // Every command preceding EOF was dispatched. Wait for its local writes before
    // ending the helper, including a credential exchange already in its saving phase.
    await Promise.all(pending)
    process.exit(0)
  })
  void refresh().catch(error => emit('error', { message: errorMessage(error) }))
}

main().catch(error => {
  emit('error', { message: errorMessage(error) })
  process.exitCode = 1
})
