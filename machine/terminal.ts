// `outpost-terminal serve`: the persistent PTY of one terminal session. It owns
// the coding tool's process, the authoritative screen, and the session's
// activity, and serves viewers, hooks and helpers on a private Unix socket.
import { createServer, type Socket } from 'node:net'
import { chmodSync, unlinkSync } from 'node:fs'
import { randomUUID } from 'node:crypto'
import { setTimeout as wait } from 'node:timers/promises'
import headless from '@xterm/headless'
import { Unicode11Addon } from '@xterm/addon-unicode11'
import {
  checkpoint,
  clearTerminal,
  headlessColors,
  imageLinks,
  placeImage,
  removeImages,
  writeHeadless,
} from '../shared/terminalCheckpoint'
import { inlineImageOsc, parseImageCommand, referenceCell } from '../shared/inlineImages'
import {
  terminalService,
  terminalSize,
  scrollbackLines,
  validScrollback,
  type Scrollback,
} from '../shared/terminalService'
import { chatHost } from '../shared/chatHost'
import { processProgramStatus } from '../shared/programStatus'
import { parseSessionFile, sessionFileId } from '../shared/sessionFiles'
import { keyIdRegex } from '../shared/schemas'
import { FrameDecoder, terminalControl, terminalFrame } from '../shared/node/terminalFrames'
import { isUserInput, TerminalActivity } from './activity'
import { imageExtensions } from '../shared/images'
import { saveImage } from './files'
import { configureClipboard, openTerminalClipboard } from './terminalClipboard'
import { pasteTerminalImage, TerminalFileRequests } from './terminalFileRequests'
import { TerminalAttachment } from './attachment'
import { Deliveries } from './delivery'
import { endTree } from './drivers'
import { terminalRunner } from './processes'
import { harness } from './harnesses'
import { recordEvent } from './events'
import { readRegistry, session as findSession } from './registry'
import { InlineImageRewriter, InlineImageStore } from './inlineImages'
import { Sequences } from './sequences'
import { readLaunchConfig, socketAddress, statePath } from './state'
import { openSessionProxy } from './proxies'

interface Launch {
  scrollback?: Scrollback
  socket: string
  session: string
  revision: number
  conversation: string
  command: string[]
  cwd: string
  env: Record<string, string>
  cols: number
  rows: number
  /** The machine proxy the coding tool reaches the network through, or null. */
  proxy: string | null
}
interface Viewer {
  scrollback?: Scrollback
  attachment: TerminalAttachment
  cols: number
  rows: number
  active: boolean
}

const outputQuietMs = 50
const outputDrainMs = 1000
const viewerDrainMs = 30_000
const signalMs = 12_000

export async function serveTerminal() {
  process.umask(0o077)
  // Configuration travels through a pipe, never argv or an on-disk file.
  const launch = (await readLaunchConfig()) as Launch
  if (!terminalSize(launch.cols, launch.rows) || !/^terminals\/[a-f0-9-]+\.sock$/.test(launch.socket))
    throw new Error('Invalid session configuration')
  const record = findSession(readRegistry(), launch.session)
  const adapter = harness(record.tool)
  const clients = new Map<Socket, Viewer>()
  let ended = false
  const broadcast = (packet: Buffer) => {
    for (const client of clients.values()) client.attachment.output(packet)
  }
  // Forward text copied to the private Xvfb clipboard (e.g. Codex via arboard) to
  // viewers as OSC 52. Sequences.feed() only emits complete VT sequences, so
  // broadcasting between PTY chunks never splits an in-flight escape sequence.
  const forwardClipboard = (osc52: Buffer) => {
    if (ended) return
    for (let offset = 0; offset < osc52.length; offset += 65536)
      broadcast(terminalFrame('O', osc52.subarray(offset, offset + 65536)))
  }
  const clipboard =
    adapter.definition.imagePaste === 'clipboard' ? await openTerminalClipboard(launch.env, forwardClipboard) : null
  // The session's proxy: a CONNECT listener for as long as this terminal runs.
  const proxy = launch.proxy ? await openSessionProxy(launch.proxy) : null
  const agentEnv: Record<string, string> = { ...launch.env, ...proxy?.environment() }
  configureClipboard(agentEnv, clipboard)
  const term = new headless.Terminal({
    cols: launch.cols,
    rows: launch.rows,
    scrollback: Math.max(terminalService.scrollback, scrollbackLines(launch.scrollback)),
    allowProposedApi: true,
    logLevel: 'off',
    cursorBlink: true,
  })
  term.loadAddon(new Unicode11Addon())
  term.unicode.activeVersion = '11'
  const sequences = new Sequences()
  // Inline images: placements in the grid, bytes kept for viewers to fetch.
  const inline = new InlineImageStore(() => new Set([...imageLinks(term).values()].map(tile => tile.id)))
  const inlineImages = new InlineImageRewriter(inline)
  term.parser.registerOscHandler(inlineImageOsc, data => {
    const command = parseImageCommand(data)
    if (command?.kind === 'place') placeImage(term, command.placement)
    if (command?.kind === 'remove') removeImages(term, command.id)
    return true
  })
  // Attaching a smaller viewer or losing a connection must never discard another
  // viewer's retained rows. Only an explicit settings change can reduce retention.
  function changeScrollback() {
    let lines: number = terminalService.scrollback
    for (const viewer of clients.values()) lines = Math.max(lines, scrollbackLines(viewer.scrollback))
    term.options.scrollback = lines
  }
  const sockets = new Set<Socket>()
  /** Helpers waiting for a viewer to act on their signal. */
  const signals = new Map<string, { socket: Socket; timer: NodeJS.Timeout }>()
  let controller: Socket | undefined
  let childExited = false
  let ptyEnded = false
  let listening = false
  let lastOutputAt = 0
  let drainTimer: ReturnType<typeof setTimeout> | undefined
  let restoring = 0
  const sendControl = (socket: Socket, message: object) => {
    if (!socket.destroyed && !socket.writableEnded) socket.write(terminalControl(message))
  }
  const activity = new TerminalActivity(record, launch.conversation, adapter, value => {
    broadcast(terminalControl({ type: 'activity', activity: value }))
    // A change may let a waiting message in, or settle the one in progress.
    setImmediate(() => deliveries.tick())
  })
  const pty = new Bun.Terminal({
    cols: launch.cols,
    rows: launch.rows,
    data(_terminal, data) {
      if (ended) return
      lastOutputAt = performance.now()
      const fed = sequences.feed(Buffer.from(data))
      if (!fed) return
      const complete = inlineImages.rewrite(fed, { cols: term.cols, rows: term.rows })
      // Intercept OSC 7501 in stream order: answer `?` queries before any trailing
      // DA1 probe reaches xterm, apply valid reports, and strip 7501 from viewers.
      const out: string[] = []
      processProgramStatus(complete, {
        output(text) {
          writeHeadless(term, text)
          out.push(text)
        },
        reply(sequence) {
          reply(sequence)
        },
        report(report) {
          activity.reportStatus(report)
        },
      })
      if (out.length) broadcast(terminalFrame('O', Buffer.from(out.join(''))))
    },
    exit() {
      ptyEnded = true
      if (listening) close()
    },
  })
  // The machine is the sole authority for terminal queries, including when no
  // renderer exists. Renderers forward only actual input and focus/mouse events.
  const reply = (data: string) => {
    if (!childExited && !pty.closed) pty.write(data)
  }
  term.onData(reply)
  headlessColors(term, reply)
  // Programs size inline images from the cell size; report the one images are sized with.
  term.parser.registerCsiHandler({ final: 't' }, params => {
    if (params.length !== 1) return false
    if (params[0] === 16) reply(`\x1b[6;${referenceCell.height};${referenceCell.width}t`)
    else if (params[0] === 14) reply(`\x1b[4;${term.rows * referenceCell.height};${term.cols * referenceCell.width}t`)
    else return false
    return true
  })
  const child = Bun.spawn(launch.command, {
    cwd: launch.cwd,
    env: agentEnv,
    terminal: pty,
    // A worker starts detached. On macOS its PTY child needs a new session to acquire a controlling terminal.
    detached: process.platform === 'darwin',
  })
  if (child.pid) void activity.watchConversation(child.pid, () => !childExited)

  // Messages from other sessions, channels and schedules.
  /** While a message goes in, input from viewers waits so it cannot interleave. */
  let held: (string | Buffer)[] | null = null
  const write = (data: string | Buffer) => {
    if (held) held.push(data)
    else if (!childExited) pty.write(data)
  }
  const deliveries: Deliveries = new Deliveries(record.id, {
    mode() {
      // The setting changes while the session runs; it is read only while a message waits.
      try {
        return findSession(readRegistry(), record.id).delivery
      } catch {
        return 'manual'
      }
    },
    activity: () => activity.current,
    mark: () => activity.mark(),
    answer: (mark, prompt) => activity.answer(mark, prompt),
    changed: waiting => broadcast(terminalControl({ type: 'deliveries', waiting })),
    type(text) {
      if (childExited) return
      pty.write(term.modes.bracketedPasteMode ? `\x1b[200~${text}\x1b[201~` : text)
      held = []
      // Enter on its own, after the paste, so the tool does not read it as pasted text.
      setTimeout(() => {
        const waiting = held ?? []
        held = null
        if (childExited) return
        pty.write('\r')
        for (const data of waiting) pty.write(data)
      }, 150)
    },
  })
  const deliveryTimer = setInterval(() => deliveries.tick(), 500)
  deliveryTimer.unref()
  const resize = (cols: number, rows: number) => {
    if (!terminalSize(cols, rows)) throw new Error('Invalid terminal size')
    if (childExited) return
    if (cols === term.cols && rows === term.rows) return
    term.resize(cols, rows)
    // Every viewer applies the same geometry before receiving subsequent bytes.
    broadcast(terminalControl({ type: 'geometry', cols, rows }))
    pty.resize(cols, rows)
  }
  const control = (socket: Socket | undefined) => {
    controller = socket
    const client = socket && clients.get(socket)
    if (client && !ended) resize(client.cols, client.rows)
  }
  const activeViewer = () => [...clients].reverse().find(([, client]) => client.active)?.[0]
  /** Outpost asked the session to stop: its exit is not the tool's own. */
  let stopping = false
  const stop = async () => {
    stopping = true
    if (!childExited && child.pid) await endTree(child.pid)
    close()
  }

  /** Requests from processes that do not view the terminal. */
  const oneShot = (socket: Socket, message: Record<string, unknown>) => {
    switch (message.type) {
      case 'status':
        sendControl(socket, {
          type: 'status',
          version: terminalService.version,
          protocol: terminalService.protocol,
          pid: process.pid,
          clients: clients.size,
          activity: activity.current,
          revision: launch.revision,
        })
        return socket.end()
      case 'stop':
        sendControl(socket, { type: 'result', ok: true })
        socket.end()
        return void stop()
      case 'acknowledge':
        sendControl(socket, { type: 'result', ok: activity.acknowledge(String(message.completionId)) })
        return socket.end()
      case 'hook':
        // From `outpost-terminal hook`, run when a tool switches conversations. The
        // coding tool leads this terminal's process session (setsid); only it decides
        // the session's conversation. Programs in other process sessions, such as a
        // tool's background service, carry the binding too but are ignored
        // (docs/CONVERSATIONS.md).
        if (typeof message.runner === 'number' && terminalRunner(child.pid, message.runner))
          void activity.sessionEvent((message.payload ?? {}) as Record<string, unknown>)
        sendControl(socket, { type: 'result', ok: true })
        return socket.end()
      case 'deliver': {
        // From the node: a message for the agent, typed in when nothing is in the way.
        if (
          typeof message.key !== 'string' ||
          !keyIdRegex.test(message.key) ||
          typeof message.text !== 'string' ||
          !Array.isArray(message.files) ||
          message.files.length > chatHost.maxFiles ||
          !message.files.every(sessionFileId)
        )
          throw new Error('Invalid message for the session')
        sendControl(socket, {
          type: 'result',
          ok: true,
          delivery: deliveries.add(message.key, message.text, message.files),
        })
        return socket.end()
      }
      case 'undeliver':
        sendControl(socket, { type: 'result', ok: deliveries.remove(message.key) })
        return socket.end()
      case 'deliveries':
        if (!Array.isArray(message.keys) || message.keys.length > 100) throw new Error('Invalid delivery query')
        sendControl(socket, { type: 'result', ok: true, deliveries: deliveries.status(message.keys.map(String)) })
        return socket.end()
      case 'file':
        deliveries.published(parseSessionFile(message.file))
        broadcast(terminalControl({ type: 'files' }))
        sendControl(socket, { type: 'result', ok: true })
        return socket.end()
      case 'signal': {
        // From `outpost-terminal open|signal`: the most recent viewer acts on it.
        const viewer = activeViewer() ?? [...clients.keys()].at(-1)
        if (!viewer) {
          sendControl(socket, {
            type: 'result',
            ok: false,
            message: 'No terminal client is connected to this session.',
          })
          return socket.end()
        }
        const id = randomUUID()
        const timer = setTimeout(() => {
          signals.delete(id)
          sendControl(socket, { type: 'result', ok: false, message: 'Outpost did not respond in time.' })
          socket.end()
        }, signalMs)
        signals.set(id, { socket, timer })
        socket.setTimeout(0)
        return clients.get(viewer)!.attachment.output(terminalControl({ type: 'signal', id, signal: message.signal }))
      }
    }
    throw new Error('Unknown terminal operation')
  }

  let nextImagePaste = 0
  const server = createServer(socket => {
    sockets.add(socket)
    const files = new TerminalFileRequests(
      record.id,
      message => clients.get(socket)?.attachment.output(terminalControl(message)),
      () => broadcast(terminalControl({ type: 'files' })),
      async (image, mode, signal) => {
        const delay = Math.ceil(nextImagePaste - performance.now())
        if (mode === 'attachment' && delay > 0) await wait(delay, undefined, { signal })
        const delivered = await pasteTerminalImage(image, mode, signal, {
          strategy: adapter.definition.imagePaste,
          exited: () => childExited || ended,
          held: () => Boolean(held),
          clipboard,
          sendKey: () => {
            write('\x16')
            activity.input()
            deliveries.input('image')
          },
          pastePath: item => {
            const path = saveImage(record.id, imageExtensions[item.mime], item.bytes)
            write(term.modes.bracketedPasteMode ? `\x1b[200~${path}\x1b[201~` : path)
            deliveries.input(path)
            activity.input()
          },
        })
        // Codex suppresses a repeated paste key within 250 ms. Start the interval
        // at clipboard receipt, when the previous key has reached the composer.
        if (delivered === 'clipboard' && record.tool === 'codex') nextImagePaste = performance.now() + 250
        return delivered
      },
      inline,
    )
    socket.once('close', () => files.close())
    socket.setTimeout(10_000, () => socket.destroy())
    socket.on('error', () => {})
    socket.on('close', () => {
      sockets.delete(socket)
      clients.delete(socket)
      deliveries.draft(socket, false)
      if (controller === socket) control(activeViewer() ?? [...clients.keys()].at(-1))
    })
    const decoder = new FrameDecoder()
    let attached = false
    socket.on('data', bytes => {
      try {
        for (const packet of decoder.feed(Buffer.from(bytes))) {
          // Shutdown owns socket closure: a restoring viewer must flush its
          // ordered snapshot/output/exit queue before sending EOF.
          if (ended) return
          if (packet.kind === 'I') {
            if (!attached || packet.payload.length > 64 * 1024) throw new Error('Invalid terminal input')
            write(packet.payload)
            // Focus reports are automatic; anything else is the user typing.
            if (isUserInput(packet.payload)) {
              activity.input()
              deliveries.input(packet.payload)
            }
            continue
          }
          if (packet.kind !== 'C') throw new Error('Invalid terminal frame')
          const message = JSON.parse(packet.payload.toString())
          if (!attached && message.type !== 'attach') {
            oneShot(socket, message)
          } else if (message.type === 'attach' && !attached) {
            if (message.protocol !== terminalService.protocol)
              throw new Error(
                'Terminal service protocol mismatch; install the current Outpost machine service and restart this session',
              )
            if (!terminalSize(message.cols, message.rows)) throw new Error('Invalid terminal size')
            // Bound concurrent copies of a live grid while other viewers attach.
            if (restoring >= 2) {
              sendControl(socket, {
                type: 'error',
                retryable: true,
                message: 'Other viewers are restoring. Trying again shortly.',
              })
              socket.end()
              return
            }
            // A newly loading/hidden viewer must not resize an existing viewer.
            // It takes control only when the UI reports activation after ready.
            if (!controller) resize(message.cols, message.rows)
            if (message.scrollback !== undefined && !validScrollback(message.scrollback))
              throw new Error('Invalid scrollback limit')
            const attachment = new TerminalAttachment(socket)
            clients.set(socket, {
              attachment,
              cols: message.cols,
              rows: message.rows,
              active: false,
              scrollback: message.scrollback,
            })
            term.options.scrollback = Math.max(
              term.options.scrollback ?? terminalService.scrollback,
              scrollbackLines(message.scrollback),
            )
            const parts = checkpoint(term, scrollbackLines(message.scrollback))
            restoring++
            attached = true
            controller ??= socket
            socket.setTimeout(0)
            // The capture above is atomic; subsequent bytes/geometry queue in
            // this attachment while encoding and transport yield to the PTY.
            void attachment
              .restore(parts)
              .catch(error => {
                if (!socket.destroyed) {
                  sendControl(socket, { type: 'error', message: (error as Error).message })
                  socket.destroy()
                }
              })
              .finally(() => {
                restoring--
              })
            attachment.output(terminalControl({ type: 'activity', activity: activity.current }))
            attachment.output(terminalControl({ type: 'deliveries', waiting: deliveries.count }))
          } else if (files.handle(message)) {
            continue
          } else if (message.type === 'draft') {
            // The viewer's message box has text: messages wait until it is sent or cleared.
            if (typeof message.active !== 'boolean') throw new Error('Invalid draft state')
            deliveries.draft(socket, message.active)
          } else if (message.type === 'deliver-now') {
            deliveries.deliverNow()
          } else if (message.type === 'ping') {
            sendControl(socket, { type: 'result', id: message.id, ok: true })
          } else if (message.type === 'acknowledge') {
            // Idempotent: a concurrent keystroke, viewer, or newer turn may have already cleared it.
            activity.acknowledge(String(message.completionId))
            sendControl(socket, { type: 'result', id: message.id, ok: true })
          } else if (message.type === 'signal-result') {
            const waiting = signals.get(message.id)
            if (!waiting) continue
            signals.delete(message.id)
            clearTimeout(waiting.timer)
            sendControl(waiting.socket, { type: 'result', ok: message.ok === true, message: message.message })
            waiting.socket.end()
          } else if (message.type === 'clear') {
            // Clear the authoritative buffer, then apply the same operation in
            // every viewer's ordered stream. No bytes are sent to the coding tool.
            clearTerminal(term)
            broadcast(terminalControl({ type: 'clear' }))
            sendControl(socket, { type: 'result', id: message.id, ok: true })
          } else if (message.type === 'scrollback') {
            if (!validScrollback(message.lines)) throw new Error('Invalid scrollback limit')
            clients.get(socket)!.scrollback = message.lines
            changeScrollback()
          } else if (message.type === 'resize') {
            if (!terminalSize(message.cols, message.rows)) throw new Error('Invalid terminal size')
            const client = clients.get(socket)!
            client.cols = message.cols
            client.rows = message.rows
            if (controller === socket) resize(message.cols, message.rows)
          } else if (message.type === 'focus') {
            if (typeof message.active !== 'boolean') throw new Error('Invalid terminal focus')
            const client = clients.get(socket)!
            client.active = message.active
            // Insertion order records activation recency as well as attachment.
            if (client.active) {
              clients.delete(socket)
              clients.set(socket, client)
              control(socket)
            } else if (controller === socket) control(activeViewer() ?? socket)
          } else if (message.type === 'send' || message.type === 'paste') {
            if (typeof message.data !== 'string' || Buffer.byteLength(message.data) > 64 * 1024)
              throw new Error('Input exceeds 64 KiB')
            let data = message.data
            if (message.type === 'paste' && term.modes.bracketedPasteMode) data = `\x1b[200~${data}\x1b[201~`
            if (childExited) {
              sendControl(socket, { type: 'result', id: message.id, ok: false, message: 'The coding tool exited.' })
            } else {
              write(data)
              activity.input()
              deliveries.input(message.data)
              sendControl(socket, { type: 'result', id: message.id, ok: true })
            }
          } else throw new Error('Unknown terminal operation')
        }
      } catch (error) {
        sendControl(socket, { type: 'error', message: (error as Error).message })
        socket.end()
      }
    })
  })
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject)
    server.listen(socketAddress(launch.socket), () => {
      if (process.platform !== 'win32') chmodSync(statePath(launch.socket), 0o600)
      resolve()
    })
  })
  const close = () => {
    if (ended) return
    ended = true
    clearTimeout(drainTimer)
    clearInterval(deliveryTimer)
    activity.exited()
    deliveries.exited()
    for (const { socket, timer } of signals.values()) {
      clearTimeout(timer)
      sendControl(socket, { type: 'result', ok: false, message: 'The terminal client disconnected.' })
      socket.end()
    }
    for (const client of clients.values()) client.attachment.end()
    for (const socket of sockets) {
      if (!clients.has(socket)) socket.end()
    }
    server.close()
    try {
      unlinkSync(statePath(launch.socket))
    } catch {
      /* Already removed during explicit termination. */
    }
    clipboard?.close()
    void proxy?.close()
    pty.close()
    term.dispose()
    // Slow readers cannot retain a dead service indefinitely. Healthy viewers
    // finish naturally after their queued output and exit frame have flushed.
    setTimeout(() => process.exit(0), viewerDrainMs).unref()
  }
  process.on('SIGHUP', () => {}) // SSH/client lifetime never owns this process.
  process.on('SIGTERM', () => void stop())
  process.on('SIGINT', () => void stop())
  listening = true
  recordEvent({ type: 'started', session: record.id, driver: 'terminal' })
  if (ptyEnded) close()
  // A reusable Bun.Terminal retains its slave descriptor; its exit callback
  // reports stream closure, not child exit. The coding process owns session
  // lifetime. Drain pending output briefly, but never wait for PTY EOF or an
  // inherited descriptor held by a background descendant.
  void child.exited.then(code => {
    childExited = true
    recordEvent({
      type: 'exited',
      session: record.id,
      driver: 'terminal',
      code: stopping || typeof code !== 'number' ? null : code,
    })
    activity.exited()
    if (ended) return
    lastOutputAt = performance.now()
    const deadline = lastOutputAt + outputDrainMs
    const drained = () => {
      const now = performance.now()
      const remaining = Math.min(lastOutputAt + outputQuietMs, deadline) - now
      if (remaining > 0) drainTimer = setTimeout(drained, remaining)
      else close()
    }
    drainTimer = setTimeout(drained, outputQuietMs)
  })
}
