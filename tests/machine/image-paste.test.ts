// Attachment and explicit path pastes on terminals and ACP chat terminals.
import assert from 'node:assert/strict'
import { mkdirSync, readdirSync, readFileSync } from 'node:fs'
import { createServer } from 'node:net'
import test, { type TestContext } from 'node:test'
import { fileURLToPath } from 'node:url'
import { chatHost } from '../../shared/chatHost'
import { FrameDecoder, terminalControl } from '../../shared/node/terminalFrames'
import { terminalFileChunk, type ImagePasteMode } from '../../shared/terminalFiles'
import { ChatTerminal, pasteChatImage } from '../../machine/chatTerminal'
import { harness } from '../../machine/harnesses'
import { chatSocket, socketAddress, statePath } from '../../machine/state'
import { clipboardOsc52 } from '../../machine/clipboardOsc52'
import { pasteTerminalImage, TerminalFileRequests, type TerminalClipboard } from '../../machine/terminalFileRequests'
import type { TerminalImage } from '../../machine/terminalImages'
import { machine, record, register, uuid } from './fixtures'

const png = readFileSync(fileURLToPath(new URL('../../public/favicon-32x32.png', import.meta.url)))

function uploadAndPaste(files: TerminalFileRequests, bytes: Buffer, mode: ImagePasteMode, id = 'paste-1') {
  const transfer = 'transfer-' + id
  for (let offset = 0; offset < bytes.length; offset += terminalFileChunk) {
    const chunk = bytes.subarray(offset, offset + terminalFileChunk)
    files.handle({
      type: 'image-write',
      id: `write-${id}-${offset}`,
      transfer,
      mime: 'image/png',
      size: bytes.length,
      offset,
      chunk: chunk.toString('base64'),
    })
  }
  files.handle({ type: 'image-paste', id, transfer, mode })
}

async function waitForResult(messages: Record<string, unknown>[], id: string): Promise<Record<string, unknown>> {
  const deadline = Date.now() + 5000
  while (Date.now() < deadline) {
    const match = messages.find(m => m.type === 'result' && m.id === id)
    if (match) return match
    await new Promise(resolve => setTimeout(resolve, 10))
  }
  throw new Error(`Timed out waiting for result ${id}`)
}

test('pasteTerminalImage never inserts a file path for an attachment', async () => {
  const sent: string[] = []
  const paths: TerminalImage[] = []
  const working: TerminalClipboard = {
    async paste(_image, _signal, sendKey) {
      sendKey()
      return true
    },
  }
  const messages: Record<string, unknown>[] = []
  let activeClipboard: TerminalClipboard | null = working
  let exited = false
  let held = false
  const files = new TerminalFileRequests(
    'session-1',
    message => messages.push(message as Record<string, unknown>),
    () => {},
    (item, mode, signal) =>
      pasteTerminalImage(item, mode, signal, {
        exited: () => exited,
        held: () => held,
        clipboard: activeClipboard,
        sendKey: () => sent.push('ctrl-v'),
        pastePath: pasted => paths.push(pasted),
      }),
  )

  // Dedicated clipboard works -> attachment mode, no file path written.
  uploadAndPaste(files, png, 'attachment', 'ok-clipboard')
  assert.deepEqual(await waitForResult(messages, 'ok-clipboard'), {
    type: 'result',
    id: 'ok-clipboard',
    ok: true,
    mode: 'attachment',
  })
  assert.deepEqual(sent, ['ctrl-v'])
  assert.equal(paths.length, 0)

  // Explicit file path mode skips clipboard even when available.
  uploadAndPaste(files, png, 'path', 'explicit-path')
  assert.deepEqual(await waitForResult(messages, 'explicit-path'), {
    type: 'result',
    id: 'explicit-path',
    ok: true,
    mode: 'path',
  })
  assert.equal(sent.length, 1)
  assert.equal(paths.length, 1)

  // Tool without clipboard shortcut or machine without Xvfb/GTK fails without touching input.
  activeClipboard = null
  uploadAndPaste(files, png, 'attachment', 'no-clipboard')
  assert.deepEqual(await waitForResult(messages, 'no-clipboard'), {
    type: 'result',
    id: 'no-clipboard',
    ok: false,
    message: 'Image clipboard unavailable for this tool or machine.',
  })
  assert.equal(paths.length, 1)

  // Clipboard helper unable to deliver (helper died / timed out) fails without touching input.
  activeClipboard = {
    async paste() {
      return false
    },
  }
  uploadAndPaste(files, png, 'attachment', 'clipboard-declined')
  assert.deepEqual(await waitForResult(messages, 'clipboard-declined'), {
    type: 'result',
    id: 'clipboard-declined',
    ok: false,
    message: 'The coding tool did not read the clipboard image.',
  })
  assert.equal(paths.length, 1)

  // Operational errors (delivery in flight, exited tool, busy clipboard) do not fall back to path.
  activeClipboard = working
  held = true
  uploadAndPaste(files, png, 'attachment', 'held-error')
  const heldResult = await waitForResult(messages, 'held-error')
  assert.equal(heldResult.ok, false)
  assert.match(String(heldResult.message), /receiving a message/)
  assert.equal(paths.length, 1)
  held = false

  activeClipboard = {
    async paste() {
      throw new Error('The agent is still reading the previous image.')
    },
  }
  uploadAndPaste(files, png, 'attachment', 'busy-error')
  const busyResult = await waitForResult(messages, 'busy-error')
  assert.equal(busyResult.ok, false)
  assert.match(String(busyResult.message), /previous image/)
  assert.equal(paths.length, 1)

  exited = true
  uploadAndPaste(files, png, 'attachment', 'exited-error')
  const exitedResult = await waitForResult(messages, 'exited-error')
  assert.equal(exitedResult.ok, false)
  assert.match(String(exitedResult.message), /coding tool exited/)
  assert.equal(paths.length, 1)

  files.close()
})

async function startChatTerminal(t: TestContext, imagesEnabled: boolean) {
  const home = machine(t)
  mkdirSync(statePath('chats'), { recursive: true })
  process.chdir(statePath())
  const session = record(home, 'claude', uuid, {
    rootDir: '/workspace',
    storage: harness('claude').storage('/workspace/claude'),
  })
  await register(session)
  const socketPath = socketAddress(chatSocket(session.id))
  const server = createServer(peer => {
    const decoder = new FrameDecoder()
    peer.on('data', bytes => {
      for (const frame of decoder.feed(Buffer.from(bytes))) {
        if (frame.kind !== 'C') continue
        const msg = JSON.parse(frame.payload.toString())
        if (msg.type === 'hello') {
          peer.write(
            terminalControl({
              type: 'welcome',
              info: {
                activity: {
                  state: 'idle',
                  blockedKind: null,
                  progress: null,
                  completionId: null,
                  observation: 'current',
                  detail: null,
                  observedAt: null,
                  updatedAt: null,
                },
                images: imagesEnabled,
                models: [],
                model: null,
                modes: [],
                mode: null,
              },
              journal: { entries: [] },
            }),
          )
        }
      }
    })
  })
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject)
    server.listen(socketPath, () => resolve())
  })
  const view = new ChatTerminal(session.id, 100, 24)
  const decoder = new FrameDecoder()
  const controls: Record<string, unknown>[] = []
  let output = ''
  view.on('data', chunk => {
    for (const frame of decoder.feed(Buffer.from(chunk))) {
      if (frame.kind === 'C') controls.push(JSON.parse(frame.payload.toString()))
      if (frame.kind === 'O') output += frame.payload.toString()
    }
  })
  t.after(() => {
    view.destroy()
    server.close()
  })
  const deadline = Date.now() + 5000
  while (!controls.some(m => m.type === 'ready')) {
    if (Date.now() > deadline) throw new Error('ChatTerminal did not become ready')
    await new Promise(resolve => setTimeout(resolve, 10))
  }
  const paste = async (bytes: Buffer, mode: ImagePasteMode, id: string) => {
    const transfer = 'chat-' + id
    for (let offset = 0; offset < bytes.length; offset += terminalFileChunk) {
      const chunk = bytes.subarray(offset, offset + terminalFileChunk)
      view.write(
        terminalControl({
          type: 'image-write',
          id: `write-${id}-${offset}`,
          transfer,
          mime: 'image/png',
          size: bytes.length,
          offset,
          chunk: chunk.toString('base64'),
        }),
      )
    }
    view.write(terminalControl({ type: 'image-paste', id, transfer, mode }))
    return waitForResult(controls, id)
  }
  return { home, session, paste, output: () => output }
}

test('pasteChatImage keeps attachment and path requests separate', async () => {
  let imagesEnabled = false
  let draftCount = 0
  let attached = 0
  let pastedPaths = 0
  const messages: Record<string, unknown>[] = []
  const files = new TerminalFileRequests(
    'session-chat',
    message => messages.push(message as Record<string, unknown>),
    () => {},
    (item, mode) =>
      pasteChatImage(item, mode, {
        imagesEnabled,
        draftCount,
        attach: () => {
          attached++
          draftCount++
        },
        pastePath: () => {
          pastedPaths++
        },
      }),
  )

  // Agent without image capability returns an error.
  uploadAndPaste(files, png, 'attachment', 'chat-no-images')
  assert.deepEqual(await waitForResult(messages, 'chat-no-images'), {
    type: 'result',
    id: 'chat-no-images',
    ok: false,
    message: 'This agent does not accept image attachments.',
  })
  assert.equal(attached, 0)
  assert.equal(pastedPaths, 0)

  // Agent with image capability & image <= 5 MiB -> inline draft attachment.
  imagesEnabled = true
  uploadAndPaste(files, png, 'attachment', 'chat-inline')
  assert.deepEqual(await waitForResult(messages, 'chat-inline'), {
    type: 'result',
    id: 'chat-inline',
    ok: true,
    mode: 'attachment',
  })
  assert.equal(attached, 1)
  assert.equal(pastedPaths, 0)

  // Explicit path mode skips inline attachment even when supported.
  uploadAndPaste(files, png, 'path', 'chat-explicit-path')
  assert.deepEqual(await waitForResult(messages, 'chat-explicit-path'), {
    type: 'result',
    id: 'chat-explicit-path',
    ok: true,
    mode: 'path',
  })
  assert.equal(attached, 1)
  assert.equal(pastedPaths, 1)

  // Image larger than 5 MiB returns an error.
  const oversized = Buffer.alloc(chatHost.maxImageBytes + 1024, 0x7a)
  png.copy(oversized)
  uploadAndPaste(files, oversized, 'attachment', 'chat-oversized')
  assert.deepEqual(await waitForResult(messages, 'chat-oversized'), {
    type: 'result',
    id: 'chat-oversized',
    ok: false,
    message: 'Chat images must be 5 MiB or smaller.',
  })
  assert.equal(attached, 1)
  assert.equal(pastedPaths, 1)

  // Prompt draft limit still errors cleanly instead of silently mixing modes.
  draftCount = chatHost.maxFiles
  uploadAndPaste(files, png, 'attachment', 'chat-limit')
  const limitResult = await waitForResult(messages, 'chat-limit')
  assert.equal(limitResult.ok, false)
  assert.match(String(limitResult.message), /Attach at most/)
  assert.equal(pastedPaths, 1)

  files.close()
})

test(
  'ChatTerminal reports unsupported attachments without inserting a path',
  { skip: process.platform === 'win32' && 'Unix domain sockets require POSIX' },
  async t => {
    const previousCwd = process.cwd()
    t.after(() => process.chdir(previousCwd))
    // Agent without image support returns an error.
    const withoutImages = await startChatTerminal(t, false)
    assert.deepEqual(await withoutImages.paste(png, 'attachment', 'no-images'), {
      type: 'result',
      id: 'no-images',
      ok: false,
      message: 'This agent does not accept image attachments.',
    })
    assert.doesNotMatch(withoutImages.output(), /clipboard.*\.png/)

    // A capable agent receives the image in its draft.
    const withImages = await startChatTerminal(t, true)
    assert.deepEqual(await withImages.paste(png, 'attachment', 'inline'), {
      type: 'result',
      id: 'inline',
      ok: true,
      mode: 'attachment',
    })
    assert.match(withImages.output(), /\[Image 1\]/)

    const oversized = Buffer.alloc(chatHost.maxImageBytes + 1024, 0x7a)
    png.copy(oversized)
    assert.deepEqual(await withImages.paste(oversized, 'attachment', 'oversized'), {
      type: 'result',
      id: 'oversized',
      ok: false,
      message: 'Chat images must be 5 MiB or smaller.',
    })
    assert.doesNotMatch(withImages.output(), /clipboard.*\.png/)
    assert.equal((await withImages.paste(png, 'path', 'explicit')).mode, 'path')
    const dir = statePath('clipboard', withImages.session.id)
    const [name] = readdirSync(dir)
    assert.match(name, /\.png$/)
    assert.deepEqual(readFileSync(statePath('clipboard', withImages.session.id, name)), png)
  },
)

test('clipboardOsc52 validates and wraps base64 clipboard payloads for OSC 52 forwarding', () => {
  const hello = Buffer.from('hello from codex 你好\n', 'utf8').toString('base64')
  assert.equal(clipboardOsc52(hello)?.toString('ascii'), `\x1b]52;c;${hello}\x07`)

  // Boundary: exact 1 MiB raw payload is accepted; 1 MiB + 1 byte is rejected.
  const exactLimit = Buffer.alloc(1024 * 1024, 0x61).toString('base64')
  assert.equal(clipboardOsc52(exactLimit)?.length, `\x1b]52;c;${exactLimit}\x07`.length)
  const overLimit = Buffer.alloc(1024 * 1024 + 1, 0x61).toString('base64')
  assert.equal(clipboardOsc52(overLimit), null)

  // Reject empty, non-string, malformed base64, and control-character injection attempts.
  assert.equal(clipboardOsc52(''), null)
  assert.equal(clipboardOsc52(null), null)
  assert.equal(clipboardOsc52(123), null)
  assert.equal(clipboardOsc52('abc'), null)
  assert.equal(clipboardOsc52('===='), null)
  assert.equal(clipboardOsc52('aGVs\x07\x1b[2J'), null)
  assert.equal(clipboardOsc52('aGVs;bG8='), null)
  assert.equal(clipboardOsc52('?'), null)
})
