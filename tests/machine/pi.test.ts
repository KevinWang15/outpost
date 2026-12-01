// Pi and omp: their shared session files, the launch options and the files
// Outpost installs for them, and keeping their stores apart.
import assert from 'node:assert/strict'
import { mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import test, { type TestContext } from 'node:test'
import { harness } from '../../machine/harnesses'
import type { Launch } from '../../machine/harnesses/harness'
import { catalog, readBatch } from '../../machine/history'
import { searchConversations } from '../../machine/search'
import { machine, record, tools, uuid } from './fixtures'

const pi = harness('pi')
const omp = harness('omp')
const entry = (id: string, role: string, content: unknown, extra: object = {}) => ({
  type: 'message',
  id,
  parentId: null,
  timestamp: '2026-11-30T01:00:00.000Z',
  message: { role, content, ...extra },
})
const conversation = [
  entry('a', 'user', 'Fix the 缓存 bug'),
  entry(
    'b',
    'assistant',
    [
      { type: 'thinking', thinking: 'THINKING_SECRET' },
      { type: 'toolCall', id: 'c1', name: 'bash', arguments: { command: 'make test' } },
    ],
    { stopReason: 'toolUse' },
  ),
  entry('c', 'toolResult', [{ type: 'text', text: 'All tests pass' }], { toolCallId: 'c1', toolName: 'bash' }),
  entry('d', 'user', [{ type: 'text', text: 'Context Outpost did not type' }], { synthetic: true }),
  entry('e', 'assistant', [{ type: 'text', text: 'Fixed.' }], { stopReason: 'stop' }),
  {
    type: 'compaction',
    id: 'f',
    parentId: 'e',
    timestamp: '2026-11-30T01:01:00.000Z',
    summary: 'They fixed a cache bug.',
  },
]

function store(t: TestContext) {
  const home = machine(t)
  tools(t, home)
  const put = (agent: string, id: string, omp: boolean) => {
    const folder = join(home, agent, 'sessions', '--projects-cache--')
    mkdirSync(folder, { recursive: true })
    const header = { type: 'session', version: 3, id, timestamp: '2026-11-30T00:00:00.000Z', cwd: '/projects/cache' }
    const lines = [...(omp ? [{ type: 'title', v: 1, title: 'Cache fix' }] : []), header, ...conversation]
    const path = join(folder, `2026-11-30T00-00-00-000Z_${id}.jsonl`)
    writeFileSync(path, lines.map(line => JSON.stringify(line) + '\n').join(''))
    return path
  }
  return { home, put }
}

test('Pi and omp sessions read as the user, the agent and tools said them, each in its own store', async t => {
  const { put } = store(t)
  put('.pi/agent', uuid, false)
  put('.omp/agent', '019c0000-0000-7000-8000-000000000001', true)
  const sources = catalog([], null).sources.filter(source => source.tool === 'pi' || source.tool === 'omp')
  assert.deepEqual(sources.map(source => [source.tool, source.nativeId, source.cwd]).sort(), [
    ['omp', '019c0000-0000-7000-8000-000000000001', '/projects/cache'],
    ['pi', uuid, '/projects/cache'],
  ])
  for (const source of sources) {
    const messages = readBatch([], [{ source, checkpoint: null }]).files[0].messages
    assert.deepEqual(
      messages.map(item => [item.role, item.text]),
      [
        ['user', 'Fix the 缓存 bug'],
        ['tool', 'All tests pass'],
        ['assistant', 'Fixed.'],
        ['assistant', 'They fixed a cache bug.'],
      ],
      source.tool,
    )
    assert.ok(!JSON.stringify(messages).includes('THINKING_SECRET'))
  }
  assert.equal(searchConversations('缓存', 'pi', []).sessions.length, 1)
  assert.equal(searchConversations('缓存', 'omp', []).sessions.length, 1)
})

test('both tools share PI_CODING_AGENT_DIR, yet a session pins only its own tool’s store', async t => {
  const { home, put } = store(t)
  put('pi-store', uuid, false)
  // A Pi session pinned to its store; omp must not read Pi's sessions as its own.
  const session = record(home, 'pi', uuid, { storage: { PI_CODING_AGENT_DIR: join(home, 'pi-store') } })
  const sources = catalog([session], null).sources
  assert.deepEqual(
    sources.filter(source => source.nativeId === uuid).map(source => source.tool),
    ['pi'],
  )
  assert.deepEqual(
    searchConversations('缓存', undefined, [session]).sessions.map(item => item.tool),
    ['pi'],
  )
})

test('a turn ends with an answer that calls no tool and stopped for good', () => {
  for (const adapter of [pi, omp]) {
    const answer = (content: unknown, stopReason: string) =>
      adapter.endsTurn!(entry('x', 'assistant', content, { stopReason }), '')
    assert.equal(answer([{ type: 'text', text: 'Done.' }], 'stop'), true)
    assert.equal(answer([{ type: 'text', text: 'Out of room' }], 'length'), true)
    assert.equal(answer([{ type: 'toolCall', id: 'c', name: 'bash', arguments: {} }], 'toolUse'), false)
    assert.equal(adapter.endsTurn!(entry('x', 'user', 'Done.'), ''), false)
  }
})

test('launches: Pi names its session and loads Outpost’s extension; omp gets a plugin with Outpost’s server', async t => {
  const { home } = store(t)
  const session = record(home, 'pi', uuid, {
    config: {
      revision: 1,
      instructions: 'Be brief.',
      model: 'mock/m1',
      mode: null,
      mcpServers: {},
      args: '',
      env: {},
      proxy: null,
    },
  })
  const launch = {
    session,
    conversation: uuid,
    executable: '/bin/pi',
    environment: {},
    outpost: {
      name: 'outpost',
      command: '/bin/outpost-terminal',
      args: ['mcp'],
      env: { OUTPOST_SESSION_ID: session.id },
    },
    servers: [
      { name: 'docs', url: 'https://example.com/mcp', headers: {} },
      { name: 'local', command: '/usr/bin/local mcp', args: ['--stdio'], env: {} },
    ],
    hook: ['/bin/outpost-terminal', 'hook'],
  } satisfies Launch
  assert.match((await pi.create('/projects', {}, '/bin/pi')) ?? '', /^[0-9a-f-]{36}$/)
  assert.deepEqual(pi.resume(session, uuid), ['--session-id', uuid])
  assert.deepEqual(pi.settings(launch), ['--append-system-prompt', 'Be brief.', '--model', 'mock/m1'])
  const [flag, extension] = await pi.mcp(launch)
  assert.equal(flag, '-e')
  assert.match(readFileSync(extension, 'utf8'), /registerMcpServer[\s\S]*OUTPOST_PI_HOOK[\s\S]*session_start/)
  const environment = pi.terminalEnvironment!(launch)
  assert.deepEqual(JSON.parse(environment.OUTPOST_PI_MCP), {
    // Outpost's few tools are the model's own; the session's servers keep Pi's default.
    outpost: {
      type: 'stdio',
      command: '/bin/outpost-terminal',
      args: ['mcp'],
      env: { OUTPOST_SESSION_ID: session.id },
      exposure: 'direct',
    },
    docs: { type: 'http', url: 'https://example.com/mcp', headers: {} },
    local: { type: 'stdio', command: '/usr/bin/local mcp', args: ['--stdio'], env: {} },
  })
  assert.deepEqual(JSON.parse(environment.OUTPOST_PI_HOOK), launch.hook)

  // omp: a plugin's stdio servers run from the plugin, so each gets a script there.
  const [option, plugin] = await omp.mcp({ ...launch, session: { ...session, tool: 'omp' } })
  assert.equal(option, '--plugin-dir')
  const mcp = JSON.parse(readFileSync(join(plugin, 'mcp.json'), 'utf8'))
  assert.deepEqual(mcp.mcpServers.outpost, {
    type: 'stdio',
    command: './server-0',
    env: { OUTPOST_SESSION_ID: session.id },
  })
  assert.deepEqual(mcp.mcpServers.docs, { type: 'http', url: 'https://example.com/mcp', headers: {} })
  assert.equal(readFileSync(join(plugin, 'server-2'), 'utf8'), `#!/bin/sh\nexec '/usr/bin/local mcp' '--stdio' "$@"\n`)
  assert.equal(statSync(join(plugin, 'server-0')).mode & 0o777, 0o700)
  assert.match(JSON.parse(readFileSync(join(plugin, 'plugin.json'), 'utf8')).$schema, /agent-plugins\.org/)
  assert.deepEqual(await omp.hooks(launch), ['-e', extension])
  assert.deepEqual(omp.settings(launch).slice(-1), ['--allow-home'])
  // omp names a new session itself, and resumes only one it wrote.
  assert.equal(await omp.create('/projects', {}, '/bin/omp'), null)
  const ompSession = record(home, 'omp', '019c0000-0000-7000-8000-000000000002', {
    storage: { PI_CODING_AGENT_DIR: join(home, '.omp/agent') },
  })
  assert.deepEqual(omp.resume(ompSession, '019c0000-0000-7000-8000-000000000002'), [])
})

test('interactive launches are the TUIs, not their subcommands or one-shot modes', () => {
  for (const args of [[], ['--session-id', uuid], ['-c']]) assert.equal(pi.isInteractiveInvocation(args), true)
  for (const args of [['-p', 'hi'], ['--mode', 'rpc'], ['install', 'x'], ['--help']])
    assert.equal(pi.isInteractiveInvocation(args), false)
  for (const args of [[], ['--resume', uuid]]) assert.equal(omp.isInteractiveInvocation(args), true)
  for (const args of [['acp'], ['-p', 'hi'], ['plugin', 'list'], ['--version']])
    assert.equal(omp.isInteractiveInvocation(args), false)
})
