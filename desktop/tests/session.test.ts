import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtemp, rm, readFile, writeFile } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import test, { type TestContext } from 'node:test'
import { fileURLToPath } from 'node:url'
import { randomUUID, createHash } from 'node:crypto'
import { createRequire } from 'node:module'
import { WebSocketServer } from 'ws'
import { checkpoint, writeHeadless } from '../../shared/terminalCheckpoint'
import { desktopEntryUrl, type DesktopLaunch } from '../../shared/desktopAuth'
import { scrollbackLines } from '../../shared/terminalService'
import { previewStartCommand } from '../../shared/harnesses'
import { protocolVersion, type ServerMessage } from '../../shared/protocol'
import { Preferences } from '../src/preferences'
import { ServerAccounts } from '../src/server-accounts'
import { ServerTrust } from '../src/server-trust'
import { ServerLoginStore } from '../src/server-login-store'

test('V3 browser sign-in, terminal restore, foreground completion observation and reconnect', { timeout: 20000 }, t =>
  exerciseSession(t, false),
)
test('quitting during credential persistence drains login and queued preference writes', { timeout: 20000 }, t =>
  exerciseSession(t, true),
)
async function exerciseSession(t: TestContext, quitDuringSave: boolean) {
  const { Terminal } = createRequire(import.meta.url)('@xterm/headless') as typeof import('@xterm/headless')
  const terminal = new Terminal({ allowProposedApi: true, cols: 40, rows: 8, scrollback: scrollbackLines('unlimited') })
  writeHeadless(terminal, 'FIRST-RETAINED-ROW\r\n' + 'history row\r\n'.repeat(12000))
  writeHeadless(terminal, 'restored history\r\n\x1b[32mwide 界\x1b[0m')
  writeHeadless(terminal, '\x1b[?1049h\x1b[?1006h\x1b]8;;https://example.com/test\x1b\\alt screen\x1b]8;;\x1b\\')
  const dir = await mkdtemp(join(tmpdir(), 'outpost-native-test-'))
  const login = { account: { id: 'account', name: 'Test', email: null }, expiresAt: Date.now() + 600000 }
  const session = {
    targetId: 'machine',
    sessionId: 'session',
    title: 'Fixture',
    detail: 'Fixture terminal',
    tool: 'codex',
  }
  let credential = 'op_app_' + 'a'.repeat(43)
  let loginId = 'desktop:' + randomUUID()
  let grant = 'fixture.grant'
  const expectedAccounts: Array<string | undefined> = []
  let state = '',
    challenge = ''
  const code = 'c'.repeat(43),
    requestId = 'r'.repeat(43)
  let receivedLogout!: (respond: () => void) => void
  const logoutRequest = new Promise<() => void>(resolve => {
    receivedLogout = resolve
  })
  const server = createServer(async (req, res) => {
    if (req.url === '/api/desktop/authorizations' || req.url === '/api/desktop/token') {
      let data = ''
      for await (const chunk of req) data += chunk.toString()
      const payload = JSON.parse(data)
      res.setHeader('Content-Type', 'application/json')
      if (req.url.endsWith('authorizations')) {
        expectedAccounts.push(payload.accountId)
        state = payload.state
        challenge = payload.challenge
        res.end(JSON.stringify({ requestId }))
      } else {
        assert.equal(payload.code, code)
        assert.equal(createHash('sha256').update(payload.verifier).digest('base64url'), challenge)
        res.end(JSON.stringify({ ...login, token: credential }))
      }
      return
    }
    if (req.headers.authorization !== 'Bearer ' + credential) {
      res.writeHead(401).end()
      return
    }
    let body: unknown
    switch (req.url) {
      case '/api/desktop/logout':
        assert.equal(req.method, 'POST')
        receivedLogout(() => res.writeHead(204).end())
        return
      case '/api/desktop/account':
        body = login
        break
      case '/api/desktop/targets':
        body = [{ id: 'machine', name: 'Test machine' }]
        break
      case '/api/desktop/targets/machine/sessions':
        body = [session]
        break
      case '/api/desktop/targets/machine/sessions/session/connect':
        body = {
          title: session.title,
          targetId: session.targetId,
          sessionId: session.sessionId,
          accountId: login.account.id,
          loginId,
          server: origin,
          token: grant,
        } satisfies DesktopLaunch
        break
      default:
        res.writeHead(404).end()
        return
    }
    res.setHeader('Content-Type', 'application/json')
    res.end(JSON.stringify(body))
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  const address = server.address()
  assert(address && typeof address === 'object')
  const origin = 'http://127.0.0.1:' + address.port
  const ws = new WebSocketServer({ server })
  const seen: string[] = []
  const finished = (id: string): Extract<ServerMessage, { type: 'activity' }> => ({
    type: 'activity',
    activity: {
      state: 'finished',
      blockedKind: null,
      progress: null,
      completionId: id,
      observation: 'current',
      detail: null,
      observedAt: null,
      updatedAt: null,
    },
  })
  const png = await readFile(new URL('../../public/outpost-256.png', import.meta.url))
  const file = {
    id: 'f'.repeat(32),
    name: 'sample.png',
    size: png.length,
    source: 'published',
    mediaType: 'image/png',
    createdAt: new Date().toISOString(),
  }
  let reads = 0
  let connections = 0
  ws.on('connection', (socket, req) => {
    const url = new URL(req.url!, origin)
    assert.deepEqual(
      [url.searchParams.get('cols'), url.searchParams.get('rows')],
      connections === 1 || connections === 2 ? ['50', '12'] : ['137', '41'],
      'The first attachment and reconnects use the last measured pane size',
    )
    assert.equal(req.headers.origin, origin)
    assert.equal(url.searchParams.get('protocol'), String(protocolVersion))
    const history = url.searchParams.get('scrollback')
    assert.equal(history, connections === 0 ? '10000' : 'unlimited')
    const parts = checkpoint(terminal, scrollbackLines(history === 'unlimited' ? history : Number(history)))
    const socketLogin = loginId
    const recovering = connections === 1
    assert.equal(url.searchParams.get('token'), recovering ? 'fixture.resume' : grant)
    assert.equal(url.searchParams.get('start'), recovering ? '0' : '1')
    connections++
    const send = (v: ServerMessage) => socket.send(JSON.stringify(v))
    send({
      type: 'hello',
      resume: 'fixture.resume',
      session: { id: session.sessionId, name: session.title, tool: 'codex' },
      target: { id: session.targetId, name: 'Test machine' },
    })
    for (const part of parts) send({ type: 'restore', checkpoint: part })
    if (connections > 1) send(finished('c'.repeat(64)))
    send({ type: 'ready' })
    socket.on('message', (bytes, binary) => {
      if (binary) socket.send(bytes)
      else {
        const m = JSON.parse(bytes.toString())
        if (m.type === 'activate') send({ type: 'result', id: m.id, ok: socketLogin === loginId && m.token === grant })
        if (m.type === 'acknowledge') {
          seen.push(m.completionId)
          send({ type: 'result', ok: true, id: m.id })
        }
        if (m.type === 'file-read') {
          reads++
          if (reads === 1) send({ type: 'result', id: m.id, ok: false, message: 'Download interrupted' })
          else
            send({
              type: 'result',
              id: m.id,
              ok: true,
              chunk: png.subarray(m.offset, m.offset + 65536).toString('base64'),
            })
        }
        if (m.type === 'resize') send({ type: 'geometry', cols: m.cols, rows: m.rows })
        if (m.type === 'image-write') send({ type: 'result', id: m.id, ok: true })
        if (m.type === 'image-paste')
          send({ type: 'result', id: m.id, ok: true, mode: m.mode === 'attachment' ? 'path' : m.mode })
      }
    })
  })
  const preload = quitDuringSave ? ['--import', new URL('./hold-login-write.mjs', import.meta.url).href] : []
  const child = spawn(
    process.execPath,
    [...preload, fileURLToPath(new URL('../dist/outpost-helper.cjs', import.meta.url)), dir],
    {
      stdio: ['pipe', 'pipe', 'inherit'],
    },
  )
  t.after(async () => {
    child.kill()
    for (const client of ws.clients) client.terminate()
    ws.close()
    server.closeAllConnections()
    server.close()
    terminal.dispose()
    await rm(dir, { recursive: true, force: true })
  })
  const lines = createInterface({ input: child.stdout })
  let linkReceived = false
  let restored = ''
  const cmd = (obj: object) => child.stdin.write(JSON.stringify(obj) + '\n')
  const received = lines[Symbol.asyncIterator]()
  let pane = 0
  let firstPane = 0
  const removedPanes: number[] = []
  async function wait(
    match: (e: {
      event: string
      activity?: { completionId: string }
      state: { kind: string }
      sessions: { id: string }[]
      recent: { title: string }[]
      cols: number
      rows: number
      slot?: number
    }) => boolean,
  ) {
    for (;;) {
      const item = await received.next()
      assert(!item.done, 'helper exited')
      const e = JSON.parse(item.value)
      // Only an error the caller waits for is expected.
      if (e.event === 'error' && match(e)) return e
      assert.notEqual(e.event, 'error', e.message)
      if (e.event === 'links' && e.cells.some((cell: unknown[]) => cell[3] === 'https://example.com/test'))
        linkReceived = true
      if (e.event === 'trust') {
        assert.equal(e.origin, origin)
        cmd({ op: 'answer', id: e.id, answer: true })
      }
      if (e.event === 'browser') {
        assert.equal(e.url, origin + '/desktop/authorize?request=' + requestId)
        cmd({ op: 'link', value: 'outpost://login/' + state + '/' + code })
      }
      if (e.event === 'opened') {
        pane = e.pane
        firstPane ||= pane
        cmd({ op: 'resize', pane, cols: 137, rows: 41 })
      }
      if (e.event === 'paneRemoved') removedPanes.push(e.pane)
      if (e.event === 'accounts' && e.accounts[0]?.account.id === 'second') {
        assert.ok(removedPanes.includes(firstPane), 'the previous pane must close before publishing the new account')
        assert.ok([...e.recent, ...e.sessions].every(item => item.title !== 'Fixture'))
      }
      if (e.event === 'output') restored += Buffer.from(e.data, 'base64').toString()
      if (e.event === 'barrier') cmd({ op: 'ack', pane: e.pane, seq: e.seq })
      if (match(e)) return e
      if (e.event === 'connection' && e.state.kind === 'closed') assert.fail(e.state.message)
    }
  }
  cmd({ op: 'link', value: desktopEntryUrl({ server: origin }) })
  if (quitDuringSave) {
    await wait(e => e.event === 'credentialWriteStarted')
    const exited = once(child, 'exit')
    for (const fontSize of [12, 14, 16, 18])
      cmd({ op: 'prefs', fontSize, sound: false, localShell: null, scrollbackLines: 25000, unlimitedScrollback: true })
    child.stdin.end()
    assert.deepEqual(await exited, [0, null])
    assert.equal(JSON.parse(await readFile(join(dir, 'server-logins.json'), 'utf8'))[0].token, credential)
    assert.deepEqual(JSON.parse(await readFile(join(dir, 'preferences.json'), 'utf8')), {
      fontSize: 18,
      sound: false,
      scrollbackLines: 25000,
      unlimitedScrollback: true,
      localShell: null,
    })
    return
  }
  const catalogue = await wait(e => e.event === 'accounts' && e.sessions.length > 0)
  cmd({ op: 'choose', value: catalogue.sessions[0].id })
  const opened = await wait(e => e.event === 'opened')
  assert.equal(opened.tool, catalogue.sessions[0].tool)
  const metadata = await wait(e => e.event === 'session')
  assert.equal(metadata.tool, session.tool)
  await wait(e => e.event === 'connection' && e.state.kind === 'connected')
  // Reopen all tabs from last session: a session a pane already shows keeps that pane,
  // and a saved key that names no session is refused, each answered with its slot.
  cmd({ op: 'reopen', session: catalogue.sessions[0].id, slot: 41, window: 1 })
  assert.equal((await wait(e => e.event === 'reopened')).slot, 41)
  cmd({ op: 'reopen', session: '["not a server","a","b","c"]', slot: 42, window: 1 })
  const refused = await wait(e => e.event === 'error' && e.slot === 42)
  assert.equal(refused.op, 'reopen')
  assert.match(refused.message, /names no session/)
  assert.equal(refused.title, undefined, 'Desktop reports failed reopens together')
  cmd({ op: 'preview', pane, file })
  const failed = await wait(e => e.event === 'previewFailed')
  assert.equal(failed.id, file.id)
  cmd({ op: 'preview', pane, file })
  const preview = await wait(e => e.event === 'preview')
  assert.deepEqual(Buffer.from(preview.data, 'base64'), png)
  const completedReads = reads
  const path = join(dir, 'saved.png')
  cmd({ op: 'saveFile', pane, file, path })
  await wait(e => e.event === 'fileSaved')
  assert.deepEqual(await readFile(path), png)
  assert.equal(reads, completedReads, 'Save uses the bytes already fetched for preview')
  cmd({ op: 'image', pane, mime: 'image/png', data: png.toString('base64'), mode: 'attachment' })
  const imageNotice = await wait(e => e.event === 'notice')
  assert.equal(imageNotice.message, 'Image path pasted')
  assert.match(restored, /restored history/)
  assert.match(restored, /wide 界/)
  assert.match(restored, /alt screen/)
  assert.ok(linkReceived)
  assert.equal(JSON.parse(await readFile(join(dir, 'server-logins.json'), 'utf8'))[0].origin, origin)
  cmd({ op: 'input', pane, data: Buffer.from('live input').toString('base64') })
  await wait(e => e.event === 'output' && restored.includes('live input'))
  cmd({ op: 'resize', pane, cols: 50, rows: 12 })
  await wait(e => e.event === 'geometry' && e.cols === 50 && e.rows === 12)
  assert.ok(!restored.includes('FIRST-RETAINED-ROW'))
  const changed = once([...ws.clients][0]!, 'message')
  cmd({ op: 'prefs', fontSize: 13.5, sound: true, scrollbackLines: 10000, unlimitedScrollback: true, localShell: null })
  await wait(e => e.event === 'prefs')
  await changed
  const sync = async (marker: string) => {
    cmd({ op: 'input', pane, data: Buffer.from(marker).toString('base64') })
    await wait(e => e.event === 'output' && restored.includes(marker))
  }
  const display = async (id: string) => {
    ws.clients
      .values()
      .next()
      .value!.send(JSON.stringify(finished(id)))
    return wait(e => e.event === 'activity' && e.activity?.completionId === id)
  }
  const first = 'a'.repeat(64),
    second = 'b'.repeat(64)
  const one = await display(first)
  cmd({ op: 'ack', pane, seq: one.seq })
  cmd({ op: 'resume', pane })
  await sync('background-ready')
  assert.deepEqual(seen, [], 'waking a background pane must not acknowledge it')
  const two = await display(second)
  cmd({ op: 'focus', pane, active: true })
  cmd({ op: 'ack', pane, seq: two.seq })
  await sync('focused-first')
  assert.deepEqual(seen, [first], 'activation acknowledges the completion displayed at that instant')
  cmd({ op: 'observe', pane })
  cmd({ op: 'observe', pane })
  await sync('clicked-second')
  assert.deepEqual(seen, [first, second])
  for (const client of ws.clients) client.terminate()
  const reconnected = await wait(e => e.event === 'activity' && e.activity?.completionId === 'c'.repeat(64))
  cmd({ op: 'ack', pane, seq: reconnected.seq })
  await wait(e => e.event === 'connection' && e.state.kind === 'connected')
  await sync('viewed-reconnect')
  assert.deepEqual(seen, [first, second, 'c'.repeat(64)])
  assert.ok(restored.includes('FIRST-RETAINED-ROW'))
  assert.equal(connections, 2)
  const link = desktopEntryUrl({
    server: origin,
    accountId: login.account.id,
    session: { targetId: session.targetId, sessionId: session.sessionId },
  })
  cmd({ op: 'link', value: link })
  assert.equal((await wait(e => e.event === 'select')).pane, opened.pane)
  assert.equal(connections, 2, 'opening a session with its current login keeps the live socket')

  // The old socket may still be open when browser approval renews the app login.
  credential = 'op_app_' + 'b'.repeat(43)
  loginId = 'desktop:' + randomUUID()
  grant = 'renewed.grant'
  cmd({ op: 'link', value: link })
  const renewed = await wait(e => e.event === 'connection' && e.state.kind === 'connected')
  assert.equal(renewed.pane, opened.pane)
  assert.equal(connections, 3, 'the renewed login opens a fresh attachment in the same pane')
  assert.deepEqual(expectedAccounts, [undefined, login.account.id])
  await sync('renewed-login')
  assert.deepEqual(removedPanes, [], 'renewing the same account preserves its pane')
  login.account.id = 'second'
  session.title = 'Second workspace'
  credential = 'op_app_' + 'd'.repeat(43)
  loginId = 'desktop:' + randomUUID()
  grant = 'second.grant'
  cmd({
    op: 'link',
    value: desktopEntryUrl({
      server: origin,
      accountId: login.account.id,
      session: { targetId: session.targetId, sessionId: session.sessionId },
    }),
  })
  await wait(e => e.event === 'accounts' && e.recent.some(item => item.title === session.title))
  assert.notEqual(pane, opened.pane)
  assert.deepEqual(
    JSON.parse(await readFile(join(dir, 'recent-sessions.json'), 'utf8')).map(
      (item: { accountId: string }) => item.accountId,
    ),
    ['second'],
  )
  cmd({ op: 'logout', origin })
  const removed = await wait(e => e.event === 'paneRemoved')
  assert.equal(removed.pane, pane)
  const empty = await wait(e => e.event === 'accounts' && !e.sessions.length)
  assert.deepEqual(empty.accounts, [])
  assert.deepEqual(empty.recent, [])
  // The pane and login are gone even though the server hasn't answered.
  const finishLogout = await logoutRequest
  finishLogout()
  for (const file of ['server-logins.json', 'server-trust.json', 'recent-sessions.json'])
    assert.deepEqual(JSON.parse(await readFile(join(dir, file), 'utf8')), [])
}

test('repeated machine requests notify desktop windows only when the account state changes', async t => {
  const origin = 'https://outpost.example'
  const dir = await mkdtemp(join(tmpdir(), 'outpost-account-status-'))
  t.after(() => rm(dir, { recursive: true, force: true }))
  const trust = new ServerTrust(join(dir, 'trust.json'), async () => true)
  await trust.ensure(origin)
  const path = join(dir, 'logins.json')
  await new ServerLoginStore(path).put({
    origin,
    token: 'op_app_' + 'a'.repeat(43),
    account: { id: 'account', name: 'Fixture', email: null },
    expiresAt: Date.now() + 600_000,
  })
  const changes: Array<[string, string | null]> = []
  const accounts = new ServerAccounts(path, trust, {
    openBrowser: async () => assert.fail('unexpected sign-in'),
    failed: error => assert.fail(error),
    changed: () => {
      const { status, error } = accounts.snapshot().accounts[0]
      changes.push([status, error])
    },
  })
  t.after(() => accounts.dispose())
  await accounts.load()
  let failure = ''
  t.mock.method(globalThis, 'fetch', async () => {
    if (failure) throw new Error(failure)
    return Response.json([])
  })
  const list = () => accounts.sessionServer(origin, 'account').targets(AbortSignal.timeout(1000))
  assert.equal(accounts.snapshot().accounts[0].canCreate, true)
  assert.throws(() => accounts.sessionServer(origin, 'previous'), /Sign in/)
  await list()
  await list()
  failure = 'Server unreachable'
  await assert.rejects(list, /Server unreachable/)
  await assert.rejects(list, /Server unreachable/)
  failure = 'Connection reset'
  await assert.rejects(list, /Connection reset/)
  failure = ''
  await list()
  assert.deepEqual(changes, [
    ['connected', null],
    ['offline', 'Server unreachable'],
    ['offline', 'Connection reset'],
    ['connected', null],
  ])
  t.mock.method(globalThis, 'fetch', async () => Response.json({ error: 'Expired' }, { status: 401 }))
  await assert.rejects(list)
  assert.equal(accounts.snapshot().accounts[0].canCreate, false)
  assert.throws(() => accounts.sessionServer(origin, 'account'), /Sign in/)
})

test('sign-out clears only the selected server when revocation fails', async t => {
  const dir = await mkdtemp(join(tmpdir(), 'outpost-forget-server-'))
  t.after(() => rm(dir, { recursive: true, force: true }))
  const trust = new ServerTrust(join(dir, 'trust.json'), async () => true)
  const path = join(dir, 'logins.json')
  const store = new ServerLoginStore(path)
  const origins = ['https://retired.example', 'https://keep.example']
  for (const origin of origins) {
    await trust.ensure(origin)
    await store.put({
      origin,
      token: 'op_app_' + 'a'.repeat(43),
      account: { id: 'account', name: 'Test', email: null },
      expiresAt: Date.now() + 600000,
    })
  }
  const accounts = new ServerAccounts(path, trust, {
    changed() {},
    failed: assert.fail,
    openBrowser: async () => assert.fail(),
  })
  await accounts.load()
  const network = t.mock.method(globalThis, 'fetch', async () => {
    throw new Error('Server offline')
  })
  await Promise.all([accounts.logout(origins[0]), accounts.logout(origins[0])])
  assert.equal(network.mock.callCount(), 1)
  const restored = new ServerLoginStore(path)
  await restored.load(() => true)
  assert.deepEqual(
    restored.list().map(x => x.origin),
    [origins[1]],
  )
  const restoredTrust = new ServerTrust(join(dir, 'trust.json'), async () => false)
  await restoredTrust.load()
  assert.equal(await restoredTrust.ensure(origins[0]), false)
  assert.equal(restoredTrust.has(origins[1]), true)
  accounts.dispose()
})

test(
  'openSession command opens sessions via outbound fast path and SSH catalogue discovery',
  { timeout: 20000 },
  async t => {
    const dir = await mkdtemp(join(tmpdir(), 'outpost-open-session-test-'))
    t.after(() => rm(dir, { recursive: true, force: true }))
    const fastId = '11111111-2222-4333-8444-555555555555'
    const sshId = 'aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee'
    const credential = 'op_app_' + 'b'.repeat(43)
    const login = { account: { id: 'account', name: 'Test', email: null }, expiresAt: Date.now() + 600000 }
    const sessions = [
      { targetId: 'machine-1', sessionId: fastId, title: 'Fast Session', detail: 'outbound', tool: 'claude' },
    ]
    let connectCalls = 0
    const server = createServer((req, res) => {
      if (req.headers.authorization !== 'Bearer ' + credential) {
        res.writeHead(401).end()
        return
      }
      res.setHeader('Content-Type', 'application/json')
      if (req.url === '/api/desktop/account') return void res.end(JSON.stringify(login))
      if (req.url === '/api/desktop/targets') return void res.end(JSON.stringify([{ id: 'machine-1', name: 'Devbox' }]))
      if (req.url === '/api/desktop/targets/machine-1/sessions') return void res.end(JSON.stringify(sessions))
      const match = /^\/api\/desktop\/targets\/machine-1\/sessions\/([^/]+)\/connect$/.exec(req.url ?? '')
      if (match && req.method === 'POST') {
        const found = sessions.find(s => s.sessionId === match[1])
        if (!found) {
          res.writeHead(404).end()
          return
        }
        connectCalls++
        const body: DesktopLaunch = {
          title: found.title,
          targetId: found.targetId,
          sessionId: found.sessionId,
          accountId: login.account.id,
          loginId: 'desktop:' + randomUUID(),
          server: origin,
          token: 'fixture.grant' + connectCalls,
        }
        return void res.end(JSON.stringify(body))
      }
      res.writeHead(404).end()
    })
    server.listen(0, '127.0.0.1')
    await once(server, 'listening')
    t.after(() => server.close())
    const address = server.address()
    assert(address && typeof address === 'object')
    const origin = 'http://127.0.0.1:' + address.port

    // Seed trust + saved login for this test server.
    const trust = new ServerTrust(join(dir, 'server-trust.json'), async () => true)
    await trust.ensure(origin)
    await new ServerLoginStore(join(dir, 'server-logins.json')).put({
      origin,
      token: credential,
      account: login.account,
      expiresAt: login.expiresAt,
    })

    const child = spawn(
      process.execPath,
      [fileURLToPath(new URL('../dist/outpost-helper.cjs', import.meta.url)), dir],
      {
        stdio: ['pipe', 'pipe', 'inherit'],
      },
    )
    t.after(() => child.kill())
    const events: Array<Record<string, unknown>> = []
    const waiters: Array<() => void> = []
    const rl = createInterface({ input: child.stdout })
    rl.on('line', line => {
      events.push(JSON.parse(line))
      for (const wake of waiters.splice(0)) wake()
    })
    const waitFor = async (predicate: (e: Record<string, unknown>) => boolean) => {
      const deadline = Date.now() + 8000
      while (true) {
        const idx = events.findIndex(predicate)
        if (idx !== -1) return events.splice(idx, 1)[0]
        if (Date.now() > deadline) throw new Error(`Timed out waiting for event; seen: ${JSON.stringify(events)}`)
        await new Promise<void>(resolve => {
          waiters.push(resolve)
          setTimeout(resolve, 100)
        })
      }
    }
    const send = (cmd: object) => child.stdin.write(JSON.stringify(cmd) + '\n')

    // Wait for initial accounts snapshot.
    await waitFor(e => e.event === 'accounts')

    // 1. Outbound fast path: origin + targetId + sessionId launches immediately.
    send({ op: 'openSession', window: 1, sessionId: fastId, origin, targetId: 'machine-1', name: 'Fast Session' })
    const fastOpened = await waitFor(e => e.event === 'opened' && e.title === 'Fast Session')
    assert.equal(fastOpened.window, 1)
    assert.equal(fastOpened.server, origin)

    // 2. SSH discovery path: newly created session without origin/targetId triggers refresh() and opens.
    sessions.push({ targetId: 'machine-1', sessionId: sshId, title: 'SSH Created', detail: 'ssh', tool: 'codex' })
    send({ op: 'openSession', window: 2, sessionId: sshId, hostname: 'devbox', name: 'SSH Created' })
    const sshOpened = await waitFor(e => e.event === 'opened' && e.title === 'SSH Created')
    assert.equal(sshOpened.window, 2)
    assert.equal(sshOpened.server, origin)

    // 3. Unknown session emits a clear error without touching untrusted origins.
    send({
      op: 'openSession',
      window: 1,
      sessionId: '99999999-9999-4999-8999-999999999999',
      origin: 'https://untrusted.invalid',
      targetId: 'x',
      name: 'Unknown',
    })
    const err = await waitFor(e => e.event === 'error' && String(e.message).includes('Could not find session'))
    assert.match(String(err.message), /Unknown/)

    child.stdin.end()
    await once(child, 'exit')
  },
)

test(
  'explicit reconnect mints a fresh launch token and recovers from expired connections and transient connect errors',
  { timeout: 20000 },
  async t => {
    const { Terminal } = createRequire(import.meta.url)('@xterm/headless') as typeof import('@xterm/headless')
    const terminal = new Terminal({ allowProposedApi: true, cols: 80, rows: 24, scrollback: 1000 })
    writeHeadless(terminal, 'freshly reconnected\r\n')
    const dir = await mkdtemp(join(tmpdir(), 'outpost-reconnect-test-'))
    const credential = 'op_app_' + 'e'.repeat(43)
    const login = { account: { id: 'account', name: 'Test', email: null }, expiresAt: Date.now() + 600000 }
    const session = {
      targetId: 'machine-1',
      sessionId: '22222222-3333-4444-8555-666666666666',
      title: 'Reconnect Fixture',
      detail: 'ssh',
      tool: 'codex',
    }
    let connectAttempts = 0
    let failNextConnect = false
    const issuedTokens = new Set<string>()
    const consumedTokens = new Set<string>()
    const server = createServer((req, res) => {
      if (req.headers.authorization !== 'Bearer ' + credential) {
        res.writeHead(401).end()
        return
      }
      res.setHeader('Content-Type', 'application/json')
      if (req.url === '/api/desktop/account') return void res.end(JSON.stringify(login))
      if (req.url === '/api/desktop/targets') return void res.end(JSON.stringify([{ id: 'machine-1', name: 'Main' }]))
      if (req.url === '/api/desktop/targets/machine-1/sessions') return void res.end(JSON.stringify([session]))
      if (req.url === `/api/desktop/targets/machine-1/sessions/${session.sessionId}/connect` && req.method === 'POST') {
        connectAttempts++
        if (failNextConnect) {
          failNextConnect = false
          res.writeHead(502).end(JSON.stringify({ message: 'Server temporarily unavailable.' }))
          return
        }
        const token = `fresh.launch_${connectAttempts}`
        issuedTokens.add(token)
        return void res.end(
          JSON.stringify({
            title: session.title,
            targetId: session.targetId,
            sessionId: session.sessionId,
            accountId: login.account.id,
            loginId: 'desktop:' + randomUUID(),
            server: origin,
            token,
          } satisfies DesktopLaunch),
        )
      }
      res.writeHead(404).end()
    })
    server.listen(0, '127.0.0.1')
    await once(server, 'listening')
    const address = server.address()
    assert(address && typeof address === 'object')
    const origin = 'http://127.0.0.1:' + address.port
    const ws = new WebSocketServer({ server })
    let wsAttempts = 0
    const receivedTokens: string[] = []
    ws.on('connection', (socket, req) => {
      wsAttempts++
      const url = new URL(req.url!, origin)
      const token = url.searchParams.get('token') ?? ''
      receivedTokens.push(token)
      const send = (v: ServerMessage) => socket.send(JSON.stringify(v))
      // Single-use launch token enforcement + first attempt fails as expired.
      if (!issuedTokens.has(token) || consumedTokens.has(token) || wsAttempts === 1) {
        consumedTokens.add(token)
        send({
          type: 'closed',
          reason: 'expired',
          message: 'This connection expired. Click Connect in Outpost to open a new terminal.',
        })
        socket.close(1000, 'expired')
        return
      }
      consumedTokens.add(token)
      assert.equal(url.searchParams.get('start'), '1')
      send({
        type: 'hello',
        resume: 'unused.resume',
        session: { id: session.sessionId, name: session.title, tool: 'codex' },
        target: { id: session.targetId, name: 'Main' },
      })
      for (const part of checkpoint(terminal, 1000)) send({ type: 'restore', checkpoint: part })
      send({ type: 'ready' })
    })
    const trust = new ServerTrust(join(dir, 'server-trust.json'), async () => true)
    await trust.ensure(origin)
    await new ServerLoginStore(join(dir, 'server-logins.json')).put({
      origin,
      token: credential,
      account: login.account,
      expiresAt: login.expiresAt,
    })
    const child = spawn(
      process.execPath,
      [fileURLToPath(new URL('../dist/outpost-helper.cjs', import.meta.url)), dir],
      { stdio: ['pipe', 'pipe', 'inherit'] },
    )
    t.after(async () => {
      child.kill()
      for (const client of ws.clients) client.terminate()
      ws.close()
      server.closeAllConnections()
      server.close()
      terminal.dispose()
      await rm(dir, { recursive: true, force: true })
    })
    const events: Array<Record<string, unknown>> = []
    const waiters: Array<() => void> = []
    const rl = createInterface({ input: child.stdout })
    rl.on('line', line => {
      const parsed = JSON.parse(line) as Record<string, unknown>
      if (parsed.event === 'barrier') send({ op: 'ack', pane: parsed.pane, seq: parsed.seq })
      events.push(parsed)
      for (const wake of waiters.splice(0)) wake()
    })
    const send = (cmd: object) => child.stdin.write(JSON.stringify(cmd) + '\n')
    const waitFor = async (predicate: (e: Record<string, unknown>) => boolean) => {
      const deadline = Date.now() + 8000
      while (true) {
        const idx = events.findIndex(predicate)
        if (idx !== -1) return events.splice(idx, 1)[0]
        if (Date.now() > deadline) throw new Error(`Timed out waiting for event; seen: ${JSON.stringify(events)}`)
        await new Promise<void>(resolve => {
          waiters.push(resolve)
          setTimeout(resolve, 100)
        })
      }
    }

    const accounts = await waitFor(e => e.event === 'accounts' && Array.isArray(e.sessions) && e.sessions.length > 0)
    const choice = (accounts.sessions as Array<{ id: string }>)[0]
    send({ op: 'choose', value: choice.id })
    const opened = await waitFor(e => e.event === 'opened')
    const pane = Number(opened.pane)
    send({ op: 'resize', pane, cols: 80, rows: 24 })
    const expired = await waitFor(
      e => e.event === 'connection' && (e.state as { kind?: string; reason?: string }).reason === 'expired',
    )
    assert.equal((expired.state as { kind: string }).kind, 'closed')

    // Transient /connect failure surfaces cleanly on the pane instead of hanging on Connecting.
    failNextConnect = true
    send({ op: 'reconnect', pane })
    const failed = await waitFor(
      e =>
        e.event === 'connection' &&
        (e.state as { kind?: string; message?: string }).kind === 'closed' &&
        String((e.state as { message?: string }).message).includes('Server temporarily unavailable'),
    )
    assert.equal(failed.pane, pane)

    // Subsequent Reconnect mints a brand-new launch token and connects cleanly.
    send({ op: 'reconnect', pane })
    await waitFor(e => e.event === 'connection' && (e.state as { kind?: string }).kind === 'connected')
    assert.equal(connectAttempts, 3)
    assert.deepEqual(receivedTokens, ['fresh.launch_1', 'fresh.launch_3'])

    child.stdin.end()
    await once(child, 'exit')
  },
)

test('Preferences.load defaults omitted fields and rejects invalid types or extra keys', async t => {
  const dir = await mkdtemp(join(tmpdir(), 'outpost-prefs-test-'))
  t.after(() => rm(dir, { recursive: true, force: true }))
  const path = join(dir, 'preferences.json')

  // Missing file falls back to defaults.
  const missing = new Preferences(path)
  await missing.load()
  assert.equal(missing.value.fontSize, 13.5)
  assert.equal(missing.localShell, null)

  // Valid stored preferences load cleanly.
  const valid = {
    fontSize: 15,
    sound: false,
    scrollbackLines: 25000,
    unlimitedScrollback: true,
    localShell: 'bash',
  }
  await writeFile(path, JSON.stringify(valid), 'utf8')
  const loaded = new Preferences(path)
  await loaded.load()
  assert.deepEqual(loaded.value, {
    fontSize: 15,
    sound: false,
    scrollbackLines: 25000,
    unlimitedScrollback: true,
  })
  assert.equal(loaded.localShell, 'bash')

  // Earlier preference files missing newly added fields fill in defaults.
  await writeFile(path, JSON.stringify({ fontSize: 13, sound: true, localShell: null }), 'utf8')
  const partial = new Preferences(path)
  await partial.load()
  assert.deepEqual(partial.value, {
    fontSize: 13,
    sound: true,
    scrollbackLines: 10000,
    unlimitedScrollback: false,
  })
  assert.equal(partial.localShell, null)

  // Reject malformed shapes, out-of-range values, and unknown keys.
  const invalidPayloads: unknown[] = [
    null,
    'string',
    [],
    { fontSize: 999 },
    { scrollbackLines: -1 },
    { localShell: '../evil' },
    { ...valid, extra: true },
  ]
  for (const payload of invalidPayloads) {
    await writeFile(path, JSON.stringify(payload), 'utf8')
    await assert.rejects(() => new Preferences(path).load(), /Invalid terminal preferences/)
  }
})

test(
  "Edit session: the start command, Edit source both ways, and saving from source, worded as the web's",
  { timeout: 20000 },
  async t => {
    const dir = await mkdtemp(join(tmpdir(), 'outpost-edit-session-test-'))
    t.after(() => rm(dir, { recursive: true, force: true }))
    const sessionId = '33333333-4444-4555-8666-777777777777'
    const credential = 'op_app_' + 'c'.repeat(43)
    const login = { account: { id: 'account', name: 'Test', email: null }, expiresAt: Date.now() + 600000 }
    const at = '2026-12-01T00:00:00.000Z'
    let stored = {
      id: sessionId,
      name: 'Billing',
      tool: 'claude',
      rootDir: '/work/billing',
      conversation: 'c2',
      conversations: [
        { id: 'c1', tool: 'claude', startedAt: at, movedTo: null },
        { id: 'x9', tool: 'codex', startedAt: at, movedTo: null },
        { id: 'c2', tool: 'claude', startedAt: at, movedTo: null },
      ],
      delivery: 'auto',
      config: {
        revision: 3,
        instructions: null,
        model: 'opus',
        mode: null,
        mcpServers: {},
        args: '',
        env: {},
        proxy: null,
      },
      status: 'ready',
      driver: 'terminal',
      runningRevision: 3,
      activity: { state: 'working', blockedKind: null, progress: null, summary: null, updatedAt: at },
    }
    const patches: unknown[] = []
    const server = createServer(async (req, res) => {
      if (req.headers.authorization !== 'Bearer ' + credential) return void res.writeHead(401).end()
      res.setHeader('Content-Type', 'application/json')
      if (req.url === '/api/desktop/account') return void res.end(JSON.stringify(login))
      if (req.url === '/api/desktop/targets') return void res.end(JSON.stringify([{ id: 'machine-1', name: 'Devbox' }]))
      const listed = [{ targetId: 'machine-1', sessionId, title: 'Billing', detail: 'ssh', tool: 'claude' }]
      if (req.url === '/api/desktop/targets/machine-1/sessions') return void res.end(JSON.stringify(listed))
      if (req.url === `/api/desktop/targets/machine-1/sessions/${sessionId}/connect` && req.method === 'POST') {
        const launch: DesktopLaunch = {
          title: 'Billing',
          targetId: 'machine-1',
          sessionId,
          accountId: login.account.id,
          loginId: 'desktop:' + randomUUID(),
          server: origin,
          token: 'fixture.grant',
        }
        return void res.end(JSON.stringify(launch))
      }
      if (req.url === `/api/desktop/targets/machine-1/sessions/${sessionId}`) {
        if (req.method === 'PATCH') {
          let body = ''
          for await (const chunk of req) body += chunk.toString()
          const update = JSON.parse(body)
          patches.push(update)
          const { revision: _, name, tool, rootDir, conversation, delivery, ...launch } = update
          stored = {
            ...stored,
            ...(name !== undefined && { name }),
            ...(tool !== undefined && { tool }),
            ...(rootDir !== undefined && { rootDir }),
            ...(conversation !== undefined && { conversation }),
            ...(delivery !== undefined && { delivery }),
            config: { ...stored.config, ...launch, revision: stored.config.revision + 1 },
          }
        }
        return void res.end(JSON.stringify(stored))
      }
      res.writeHead(404).end()
    })
    server.listen(0, '127.0.0.1')
    await once(server, 'listening')
    t.after(() => server.close())
    const address = server.address()
    assert(address && typeof address === 'object')
    const origin = 'http://127.0.0.1:' + address.port
    await new ServerTrust(join(dir, 'server-trust.json'), async () => true).ensure(origin)
    await new ServerLoginStore(join(dir, 'server-logins.json')).put({
      origin,
      token: credential,
      account: login.account,
      expiresAt: login.expiresAt,
    })
    const child = spawn(
      process.execPath,
      [fileURLToPath(new URL('../dist/outpost-helper.cjs', import.meta.url)), dir],
      {
        stdio: ['pipe', 'pipe', 'inherit'],
      },
    )
    t.after(() => child.kill())
    const events: Array<Record<string, unknown>> = []
    const waiters: Array<() => void> = []
    createInterface({ input: child.stdout }).on('line', line => {
      events.push(JSON.parse(line))
      for (const wake of waiters.splice(0)) wake()
    })
    const waitFor = async (predicate: (e: Record<string, unknown>) => boolean) => {
      const deadline = Date.now() + 8000
      while (true) {
        const index = events.findIndex(predicate)
        if (index !== -1) return events.splice(index, 1)[0]!
        if (Date.now() > deadline) throw new Error(`Timed out waiting for event; seen: ${JSON.stringify(events)}`)
        await new Promise<void>(resolve => {
          waiters.push(resolve)
          setTimeout(resolve, 100)
        })
      }
    }
    const send = (cmd: object) => child.stdin.write(JSON.stringify(cmd) + '\n')
    await waitFor(e => e.event === 'accounts')
    send({ op: 'openSession', window: 1, sessionId, origin, targetId: 'machine-1', name: 'Billing' })
    const { pane } = (await waitFor(e => e.event === 'opened')) as { pane: number }

    send({ op: 'editSession', pane })
    const settings = await waitFor(e => e.event === 'sessionSettings')
    assert.equal(settings.conversation, 'c2')
    // Every conversation each tool has had here, newest first, as the web suggests them.
    assert.deepEqual(settings.remembered, { claude: ['c2', 'c1'], codex: ['x9'] })

    // The start command is the web's, for the form as it is; seq pairs answers with asks.
    const draft = { instructions: '', model: 'opus', args: '--verbose' }
    send({ op: 'startCommand', pane, seq: 7, tool: 'claude', conversation: ' c2 ', draft })
    const started = await waitFor(e => e.event === 'startCommand')
    assert.equal(started.seq, 7)
    assert.equal(
      started.command,
      previewStartCommand('claude', { instructions: null, model: 'opus', args: '--verbose' }, 'c2').command,
    )
    assert.match(String(started.note), /resumes this conversation/)

    // Edit source shows the form in the web's field order; reading it back fills the form.
    const form = {
      name: ' Billing ',
      tool: 'claude',
      rootDir: '/work/billing',
      conversation: '',
      delivery: 'manual',
      draft: { instructions: '', model: 'opus', mode: '', servers: '', args: '', env: [], proxy: '' },
    }
    send({ op: 'sessionSource', pane, form })
    const shown = JSON.parse(String((await waitFor(e => e.event === 'sessionSource')).source))
    assert.deepEqual(Object.keys(shown).slice(0, 5), ['name', 'tool', 'rootDir', 'conversation', 'delivery'])
    assert.equal(shown.name, 'Billing')
    assert.equal(shown.conversation, null)
    assert.equal(shown.proxy, null)
    send({
      op: 'readSessionSource',
      pane,
      source: JSON.stringify({ ...shown, model: 'sonnet', env: { MODE: 'fast' } }),
    })
    const read = await waitFor(e => e.event === 'sessionSourceRead')
    assert.equal(read.delivery, 'manual')
    assert.deepEqual((read.draft as { model: string; env: unknown }).model, 'sonnet')
    assert.deepEqual((read.draft as { env: unknown }).env, [{ name: 'MODE', value: 'fast' }])
    send({ op: 'readSessionSource', pane, source: '{ not json' })
    const unread = await waitFor(e => e.event === 'error' && e.op === 'readSessionSource')
    assert.equal(unread.title, 'Could not read the settings')
    assert.match(String(unread.message), /not valid JSON/)

    // Saving from source sends what the document says; a running session is asked to
    // restart, with the command the restart runs and that it is working.
    send({ op: 'saveSession', pane, form, source: JSON.stringify({ ...shown, model: 'sonnet' }) })
    const saved = await waitFor(e => e.event === 'sessionSaved')
    assert.deepEqual(patches, [{ revision: 3, conversation: null, delivery: 'manual', model: 'sonnet' }])
    assert.equal(saved.restart, true)
    assert.equal(saved.working, true)
    assert.equal(saved.name, 'Billing')
    assert.equal(saved.tool, 'Claude Code')
    assert.equal(saved.command, previewStartCommand('claude', stored.config, null).command)

    child.stdin.end()
    await once(child, 'exit')
  },
)

test("Manage proxies: a machine's proxies on one server account, worded as the web's", { timeout: 20000 }, async t => {
  const dir = await mkdtemp(join(tmpdir(), 'outpost-proxies-test-'))
  t.after(() => rm(dir, { recursive: true, force: true }))
  const credential = 'op_app_' + 'd'.repeat(43)
  const login = { account: { id: 'account', name: 'Test', email: null }, expiresAt: Date.now() + 600000 }
  const office = 'b'.repeat(32)
  let proxies: Array<Record<string, unknown>> = []
  const requests: Array<{ method: string; url: string; body: unknown }> = []
  const server = createServer(async (req, res) => {
    if (req.headers.authorization !== 'Bearer ' + credential) return void res.writeHead(401).end()
    res.setHeader('Content-Type', 'application/json')
    if (req.url === '/api/desktop/account') return void res.end(JSON.stringify(login))
    if (req.url === '/api/desktop/targets') return void res.end(JSON.stringify([{ id: 'machine-1', name: 'Devbox' }]))
    if (req.url === '/api/desktop/targets/machine-1/sessions') return void res.end('[]')
    if (!req.url?.startsWith('/api/desktop/targets/machine-1/proxies')) return void res.writeHead(404).end()
    let text = ''
    for await (const chunk of req) text += chunk.toString()
    const body = text ? JSON.parse(text) : undefined
    requests.push({ method: req.method!, url: req.url, body })
    const view = (input: Record<string, unknown>, id: string) => {
      const { password, ...rest } = input
      return { id, ...rest, hasPassword: Boolean(password) }
    }
    if (req.method === 'GET') return void res.end(JSON.stringify(proxies))
    if (req.method === 'POST' && req.url.endsWith('/test')) {
      if (req.url.includes(office))
        return void res.end(
          JSON.stringify({ url: 'http://captive.apple.com/hotspot-detect.html', milliseconds: 80, direct: false }),
        )
      res.writeHead(502)
      return void res.end(
        JSON.stringify({ message: 'Could not reach captive.apple.com:80 through Home: connect ECONNREFUSED.' }),
      )
    }
    if (req.method === 'POST') {
      proxies.push(view(body, office))
      res.writeHead(201)
      return void res.end(JSON.stringify(proxies.at(-1)))
    }
    if (req.method === 'PUT') {
      proxies = proxies.map(item => (item.id === office ? view(body, office) : item))
      return void res.end(JSON.stringify(proxies[0]))
    }
    if (req.method === 'DELETE') {
      proxies = []
      return void res.writeHead(204).end()
    }
    res.writeHead(404).end()
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  t.after(() => server.close())
  const address = server.address()
  assert(address && typeof address === 'object')
  const origin = 'http://127.0.0.1:' + address.port
  await new ServerTrust(join(dir, 'server-trust.json'), async () => true).ensure(origin)
  await new ServerLoginStore(join(dir, 'server-logins.json')).put({
    origin,
    token: credential,
    account: login.account,
    expiresAt: login.expiresAt,
  })
  const child = spawn(process.execPath, [fileURLToPath(new URL('../dist/outpost-helper.cjs', import.meta.url)), dir], {
    stdio: ['pipe', 'pipe', 'inherit'],
  })
  t.after(() => child.kill())
  const events: Array<Record<string, unknown>> = []
  const waiters: Array<() => void> = []
  createInterface({ input: child.stdout }).on('line', line => {
    events.push(JSON.parse(line))
    for (const wake of waiters.splice(0)) wake()
  })
  const waitFor = async (predicate: (e: Record<string, unknown>) => boolean) => {
    const deadline = Date.now() + 8000
    while (true) {
      const index = events.findIndex(predicate)
      if (index !== -1) return events.splice(index, 1)[0]!
      if (Date.now() > deadline) throw new Error(`Timed out waiting for event; seen: ${JSON.stringify(events)}`)
      await new Promise<void>(resolve => {
        waiters.push(resolve)
        setTimeout(resolve, 100)
      })
    }
  }
  const scope = { window: 1, origin, accountId: 'account', target: 'machine-1' }
  const send = (cmd: object) => child.stdin.write(JSON.stringify({ ...scope, ...cmd }) + '\n')
  await waitFor(e => e.event === 'accounts')

  send({ op: 'proxies' })
  const empty = await waitFor(e => e.event === 'proxies')
  assert.deepEqual(empty.proxies, [])
  assert.deepEqual(empty.defaults, { noProxy: ['localhost', '127.0.0.1', '::1'], ports: { http: 3128, socks5: 1080 } })
  assert.equal(empty.target, 'machine-1')

  // The form as typed becomes the web's input: trimmed, the port a number, No proxy a list.
  const form = {
    name: ' Office ',
    type: 'http',
    host: 'proxy.example.com ',
    port: '8443',
    username: 'me',
    password: 'secret',
    clearPassword: false,
    tls: true,
    skipTlsVerify: true,
    noProxy: 'localhost, .corp.example\n10.0.0.0/8',
  }
  send({ op: 'saveProxy', form })
  assert.deepEqual(await waitFor(e => e.event === 'proxySaved'), {
    event: 'proxySaved',
    ...scope,
    id: office,
    added: true,
  })
  const listed = await waitFor(e => e.event === 'proxies')
  assert.equal(
    (listed.proxies as Array<{ summary: string }>)[0]!.summary,
    'https://proxy.example.com:8443 · signs in as me · certificate not checked',
  )
  assert.deepEqual(requests.at(-2), {
    method: 'POST',
    url: '/api/desktop/targets/machine-1/proxies',
    body: {
      name: 'Office',
      type: 'http',
      host: 'proxy.example.com',
      port: 8443,
      username: 'me',
      password: 'secret',
      tls: true,
      skipTlsVerify: true,
      noProxy: ['localhost', '.corp.example', '10.0.0.0/8'],
    },
  })

  // An edit with the password left empty keeps it: the field is left out.
  send({ op: 'saveProxy', id: office, form: { ...form, password: '', type: 'socks5' } })
  assert.equal((await waitFor(e => e.event === 'proxySaved')).added, false)
  await waitFor(e => e.event === 'proxies')
  const put = [...requests].reverse().find(item => item.method === 'PUT')!
  assert.equal(put.url, `/api/desktop/targets/machine-1/proxies/${office}`)
  assert.equal('password' in (put.body as object), false)
  assert.equal((put.body as { tls: boolean }).tls, false, 'TLS is for HTTP proxies only')

  // A form the web would refuse is refused before it reaches the server.
  const sent = requests.length
  send({ op: 'saveProxy', form: { ...form, name: 'Other', port: '' } })
  const refused = await waitFor(e => e.event === 'error' && e.op === 'saveProxy')
  assert.equal(refused.title, 'Could not add the proxy')
  assert.match(String(refused.message), /port from 1 to 65535/)
  assert.equal(requests.length, sent)

  send({ op: 'testProxy', id: office, name: 'Office' })
  assert.equal(
    (await waitFor(e => e.event === 'proxyTested')).message,
    'Reached captive.apple.com through Office in 80 ms',
  )
  send({ op: 'testProxy', id: 'c'.repeat(32), name: 'Home' })
  const failed = await waitFor(e => e.event === 'error' && e.op === 'testProxy')
  assert.equal(failed.title, 'Could not reach the network through the proxy')
  assert.match(String(failed.message), /ECONNREFUSED/)

  send({ op: 'removeProxy', id: office })
  assert.deepEqual((await waitFor(e => e.event === 'proxies')).proxies, [])
  assert.equal(
    [...requests].reverse().find(item => item.method === 'DELETE')!.url,
    `/api/desktop/targets/machine-1/proxies/${office}`,
  )

  child.stdin.end()
  await once(child, 'exit')
})
