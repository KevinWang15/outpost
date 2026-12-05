import assert from 'node:assert/strict'
import { createHash } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { copyFile, mkdir, mkdtemp, readFile, realpath, rm, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { basename, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { WebSocket } from 'ws'
import type { TestContext } from 'node:test'
import type { Installation, Target } from '../../shared/model'
import type { ServerMessage } from '../../shared/protocol'
import { protocolVersion } from '../../shared/protocol'
import { quote } from '../../shared/shell'
import { terminalFileChunk } from '../../shared/terminalFiles'
import { stopDriver } from '../../machine/drivers'
import { state } from '../../machine/state'
import headless from '@xterm/headless'
import { CheckpointReader } from '../../shared/terminalCheckpoint'
import { Machines, type Stream } from '../../backend/machines'
import type { TargetContext } from '../../backend/sessions'
import { transportFor } from '../../backend/transport'

const fixturePlatform = process.platform === 'darwin' ? `darwin-${process.arch}` : `linux-${process.arch}-glibc`
export const terminalBinary = fileURLToPath(
  new URL(`../../machine/dist/outpost-terminal-${fixturePlatform}`, import.meta.url),
)

export function provisionMachine(home: string, socket: string) {
  execFileSync(join(home, '.outpost/bin/outpost-terminal'), ['enroll', 'ssh', socket], {
    env: { ...process.env, HOME: home },
  })
}

export const fixtures = fileURLToPath(new URL('../fixtures/', import.meta.url))

/** A disposable home with fixture coding tools on its login PATH. */
export async function fixtureHome(prefix: string) {
  const directory = await realpath(await mkdtemp(join(tmpdir(), prefix)))
  const home = join(directory, "home with 'quotes")
  const bin = join(home, 'bin')
  await mkdir(bin, { recursive: true })
  const service = join(home, '.outpost', 'bin')
  await mkdir(service, { recursive: true })
  await copyFile(terminalBinary, join(service, 'outpost-terminal'))
  for (const tool of ['claude', 'codex', 'kimi', 'dsh', 'agy', 'pi', 'omp', 'nex'])
    await copyFile(join(fixtures, 'coding-tool-fixture.py'), join(bin, tool))
  for (const tool of ['claude', 'codex', 'kimi', 'dsh', 'agy', 'pi', 'omp', 'nex'])
    await import('node:fs/promises').then(fs => fs.chmod(join(bin, tool), 0o700))
  // Pi's RPC mode, for Outpost's Pi bridge.
  await copyFile(join(fixtures, 'pi-rpc-fixture.py'), join(bin, 'pi-rpc-fixture'))
  // Outpost Chat: the scripted ACP agent stands in for Claude Code's adapter and Kimi's own server.
  await copyFile(join(fixtures, 'acp-agent-fixture.py'), join(bin, 'acp-agent-fixture'))
  await copyFile(join(fixtures, 'acp-agent-fixture.py'), join(service, 'claude-agent-acp'))
  await import('node:fs/promises').then(fs => fs.chmod(join(service, 'claude-agent-acp'), 0o700))
  for (const name of ['.bash_profile', '.zprofile'])
    await writeFile(join(home, name), `export PATH=${quote(bin)}:"$PATH"\n`)
  await writeFile(join(home, '.hushlogin'), '')
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    HOME: home,
    CODEX_HOME: join(home, '.codex'),
    CLAUDE_CONFIG_DIR: join(home, '.claude'),
    KIMI_CODE_HOME: join(home, '.kimi-code'),
    DSH_HOME: join(home, '.dsh'),
    ANTIGRAVITY_GEMINI_DIR: join(home, '.gemini'),
    SHELL: '/bin/bash',
    PATH: `${bin}:${process.env.PATH}`,
  }
  delete env.TMUX
  // A test must never inherit the binding of the session it runs in.
  for (const key of Object.keys(env)) if (key.startsWith('OUTPOST_')) delete env[key]
  return { directory, home, bin, env }
}

/** A server with an offline release to install when a local machine is added. */
export async function localServerHome(prefix: string) {
  const fixture = await fixtureHome(prefix)
  await rm(join(fixture.home, '.outpost/bin/outpost-terminal'))
  const name = basename(terminalBinary)
  await symlink(terminalBinary, join(fixture.directory, name))
  const digest = createHash('sha256')
    .update(await readFile(terminalBinary))
    .digest('hex')
  await writeFile(join(fixture.directory, 'SHA256SUMS'), digest + '  ' + name + '\n')
  fixture.env.OUTPOST_TERMINAL_ASSET_DIR = fixture.directory
  return fixture
}

export async function waitForMachineSetup(request: ReturnType<typeof api>, targetId: string) {
  const path = `/targets/${targetId}/installations`
  for (let attempt = 0; attempt < 400; attempt++) {
    const { installation } = await request<{ installation: Installation }>('GET', path)
    assert.ok(installation, 'Adding a machine should start setup')
    if (installation.status !== 'running') {
      assert.equal(installation.status, 'succeeded', installation.error ?? 'Machine setup failed')
      return
    }
    await new Promise(resolve => setTimeout(resolve, 100))
  }
  assert.fail('Timed out waiting for automatic machine setup')
}

/** A local target in a fixture home, reached through its machine's node as the server does.
 * Streams pushed to `streams` are ended when the test finishes. */
export async function localMachine(t: TestContext, prefix: string, settings: Target) {
  const { directory, home, env } = await fixtureHome(prefix)
  const machines = new Machines(settings.id, env)
  const owner = { userId: 'local', loginId: 'local' }
  const transport = transportFor(settings, null, { scope: 'local' })
  const context = {
    owner,
    target: settings,
    transport,
    machine: machines.get(owner, settings.id, transport),
    workspace: null,
  } as unknown as TargetContext
  provisionMachine(home, context.machine.socket)
  const streams: Stream[] = []
  t.after(async () => {
    for (const stream of streams) stream.end()
    machines.close()
    await removeHome(directory, home)
  })
  return { home, env, machines, context, streams }
}

export function api(base: string) {
  return async <T = unknown>(method: string, path: string, body?: unknown, expected = 200): Promise<T> => {
    const response = await fetch(`${base}/api${path}`, {
      method,
      headers: { 'x-outpost-request': '1', ...(body ? { 'content-type': 'application/json' } : {}) },
      ...(body ? { body: JSON.stringify(body) } : {}),
    })
    const text = await response.text()
    assert.equal(response.status, expected, text)
    return (text ? JSON.parse(text) : undefined) as T
  }
}

/** Stop every fixture session's driver under a disposable home, then remove it. */
export async function removeHome(directory: string, home: string) {
  const registry = JSON.parse(
    await readFile(join(home, '.outpost', 'registry.json'), 'utf8').catch(() => '{"sessions":[]}'),
  )
  // As the machine's own processes do, work in its state directory: a long socket path
  // is addressed relative to it.
  const previous = { directory: state.directory, cwd: process.cwd() }
  state.directory = join(home, '.outpost')
  process.chdir(state.directory)
  try {
    for (const session of registry.sessions) await stopDriver(session.id)
  } finally {
    process.chdir(previous.cwd)
    state.directory = previous.directory
  }
  // Processes just killed (an app's helpers, say) may still be writing into it.
  await rm(directory, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 })
}

/** A minimal terminal client speaking the terminal protocol. */
export class TerminalClient {
  output = ''
  messages: ServerMessage[] = []
  socket: WebSocket
  opened: Promise<void>
  closed: Promise<void>
  constructor(url: string) {
    const term = new headless.Terminal({ allowProposedApi: true, scrollback: 10_000 })
    const checkpoints = new CheckpointReader(term)
    const address = new URL(url)
    if (!address.searchParams.has('protocol')) address.searchParams.set('protocol', String(protocolVersion))
    if (!address.searchParams.has('start')) address.searchParams.set('start', '1')
    this.socket = new WebSocket(address)
    this.opened = new Promise((resolve, reject) => {
      this.socket.once('open', () => resolve())
      this.socket.once('error', reject)
    })
    this.closed = new Promise(resolve => this.socket.once('close', () => resolve()))
    this.socket.on('message', (data, binary) => {
      if (binary) {
        const bytes = data as Buffer
        this.output += bytes.toString('utf8')
        this.socket.send(JSON.stringify({ type: 'ack', bytes: bytes.length }))
      } else {
        const message = JSON.parse(data.toString())
        this.messages.push(message)
        if (message.type === 'restore') {
          checkpoints.accept(message.checkpoint)
          if (message.checkpoint.part === 'end') {
            const buffer = term.buffer.active
            for (let row = 0; row < buffer.length; row++)
              this.output += buffer.getLine(row)!.translateToString(true) + '\n'
          }
        }
        if (message.type === 'restore' || message.type === 'geometry')
          this.send({ type: 'ack', bytes: Buffer.byteLength(data.toString()) })
      }
    })
    this.socket.once('close', () => term.dispose())
  }
  async until<T>(
    check: () => T | undefined | false | Promise<T | undefined | false>,
    label: string,
    timeout = 15_000,
  ): Promise<T> {
    const deadline = Date.now() + timeout
    while (Date.now() < deadline) {
      const value = await check()
      if (value) return value
      await new Promise(resolve => setTimeout(resolve, 25))
    }
    throw new Error(
      `Timed out waiting for ${label}. Output: ${this.output.slice(-1500)} Messages: ${JSON.stringify(this.messages)}`,
    )
  }
  message<K extends ServerMessage['type']>(type: K, label = type) {
    return this.until(
      () => this.messages.find(message => message.type === type) as Extract<ServerMessage, { type: K }> | undefined,
      label,
    )
  }
  take<K extends ServerMessage['type']>(type: K) {
    return this.until(() => {
      const index = this.messages.findIndex(message => message.type === type)
      return index >= 0 ? (this.messages.splice(index, 1)[0] as Extract<ServerMessage, { type: K }>) : undefined
    }, type)
  }
  text(marker: string | RegExp) {
    return this.until(
      () => (typeof marker === 'string' ? this.output.includes(marker) : marker.exec(this.output)),
      String(marker),
    )
  }
  send(message: unknown) {
    this.socket.send(JSON.stringify(message))
  }
  async uploadImage(data: Buffer) {
    const transfer = crypto.randomUUID()
    for (let offset = 0; offset < data.length; offset += terminalFileChunk) {
      const id = crypto.randomUUID()
      this.send({
        type: 'image-write',
        id,
        transfer,
        mime: 'image/png',
        size: data.length,
        offset,
        chunk: data.subarray(offset, offset + terminalFileChunk).toString('base64'),
      })
      const result = await this.take('result')
      assert.equal(result.id, id)
      assert.ok(result.ok, result.message ?? 'Image transfer failed')
    }
    return transfer
  }
  /** Upload a file as Outpost Desktop does after a drop, and answer with its stored path. */
  async uploadFile(name: string, data: Buffer) {
    const transfer = crypto.randomUUID()
    for (let offset = 0; offset === 0 || offset < data.length; offset += terminalFileChunk) {
      const id = crypto.randomUUID()
      this.send({
        type: 'file-write',
        id,
        transfer,
        name,
        size: data.length,
        offset,
        chunk: data.subarray(offset, offset + terminalFileChunk).toString('base64'),
      })
      const result = await this.take('result')
      assert.equal(result.id, id)
      assert.ok(result.ok, result.message ?? 'File upload failed')
      if (data.length === 0) break
    }
    const id = crypto.randomUUID()
    this.send({ type: 'file-commit', id, transfer })
    const result = await this.take('result')
    assert.equal(result.id, id)
    assert.ok(result.ok && result.path && result.file, result.message ?? 'File commit failed')
    return { path: result.path!, file: result.file! }
  }
  async pasteImage(transfer: string, mode: 'attachment' | 'path' = 'attachment') {
    const id = crypto.randomUUID()
    this.send({ type: 'image-paste', id, transfer, mode })
    const result = await this.take('result')
    assert.equal(result.id, id)
    assert.ok(result.ok, result.message ?? 'Image paste failed.')
  }
  input(data: string) {
    this.socket.send(Buffer.from(data))
  }
}
