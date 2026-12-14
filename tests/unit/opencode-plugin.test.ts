import assert from 'node:assert/strict'
import test, { type TestContext } from 'node:test'

type PluginHooks = {
  'chat.message': (input: { sessionID: string }) => Promise<void>
  event: (input: { event: { type: string; properties: Record<string, unknown> } }) => Promise<void>
}

const pluginUrl = new URL('../../crates/outpost-machine/src/harnesses/opencode/terminal.mjs', import.meta.url)

async function loadPlugin(t: TestContext, resume?: string) {
  const reports: string[] = []
  const { argv, env } = process
  const tty = Object.getOwnPropertyDescriptor(process.stdout, 'isTTY')
  t.after(() => {
    process.argv = argv
    process.env = env
    if (tty) Object.defineProperty(process.stdout, 'isTTY', tty)
    else delete (process.stdout as { isTTY?: boolean }).isTTY
  })
  process.env = {
    ...env,
    OUTPOST_DRIVER: 'terminal',
    OUTPOST_OPENCODE_HOOK: JSON.stringify([process.execPath, '-e', '']),
  }
  process.argv = [process.execPath, 'opencode', ...(resume ? ['--session', resume] : [])]
  Object.defineProperty(process.stdout, 'isTTY', { value: true, configurable: true })
  const prefix = '\x1b]7501;state='
  const suffix = ':app=opencode\x07'
  t.mock.method(process.stdout, 'write', (chunk: string) => {
    if (typeof chunk === 'string' && chunk.startsWith(prefix) && chunk.endsWith(suffix)) {
      reports.push(chunk.slice(prefix.length, -suffix.length))
    }
    return true
  })

  const { default: plugin } = await import(pluginUrl.href)
  const hooks: PluginHooks = await plugin()
  const sessionID = resume ?? 'ses_main'
  const send = (type: string, properties = {}) =>
    hooks.event({ event: { type, properties: { sessionID, ...properties } } })
  const prompt = (id = sessionID) => hooks['chat.message']({ sessionID: id })
  if (!resume) await prompt()
  return {
    reports,
    send,
    prompt,
    error: (name: string) => send('session.error', { error: { name } }),
    status: (type: string) => send('session.status', { status: { type } }),
  }
}

test('OpenCode recovers from overflow during auto-compaction without flashing an error', async t => {
  const { error, status, reports } = await loadPlugin(t)
  await error('ContextOverflowError')
  await status('busy')
  await status('idle')
  assert.deepEqual(reports, ['working', 'done'])
})

test('OpenCode reports overflow if compaction never starts', async t => {
  const { error, status, reports } = await loadPlugin(t)
  await error('ContextOverflowError')
  await status('idle')
  assert.deepEqual(reports, ['working', 'error'])
})

test('OpenCode keeps a fatal error across idle until a retry', async t => {
  const { error, status, reports } = await loadPlugin(t)
  await error('APIError')
  assert.deepEqual(reports, ['working', 'error'])
  await status('idle')
  await status('retry')
  await status('idle')
  assert.deepEqual(reports, ['working', 'error', 'working', 'done'])
})

test('OpenCode returns to idle on Escape', async t => {
  const { error, status, reports } = await loadPlugin(t)
  await error('MessageAbortedError')
  await status('idle')
  assert.deepEqual(reports, ['working', 'idle'])
})

test('OpenCode preserves the reason for a blocked turn', async t => {
  const { send, reports } = await loadPlugin(t)
  await send('permission.asked')
  await send('permission.replied')
  await send('question.asked')
  assert.deepEqual(reports, ['working', 'blocked:kind=permission', 'working', 'blocked:kind=question'])
})

test('OpenCode tracks resumed sessions and ignores startup idle and child prompts', async t => {
  const { prompt, send, status, reports } = await loadPlugin(t, 'ses_resumed')
  await status('idle')
  await status('busy')
  await status('idle')
  await send('session.created', { info: { id: 'ses_child', parentID: 'ses_resumed' } })
  await prompt('ses_child')
  assert.deepEqual(reports, ['working', 'done'])
})
