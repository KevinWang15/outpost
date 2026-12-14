import assert from 'node:assert/strict'
import test from 'node:test'
import { resolve } from 'node:path'
import { pathToFileURL } from 'node:url'

type PluginHooks = {
  'chat.message'?: (input: { sessionID: string }) => Promise<void>
  event?: (input: { event: { type: string; properties?: Record<string, unknown> } }) => Promise<void>
}

const pluginUrl = pathToFileURL(
  resolve(import.meta.dirname, '../../crates/outpost-machine/src/harnesses/opencode/terminal.mjs'),
).href

async function loadPlugin(argvExtra: string[] = []) {
  const reports: string[] = []
  const prevDriver = process.env.OUTPOST_DRIVER
  const prevHook = process.env.OUTPOST_OPENCODE_HOOK
  const prevArgv = process.argv
  const prevIsTTY = Object.getOwnPropertyDescriptor(process.stdout, 'isTTY')
  const prevWrite = process.stdout.write.bind(process.stdout)

  process.env.OUTPOST_DRIVER = 'terminal'
  process.env.OUTPOST_OPENCODE_HOOK = JSON.stringify([process.execPath, '-e', ''])
  process.argv = [process.execPath, 'opencode', ...argvExtra]
  Object.defineProperty(process.stdout, 'isTTY', { value: true, configurable: true })
  process.stdout.write = ((chunk: string | Uint8Array) => {
    const text = typeof chunk === 'string' ? chunk : Buffer.from(chunk).toString('utf8')
    const match = /\x1b\]7501;state=([^:\x07]+):app=opencode\x07/g
    for (const m of text.matchAll(match)) reports.push(m[1])
    return true
  }) as typeof process.stdout.write

  try {
    const mod = (await import(`${pluginUrl}?t=${Date.now()}-${Math.random()}`)) as {
      default: () => Promise<PluginHooks>
    }
    const hooks = await mod.default()
    const restore = () => {
      process.stdout.write = prevWrite
      if (prevIsTTY) Object.defineProperty(process.stdout, 'isTTY', prevIsTTY)
      else delete (process.stdout as { isTTY?: boolean }).isTTY
      process.argv = prevArgv
      if (prevDriver === undefined) delete process.env.OUTPOST_DRIVER
      else process.env.OUTPOST_DRIVER = prevDriver
      if (prevHook === undefined) delete process.env.OUTPOST_OPENCODE_HOOK
      else process.env.OUTPOST_OPENCODE_HOOK = prevHook
    }
    return { hooks, reports, restore }
  } catch (err) {
    process.stdout.write = prevWrite
    if (prevIsTTY) Object.defineProperty(process.stdout, 'isTTY', prevIsTTY)
    process.argv = prevArgv
    throw err
  }
}

test('opencode terminal plugin recovers cleanly across overflow auto-compaction without flashing error', async () => {
  const { hooks, reports, restore } = await loadPlugin()
  try {
    await hooks['chat.message']!({ sessionID: 'ses_main' })
    // Context overflow triggers session.error followed immediately by compaction `busy` (no `idle`).
    await hooks.event!({
      event: {
        type: 'session.error',
        properties: { sessionID: 'ses_main', error: { name: 'ContextOverflowError' } },
      },
    })
    await hooks.event!({
      event: { type: 'session.status', properties: { sessionID: 'ses_main', status: { type: 'busy' } } },
    })
    await hooks.event!({
      event: { type: 'session.status', properties: { sessionID: 'ses_main', status: { type: 'idle' } } },
    })
    assert.deepEqual(reports, ['working', 'done'])
  } finally {
    restore()
  }
})

test('opencode terminal plugin reports error when overflow compaction is disabled and session stops idle', async () => {
  const { hooks, reports, restore } = await loadPlugin()
  try {
    await hooks['chat.message']!({ sessionID: 'ses_main' })
    await hooks.event!({
      event: {
        type: 'session.error',
        properties: { sessionID: 'ses_main', error: { name: 'ContextOverflowError' } },
      },
    })
    await hooks.event!({
      event: { type: 'session.status', properties: { sessionID: 'ses_main', status: { type: 'idle' } } },
    })
    assert.deepEqual(reports, ['working', 'error'])
  } finally {
    restore()
  }
})

test('opencode terminal plugin keeps fatal error across trailing idle and clears it when session resumes busy or retry', async () => {
  const { hooks, reports, restore } = await loadPlugin()
  try {
    await hooks['chat.message']!({ sessionID: 'ses_main' })
    await hooks.event!({
      event: {
        type: 'session.error',
        properties: { sessionID: 'ses_main', error: { name: 'APIError' } },
      },
    })
    // Trailing idle right after a fatal error must not overwrite `error` with `done`.
    await hooks.event!({
      event: { type: 'session.status', properties: { sessionID: 'ses_main', status: { type: 'idle' } } },
    })
    // Resuming via `retry` or `busy` (e.g. slash command or auto-retry) clears the error latch.
    await hooks.event!({
      event: { type: 'session.status', properties: { sessionID: 'ses_main', status: { type: 'retry' } } },
    })
    await hooks.event!({
      event: { type: 'session.status', properties: { sessionID: 'ses_main', status: { type: 'idle' } } },
    })
    assert.deepEqual(reports, ['working', 'error', 'working', 'done'])
  } finally {
    restore()
  }
})

test('opencode terminal plugin treats user Esc abort as idle rather than error or done', async () => {
  const { hooks, reports, restore } = await loadPlugin()
  try {
    await hooks['chat.message']!({ sessionID: 'ses_main' })
    await hooks.event!({
      event: {
        type: 'session.error',
        properties: { sessionID: 'ses_main', error: { name: 'MessageAbortedError' } },
      },
    })
    await hooks.event!({
      event: { type: 'session.status', properties: { sessionID: 'ses_main', status: { type: 'idle' } } },
    })
    assert.deepEqual(reports, ['working', 'idle'])
  } finally {
    restore()
  }
})

test('opencode terminal plugin tracks resumed --session turns without falsely marking startup idle as done', async () => {
  const { hooks, reports, restore } = await loadPlugin(['--session', 'ses_resumed'])
  try {
    // Initial idle before any work must not trigger a bogus `done`.
    await hooks.event!({
      event: { type: 'session.status', properties: { sessionID: 'ses_resumed', status: { type: 'idle' } } },
    })
    // Running `/compact` directly on a resumed session reports working -> done.
    await hooks.event!({
      event: { type: 'session.status', properties: { sessionID: 'ses_resumed', status: { type: 'busy' } } },
    })
    await hooks.event!({
      event: { type: 'session.status', properties: { sessionID: 'ses_resumed', status: { type: 'idle' } } },
    })
    // Child subagent events remain ignored.
    await hooks.event!({
      event: {
        type: 'session.created',
        properties: { info: { id: 'ses_child', parentID: 'ses_resumed' } },
      },
    })
    await hooks['chat.message']!({ sessionID: 'ses_child' })
    assert.deepEqual(reports, ['working', 'done'])
  } finally {
    restore()
  }
})
