// Nex: one JSONL file per session, conversations a terminal learns from the file
// the running Nex holds open, and the conversation view a reopened chat replays.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdirSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import test, { type TestContext } from 'node:test'
import { harness } from '../../machine/harnesses'
import type { Nex } from '../../machine/harnesses/nex'
import { catalog, readBatch } from '../../machine/history'
import { searchConversations } from '../../machine/search'
import { machine, record, tools } from './fixtures'

const nex = harness('nex') as Nex
const message = (id: string, role: string, content: string, extra: object = {}) => ({
  type: 'message',
  time: '2026-11-30T01:00:00Z',
  msg: { id, role, content, ...extra },
})

function setup(t: TestContext) {
  const home = machine(t)
  tools(t, home)
  const sessions = join(home, '.config', 'nex', 'sessions')
  mkdirSync(sessions, { recursive: true })
  const put = (id: string, rows: object[]) => {
    const path = join(sessions, `${id}.jsonl`)
    writeFileSync(
      path,
      [{ type: 'session', time: '2026-11-30T00:00:00Z', cwd: '/projects/nex' }, ...rows]
        .map(row => JSON.stringify(row) + '\n')
        .join(''),
    )
    return path
  }
  return { home, sessions, put }
}

test('Nex sessions are conversations with their directory, read as the user and the agent said them', async t => {
  const { put } = setup(t)
  put('0e90f078', [
    message('m1', 'user', 'Fix the 缓存 invalidation'),
    message('m2', 'assistant', '', { tool_calls: [{ id: 'c1', name: 'Bash', input: '{"input":"make test"}' }] }),
    message('m3', 'user', '', { tool_result: { tool_call_id: 'c1', content: 'All tests pass' } }),
    message('m4', 'user', 'Watchdog: continue', { synthetic: true }),
    message('m5', 'user', '[steer]\nalso update the docs', { synthetic: true }),
    message('m6', 'assistant', 'Fixed, and the docs say so.'),
  ])
  const sources = catalog([], null).sources.filter(source => source.tool === 'nex')
  assert.deepEqual(
    sources.map(source => [source.nativeId, source.cwd]),
    [['0e90f078', '/projects/nex']],
  )
  const messages = readBatch([], [{ source: sources[0], checkpoint: null }]).files[0].messages
  assert.deepEqual(
    messages.map(item => [item.role, item.text]),
    [
      ['user', 'Fix the 缓存 invalidation'],
      ['tool', 'All tests pass'],
      ['user', 'also update the docs'],
      ['assistant', 'Fixed, and the docs say so.'],
    ],
  )
  assert.equal(searchConversations('缓存', 'nex', []).sessions.length, 1)
})

test('a turn ends with an answer that calls no tool and is not continued', () => {
  const ends = (content: string, extra: object = {}) => nex.endsTurn(message('x', 'assistant', content, extra))
  assert.equal(ends('Done.'), true)
  assert.equal(ends('Here is the plan:'), false, 'Nex continues an answer ending with a colon')
  assert.equal(ends(''), false)
  assert.equal(ends('Running tests', { tool_calls: [{ id: 'c', name: 'Bash', input: '{}' }] }), false)
  assert.equal(nex.endsTurn(message('x', 'user', 'Done.')), false)
})

test('a reopened conversation shows what Nex shows: clears, compactions and undos applied', async t => {
  const { home, put } = setup(t)
  put('1a2b3c4d', [
    message('a', 'user', 'Before the clear'),
    { type: 'clear' },
    message('b', 'user', 'First question'),
    message('c', 'assistant', 'First answer'),
    message('d', 'user', 'Second question'),
    message('e', 'assistant', 'Second answer'),
    {
      type: 'compact',
      summary: { id: 's', role: 'user', content: 'Previous context (compacted):\nThey asked twice.', synthetic: true },
      tail_from: 'd',
    },
    message('f', 'user', 'Third question'),
    message('g', 'assistant', 'Third answer'),
    { type: 'undo', anchor_id: 'f' },
    message('h', 'user', 'Third question, again'),
    message('i', 'assistant', 'Better third answer'),
  ])
  assert.deepEqual(
    [...nex.messages(home, '1a2b3c4d')].map(item => [item.role, item.text]),
    [
      ['assistant', 'Previous context (compacted):\nThey asked twice.'],
      ['user', 'Second question'],
      ['assistant', 'Second answer'],
      ['user', 'Third question, again'],
      ['assistant', 'Better third answer'],
    ],
  )
  assert.deepEqual([...nex.messages(home, 'ffffffff')], [])
})

test('a running Nex names its conversation by the session file it holds open', async t => {
  const { home, put } = setup(t)
  const path = put('5e55a0f1', [])
  put('0ther000', [])
  const session = record(home, 'nex', '', { storage: nex.storage(home), conversation: null, conversations: [] })
  // Nex keeps its own session file open for as long as it runs.
  const child = spawn(process.execPath, [
    '-e',
    `require('fs').openSync(${JSON.stringify(path)}, 'a'); setInterval(() => {}, 1000)`,
  ])
  t.after(() => child.kill())
  let found: string | null = null
  for (let i = 0; i < 100 && !found; i++) {
    found = nex.openConversation(child.pid!, session)
    if (!found) await new Promise(resolve => setTimeout(resolve, 50))
  }
  assert.equal(found, '5e55a0f1')
  // A session file of another store, or none at all, names nothing.
  const elsewhere = record(home, 'nex', '', {
    storage: nex.storage(join(home, 'other')),
    conversation: null,
    conversations: [],
  })
  assert.equal(nex.openConversation(child.pid!, elsewhere), null)
  const idle = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'])
  t.after(() => idle.kill())
  assert.equal(nex.openConversation(idle.pid!, session), null)
})

test('Nex resumes a session it kept, starts afresh after one it discarded, and names new ones itself', async t => {
  const { home, put } = setup(t)
  put('0e90f078', [message('m1', 'user', 'Hello')])
  const session = record(home, 'nex', '0e90f078', { storage: nex.storage(home) })
  assert.deepEqual(nex.resume(session, '0e90f078'), ['-r', '0e90f078'])
  assert.equal(nex.chatResumable(session, '0e90f078'), true)
  // Nex removes a session left empty; the next start is a new one.
  assert.deepEqual(nex.resume(session, 'deadbeef'), [])
  assert.equal(nex.chatResumable(session, 'deadbeef'), false)
  assert.equal(await nex.create(), null)
  assert.deepEqual(nex.terminalEnvironment({ session } as Parameters<Nex['terminalEnvironment']>[0]), {
    HC_TERMINAL_ID: `outpost-${session.id}`,
  })
})

test('interactive Nex launches are the TUI, not its subcommands or print mode', () => {
  for (const args of [[], ['-r', '0e90f078'], ['-r'], ['-p', 'work'], ['--profile', 'work', '-r']])
    assert.equal(nex.isInteractiveInvocation(args), true, args.join(' '))
  for (const args of [['acp'], ['ls'], ['update'], ['-v'], ['--help'], ['fix the build'], ['-p', 'work', 'fix it']])
    assert.equal(nex.isInteractiveInvocation(args), false, args.join(' '))
})
