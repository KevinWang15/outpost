import { execFileSync, spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { chmod, mkdtemp, mkdir, rm } from 'node:fs/promises'
import { existsSync } from 'node:fs'
import { createConnection, type Socket } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { once } from 'node:events'
import { fileURLToPath } from 'node:url'
import { expect } from '@playwright/test'
import { terminalService } from '../../shared/terminalService'
import type { Checkpoint } from '../../frontend/types/generated/Checkpoint'

const root = fileURLToPath(new URL('../..', import.meta.url))
const terminalBinary =
  process.env.OUTPOST_TERMINAL_BIN ??
  join(root, 'target', 'debug', process.platform === 'win32' ? 'outpost-terminal.exe' : 'outpost-terminal')

function encodeFrame(kind: string, payload: Buffer): Buffer {
  const header = Buffer.allocUnsafe(5)
  header[0] = kind.charCodeAt(0)
  header.writeUInt32BE(payload.length, 1)
  return Buffer.concat([header, payload])
}

function encodeControl(message: unknown): Buffer {
  return encodeFrame('C', Buffer.from(JSON.stringify(message)))
}

class FrameDecoder {
  private buffer: Buffer = Buffer.alloc(0)

  feed(chunk: Buffer): { kind: string; payload: Buffer }[] {
    this.buffer = this.buffer.length ? Buffer.concat([this.buffer, chunk]) : chunk
    const frames: { kind: string; payload: Buffer }[] = []
    let offset = 0
    while (offset + 5 <= this.buffer.length) {
      const len = this.buffer.readUInt32BE(offset + 1)
      if (offset + 5 + len > this.buffer.length) break
      frames.push({
        kind: String.fromCharCode(this.buffer[offset]),
        payload: this.buffer.subarray(offset + 5, offset + 5 + len),
      })
      offset += 5 + len
    }
    this.buffer = offset ? Buffer.from(this.buffer.subarray(offset)) : this.buffer
    return frames
  }
}

/** A real Rust PTY/helper process. The tiny application prints caller-supplied bytes,
 * so tests can reproduce a TUI redraw without credentials or an agent service. */
export async function searchService() {
  const directory = await mkdtemp(join(tmpdir(), 'outpost-search-'))
  const state = join(directory, '.outpost')
  await mkdir(state, { recursive: true, mode: 0o700 })
  await chmod(state, 0o700)
  await mkdir(join(state, 'terminals'), { recursive: true, mode: 0o700 })
  const session = randomUUID()
  const conversation = randomUUID()
  const now = new Date().toISOString()
  const env = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith('OUTPOST_')))
  // Let `outpost-terminal enroll` initialize `machine.sqlite`, then insert the test session row.
  execFileSync(terminalBinary, ['enroll', 'ssh', 'run/node-00000000000000000000000000000000.sock'], {
    env: { ...env, HOME: directory },
    stdio: 'pipe',
  })
  const storageJson = JSON.stringify({ CLAUDE_CONFIG_DIR: join(directory, '.claude') })
  const configJson = JSON.stringify({
    revision: 1,
    instructions: null,
    model: null,
    mode: null,
    mcpServers: {},
    args: '',
    env: {},
    proxy: null,
    provider: null,
  })
  execFileSync(
    'python3',
    [
      '-c',
      `import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.execute(
  "INSERT INTO sessions (id, name, tool, root_dir, created_at, last_connected_at, storage_json, delivery, config_json, active_conversation) VALUES (?, 'Search', 'claude', ?, ?, NULL, ?, 'auto', ?, ?)",
  (sys.argv[2], sys.argv[3], sys.argv[4], sys.argv[5], sys.argv[6], sys.argv[7]),
)
db.execute(
  "INSERT INTO conversations (session_id, native_id, tool, started_at, moved_to) VALUES (?, ?, 'claude', ?, NULL)",
  (sys.argv[2], sys.argv[7], sys.argv[4]),
)
db.commit()
db.close()`,
      join(state, 'machine.sqlite'),
      session,
      directory,
      now,
      storageJson,
      configJson,
      conversation,
    ],
    { env, stdio: 'pipe' },
  )

  const socketPath = `terminals/${session}.sock`
  const child = spawn(terminalBinary, ['serve'], {
    env: { ...env, HOME: directory },
    stdio: ['pipe', 'ignore', 'pipe'],
  })
  const closed = once(child, 'exit')
  let error = ''
  child.stderr.on('data', data => {
    error += data.toString()
  })
  child.stdin.end(
    JSON.stringify({
      socket: socketPath,
      session,
      revision: 1,
      conversation,
      command: [
        'python3',
        '-u',
        '-c',
        'import os,tty,base64\ntty.setraw(0)\nwhile True:\n line = bytearray()\n while not line.endswith(b"\\n"):\n  line.extend(os.read(0,1))\n os.write(1,base64.b64decode(line))',
      ],
      cwd: directory,
      env: { PATH: process.env.PATH ?? '/usr/bin:/bin', TERM: 'xterm-256color' },
      cols: 80,
      rows: 24,
      proxy: null,
    }),
  )
  const sockets: Socket[] = []
  const dispose = async () => {
    for (const socket of sockets) socket.destroy()
    child.kill('SIGTERM')
    await closed
    await rm(directory, { recursive: true, force: true })
  }
  try {
    await expect
      .poll(() => {
        if (child.exitCode !== null) throw new Error(error)
        return existsSync(join(state, socketPath))
      })
      .toBe(true)
  } catch (failure) {
    await dispose()
    throw failure
  }
  return {
    dispose,
    async attach() {
      const socket = createConnection(join(state, socketPath))
      sockets.push(socket)
      const decoder = new FrameDecoder()
      const parts: Checkpoint[] = []
      const output: Buffer[] = []
      let ready = false
      socket.on('data', bytes => {
        for (const frame of decoder.feed(Buffer.from(bytes))) {
          if (frame.kind === 'O') output.push(frame.payload)
          else if (frame.kind === 'C') {
            const message = JSON.parse(frame.payload.toString())
            if (message.type === 'restore') parts.push(message.checkpoint)
            if (message.type === 'ready') ready = true
          }
        }
      })
      await once(socket, 'connect')
      socket.write(
        encodeControl({
          type: 'attach',
          protocol: terminalService.protocol,
          attachment: { mode: 'control', cols: 80, rows: 24 },
        }),
      )
      await expect.poll(() => ready).toBe(true)
      return {
        parts,
        disconnect: () => socket.destroy(),
        async print(text: string) {
          output.length = 0
          socket.write(encodeFrame('I', Buffer.from(Buffer.from(text).toString('base64') + '\n')))
          await expect.poll(() => Buffer.concat(output).toString()).toBe(text)
          return Buffer.concat(output).toString()
        },
      }
    },
  }
}
