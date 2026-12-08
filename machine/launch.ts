// Starting a session's driver: the terminal service (the tool's own terminal
// interface in a PTY) or the chat host (its ACP server). Both get the same
// binding, Outpost's MCP server and the session's own.
import type { Scrollback } from '../shared/terminalService'
import { platformCommand, windowsShell } from './windows'
import { spawn } from 'node:child_process'
import { accessSync, constants, existsSync, mkdirSync, openSync, readFileSync, rmSync, statSync } from 'node:fs'
import { homedir } from 'node:os'
import { basename, delimiter, extname, join } from 'node:path'
import { argsSelectSession } from '../shared/harnesses'
import type { SessionRecord } from '../shared/model'
import { quote, shellJoin } from '../shared/shell'
import type { Launch, McpServer, McpStdioServer, ProviderLaunch } from './harnesses/harness'
import { harness } from './harnesses'
import { changeRegistry, current, readRegistry, RegistryError, switchConversation } from './registry'
import {
  chatSocket,
  machineExecutable,
  state,
  statePath,
  terminalSocket,
  validateBashArgs,
  writeFile,
  type SessionBinding,
} from './state'
import { driverStatus } from './drivers'
import { installSshHelpers } from './sshBridgeCore'
import { sessionProxy } from './proxies'
import { resolveProviderTlsEnv, sessionProvider } from './providers'

type Driver = SessionBinding['driver']

/** The launch's binding, read by every Outpost process the tool starts. */
const binding = (session: SessionRecord, driver: Driver) => ({
  OUTPOST_SESSION_ID: session.id,
  OUTPOST_STATE_DIRECTORY: state.directory,
  OUTPOST_DRIVER: driver,
})

const outpost = (session: SessionRecord, driver: Driver): McpStdioServer => ({
  name: 'outpost',
  command: machineExecutable(),
  args: ['mcp'],
  env: binding(session, driver),
})

const servers = (session: SessionRecord): McpServer[] =>
  Object.entries(session.config.mcpServers).map(([name, server]) =>
    'url' in server
      ? { name, url: server.url, headers: server.headers ?? {} }
      : { name, command: server.command, args: server.args ?? [], env: server.env ?? {} },
  )

export function which(command: string, path = process.env.PATH ?? '') {
  const extensions = process.platform === 'win32' && !extname(command) ? ['.exe', '.com', '.cmd', '.bat', '.ps1'] : ['']
  const directories = path.split(delimiter)
  if (process.platform === 'win32') {
    for (const extra of [statePath('bin'), join(homedir(), '.local', 'bin')]) {
      if (!directories.includes(extra)) directories.push(extra)
    }
  }
  for (const directory of directories) {
    if (!directory) continue
    for (const extension of extensions) {
      const candidate = join(directory, command + extension)
      try {
        accessSync(candidate, constants.X_OK)
        if (statSync(candidate).isFile()) return candidate
      } catch {
        /* Not here. */
      }
    }
  }
  return null
}

/** Helpers on the session's PATH: `outpost` CLI and the BROWSER program. */
export function installHelpers() {
  const executable = machineExecutable()
  if (process.platform === 'win32') {
    for (const [name, args] of [
      ['outpost', ''],
      ['outpost-terminal', ''],
      ['outpost-browser', 'open '],
    ]) {
      const path = statePath('bin', name + '.cmd')
      const content = '@echo off\r\n"%~dp0' + basename(executable) + '" ' + args + '%*\r\n'
      if (!existsSync(path) || readFileSync(path, 'utf8') !== content) writeFile(path, content)
    }
    return
  }
  const helpers = {
    outpost: `#!/bin/sh\nexec ${quote(executable)} "$@"\n`,
    'outpost-browser': `#!/bin/sh\nexec ${quote(executable)} open "$@"\n`,
  }
  for (const [name, content] of Object.entries(helpers)) {
    const path = statePath('bin', name)
    try {
      if (readFileSync(path, 'utf8') === content) continue
    } catch {
      /* Missing. */
    }
    writeFile(path, content, 0o700)
  }
  installSshHelpers()
}

function environmentFor(session: SessionRecord) {
  const environment: Record<string, string> = {}
  for (const [key, value] of Object.entries(process.env)) if (value !== undefined) environment[key] = value
  delete environment.TMUX
  delete environment.TMUX_PANE
  if (process.platform === 'win32') {
    const key = Object.keys(environment).find(key => key.toLowerCase() === 'path')
    if (key && key !== 'PATH') {
      environment.PATH = environment[key]
      delete environment[key]
    }
  }
  return { ...environment, ...session.config.env, ...session.storage }
}

/** Everything a driver needs to run the session's coding tool. */
export async function prepare(session: SessionRecord, driver: Driver) {
  if (!existsSync(session.rootDir) || !statSync(session.rootDir).isDirectory())
    throw new RegistryError('Session root directory no longer exists')
  const active = current(session)
  if (active?.movedTo) {
    const owner = readRegistry().sessions.find(item => item.id === active.movedTo)
    throw new RegistryError(
      `This conversation moved to ${owner?.name ?? 'another session'}. Choose what to resume in this session.`,
    )
  }
  const adapter = harness(session.tool)
  // A removed proxy or provider stops the start rather than silently falling back.
  if (session.config.proxy) sessionProxy(session.config.proxy)
  const provider = session.config.provider ? sessionProvider(session.config.provider) : null
  const environment = environmentFor(session)
  const executable = which(adapter.command, environment.PATH)
  if (!executable)
    throw new RegistryError(
      `${adapter.command} is not on the login PATH. Check Software on the machine page and your shell startup files.`,
    )
  installHelpers()
  let conversation = active?.id ?? ''
  if (!conversation && driver === 'terminal' && !argsSelectSession(session.tool, session.config.args)) {
    // A tool that names its conversation itself starts without one.
    const created = await adapter.create(session.rootDir, environment, executable)
    if (created) {
      conversation = created
      await changeRegistry(registry => switchConversation(registry, session.id, created))
    }
  }
  const launch: Launch = {
    session,
    conversation,
    executable,
    environment: { ...environment, ...binding(session, driver) },
    outpost: outpost(session, driver),
    servers: servers(session),
    hook: [machineExecutable(), 'hook'],
    provider,
  }
  const providerConfig: ProviderLaunch = provider ? await adapter.provider(launch, provider) : {}
  if (provider?.skipTlsVerify) {
    const tlsEnv = await resolveProviderTlsEnv(provider)
    providerConfig.env = { ...tlsEnv, ...providerConfig.env }
  }
  if (providerConfig.unset?.length) {
    for (const key of providerConfig.unset) {
      if (process.platform === 'win32') {
        for (const existing of Object.keys(launch.environment))
          if (existing.toLowerCase() === key.toLowerCase()) delete launch.environment[existing]
      } else {
        delete launch.environment[key]
      }
    }
  }
  if (providerConfig.env) Object.assign(launch.environment, providerConfig.env)
  return { adapter, launch, providerConfig }
}

/** Bash runs the launch so the user's arguments keep their shell syntax. */
function launchScript(launch: Launch, options: string[], providerConfig: ProviderLaunch) {
  const { session } = launch
  const adapter = harness(session.tool)
  const exports = {
    ...adapter.terminalEnvironment?.(launch),
    ...session.config.env,
    ...session.storage,
    ...binding(session, 'terminal'),
    ...providerConfig.env,
  }
  const unsetLine = providerConfig.unset?.length ? [`unset -- ${providerConfig.unset.join(' ')}`] : []
  const resumeArgs = launch.conversation ? adapter.resume(session, launch.conversation) : []
  return [
    `cd -- ${quote(session.rootDir)}`,
    `export PATH=${quote(statePath('bin'))}:"$PATH"`,
    `export -- COLORTERM=truecolor BROWSER=${quote(statePath('bin', 'outpost-browser'))}`,
    ...unsetLine,
    `export -- ${Object.entries(exports)
      .filter(
        ([key]) =>
          !['DISPLAY', 'XAUTHORITY', 'WAYLAND_DISPLAY', 'WAYLAND_SOCKET', 'XDG_SESSION_TYPE', 'GDK_BACKEND'].includes(
            key,
          ),
      )
      .map(([key, value]) => `${key}=${quote(value)}`)
      .join(' ')}`,
    `launch_coding_tool() {\nexec ${quote(launch.executable)} ${shellJoin([...options, ...resumeArgs])} "$@"\n}`,
    `launch_coding_tool ${session.config.args}`,
  ].join(' &&\n')
}

/** Spawn a daemon that outlives the node, feeding its configuration on stdin. */
async function daemon(
  role: string,
  configuration: object,
  log: string,
  ready: () => Promise<boolean>,
  failure: string,
) {
  mkdirSync(statePath('logs'), { recursive: true, mode: 0o700 })
  const output = openSync(log, 'w', 0o600)
  const child = spawn(machineExecutable(), [role], {
    detached: true,
    windowsHide: true,
    stdio: ['pipe', output, output],
    env: process.env,
  })
  child.stdin!.end(JSON.stringify(configuration))
  let exited = false
  child.on('exit', () => (exited = true))
  child.unref()
  for (let attempt = 0; attempt < 200; attempt++) {
    if (await ready()) return
    if (exited) {
      const tail = readFileSync(log, 'utf8').split('\n').filter(Boolean)
      const own = tail.filter(line => line.startsWith('outpost: ')).at(-1)
      throw new RegistryError(`${failure}: ${own?.slice(9) ?? tail.slice(-3).join(' ').slice(-2000)}`)
    }
    await new Promise(resolve => setTimeout(resolve, 50))
  }
  child.kill()
  throw new RegistryError(
    `${failure}: it did not become ready. Open Software on the machine page to reinstall Outpost machine service.`,
  )
}

export async function startTerminal(session: SessionRecord, cols: number, rows: number, scrollback?: Scrollback) {
  const { adapter, launch, providerConfig } = await prepare(session, 'terminal')
  if (!adapter.terminal)
    throw new RegistryError('This coding tool has no terminal interface. Open this session in Outpost Chat.')
  const bash = process.platform === 'win32' ? windowsShell() : which('bash', launch.environment.PATH)
  if (!bash) throw new RegistryError('Bash is missing on this machine. Ask an administrator to install it.')
  // The macOS worker creates the child's session when it attaches the PTY. Linux needs the setsid wrapper.
  const terminalPrefix: string[] = []
  if (process.platform === 'linux') {
    const setsid = which('setsid', launch.environment.PATH)
    if (!setsid)
      throw new RegistryError('setsid is missing on this machine. Ask an administrator to install util-linux.')
    terminalPrefix.push(setsid, '-c')
  }
  if (validateBashArgs(session.config.args, bash))
    throw new RegistryError('The session arguments are not valid shell syntax. Edit the session to fix them.')
  const options = [...(await adapter.mcp(launch)), ...adapter.settings(launch), ...(providerConfig.args ?? [])]
  try {
    options.push(...(await adapter.hooks(launch)))
  } catch {
    // Optional conversation-switch hooks must never prevent a terminal starting.
  }
  mkdirSync(statePath('terminals'), { recursive: true, mode: 0o700 })
  rmSync(statePath(terminalSocket(session.id)), { force: true })
  // Kimi draws submitted images in both its fullscreen and regular UIs with Kitty.
  // Pi and omp use iTerm2. An explicit session preference takes precedence.
  const windows = process.platform === 'win32'
  const environment = {
    PI_IMAGE_PROTOCOL: session.tool === 'kimi' ? 'kitty' : 'iterm2',
    PI_FORCE_IMAGE_PROTOCOL: 'iterm2',
    ...launch.environment,
    TERM: 'xterm-256color',
    COLORTERM: 'truecolor',
    ...(windows && {
      ...adapter.terminalEnvironment?.(launch),
      ...providerConfig.env,
      PATH: statePath('bin') + ';' + launch.environment.PATH,
      BROWSER: statePath('bin', 'outpost-browser.cmd'),
    }),
  }
  await daemon(
    'serve',
    {
      socket: terminalSocket(session.id),
      session: session.id,
      revision: session.config.revision,
      conversation: launch.conversation,
      command: windows
        ? platformCommand(
            launch.executable,
            [...options, ...(launch.conversation ? adapter.resume(session, launch.conversation) : [])],
            session.config.args,
          ).flat()
        : [...terminalPrefix, bash, '-c', launchScript(launch, options, providerConfig)],
      cwd: session.rootDir,
      env: environment,
      cols,
      rows,
      scrollback,
      proxy: session.config.proxy,
    },
    statePath('logs', `${session.id}.log`),
    async () => (await driverStatus(session.id)).terminal !== null,
    'The terminal could not start',
  )
}

export async function startChat(session: SessionRecord) {
  const { adapter, launch, providerConfig } = await prepare(session, 'chat')
  const chat = adapter.chat(launch.executable, launch)
  mkdirSync(statePath('chats'), { recursive: true, mode: 0o700 })
  rmSync(statePath(chatSocket(session.id)), { force: true })
  await daemon(
    'chat-serve',
    {
      socket: chatSocket(session.id),
      session: session.id,
      revision: session.config.revision,
      command: [...chat.command, ...(providerConfig.chatArgs ?? [])],
      cwd: session.rootDir,
      env: {
        ...launch.environment,
        ...chat.env,
        ...providerConfig.chatEnv,
        PATH: `${statePath('bin')}${delimiter}${launch.environment.PATH ?? ''}`,
      },
      resume: launch.conversation && adapter.chatResumable(session, launch.conversation) ? launch.conversation : null,
      mcpServers: await adapter.chatServers(launch),
      instructions: session.config.instructions,
      model:
        providerConfig.chatModel !== undefined
          ? providerConfig.chatModel
          : (session.config.model ?? launch.provider?.model ?? null),
      mode: session.config.mode,
      proxy: session.config.proxy,
    },
    statePath('logs', `${session.id}.chat.log`),
    async () => (await driverStatus(session.id)).chat !== null,
    'The chat could not start',
  )
}
