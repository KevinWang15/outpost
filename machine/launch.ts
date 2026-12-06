// Starting a session's driver: the terminal service (the tool's own terminal
// interface in a PTY) or the chat host (its ACP server). Both get the same
// binding, Outpost's MCP server and the session's own.
import type { Scrollback } from '../shared/terminalService'
import { psArgs, psQuote, windowsShell } from './windows'
import { spawn } from 'node:child_process'
import { accessSync, constants, existsSync, mkdirSync, openSync, readFileSync, rmSync, statSync } from 'node:fs'
import { basename, delimiter, join } from 'node:path'
import { argsSelectSession } from '../shared/harnesses'
import type { SessionRecord } from '../shared/model'
import { quote, shellJoin } from '../shared/shell'
import type { Launch, McpServer, McpStdioServer } from './harnesses/harness'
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
  const directories = path.split(delimiter)
  if (process.platform === 'win32' && !directories.includes(statePath('bin'))) directories.push(statePath('bin'))
  for (const directory of directories) {
    if (!directory) continue
    for (const extension of process.platform === 'win32' ? ['', '.exe', '.cmd', '.bat', '.ps1'] : ['']) {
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
  // A removed proxy stops the start rather than going out without it.
  if (session.config.proxy) sessionProxy(session.config.proxy)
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
  }
  return { adapter, launch }
}

/** Bash runs the launch so the user's arguments keep their shell syntax. */
function launchScript(launch: Launch, options: string[]) {
  const { session } = launch
  const adapter = harness(session.tool)
  const exports = {
    ...adapter.terminalEnvironment?.(launch),
    ...session.config.env,
    ...session.storage,
    ...binding(session, 'terminal'),
  }
  const resumeArgs = launch.conversation ? adapter.resume(session, launch.conversation) : []
  return [
    `cd -- ${quote(session.rootDir)}`,
    `export PATH=${quote(statePath('bin'))}:"$PATH"`,
    `export -- COLORTERM=truecolor BROWSER=${quote(statePath('bin', 'outpost-browser'))}`,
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
  const { adapter, launch } = await prepare(session, 'terminal')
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
  const options = [...(await adapter.mcp(launch)), ...adapter.settings(launch)]
  try {
    options.push(...(await adapter.hooks(launch)))
  } catch {
    // Optional conversation-switch hooks must never prevent a terminal starting.
  }
  mkdirSync(statePath('terminals'), { recursive: true, mode: 0o700 })
  rmSync(statePath(terminalSocket(session.id)), { force: true })
  // Outpost terminals show iTerm2 inline images: Kimi Code and Pi read PI_IMAGE_PROTOCOL,
  // omp reads PI_FORCE_IMAGE_PROTOCOL. A session's own setting wins.
  const windows = process.platform === 'win32'
  const environment = {
    PI_IMAGE_PROTOCOL: 'iterm2',
    PI_FORCE_IMAGE_PROTOCOL: 'iterm2',
    ...launch.environment,
    TERM: 'xterm-256color',
    COLORTERM: 'truecolor',
    ...(windows && {
      ...adapter.terminalEnvironment?.(launch),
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
      command:
        windows && /\.exe$/i.test(launch.executable) && !session.config.args.trim()
          ? [
              launch.executable,
              ...options,
              ...(launch.conversation ? adapter.resume(session, launch.conversation) : []),
            ]
          : windows
            ? [
                windowsShell(),
                ...psArgs(
                  '& ' +
                    [
                      launch.executable,
                      ...options,
                      ...(launch.conversation ? adapter.resume(session, launch.conversation) : []),
                    ]
                      .map(psQuote)
                      .join(' ') +
                    ' ' +
                    session.config.args +
                    '\nexit $LASTEXITCODE',
                ),
              ]
            : [...terminalPrefix, bash, '-c', launchScript(launch, options)],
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
  const { adapter, launch } = await prepare(session, 'chat')
  const chat = adapter.chat(launch.executable)
  mkdirSync(statePath('chats'), { recursive: true, mode: 0o700 })
  rmSync(statePath(chatSocket(session.id)), { force: true })
  await daemon(
    'chat-serve',
    {
      socket: chatSocket(session.id),
      session: session.id,
      revision: session.config.revision,
      command: chat.command,
      cwd: session.rootDir,
      env: {
        ...launch.environment,
        ...chat.env,
        PATH: `${statePath('bin')}${delimiter}${launch.environment.PATH ?? ''}`,
      },
      resume: launch.conversation && adapter.chatResumable(session, launch.conversation) ? launch.conversation : null,
      mcpServers: await adapter.chatServers(launch),
      instructions: session.config.instructions,
      model: session.config.model,
      mode: session.config.mode,
      proxy: session.config.proxy,
    },
    statePath('logs', `${session.id}.chat.log`),
    async () => (await driverStatus(session.id)).chat !== null,
    'The chat could not start',
  )
}
