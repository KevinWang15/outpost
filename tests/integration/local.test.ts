import { machineSocket } from '../../backend/machines'
import assert from 'node:assert/strict'
import { execFile } from 'node:child_process'
import { existsSync } from 'node:fs'
import { readFile, symlink, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { promisify } from 'node:util'
import test, { type TestContext } from 'node:test'
import type { Session, SoftwareReport, Target } from '../../shared/model'
import type { TerminalTicket } from '../../shared/protocol'
import { createApp } from '../../backend/app'
import { LocalDeployment } from '../../backend/deployment'
import { api, provisionMachine, fixtureHome, removeHome, TerminalClient } from './helpers'
import { connect as netConnect, createServer, type AddressInfo, type Socket } from 'node:net'
import { createHash, randomBytes } from 'node:crypto'
import { parseDesktopLoginCallback } from '../fixtures/desktop-login'
import { proxyTestUrl, type ProxyTestResult, type ProxyView } from '../../shared/proxies'

const execute = promisify(execFile)
/** An Outpost server on loopback whose local target is a fixture home. */
async function localApp(t: TestContext) {
  const { directory, home, env } = await fixtureHome('outpost-local-')
  const deployment = await LocalDeployment.open(join(directory, 'data'))
  const app = await createApp({ history: false, deployment, env, multiplex: false })
  await app.listen({ host: '127.0.0.1', port: 0 })
  const port = (app.server.address() as { port: number }).port
  const clients: TerminalClient[] = []
  t.after(async () => {
    for (const client of clients) client.socket.terminate()
    await app.close()
    await removeHome(directory, home)
  })
  const provision = (id: string) => provisionMachine(home, machineSocket(deployment.secret, deployment.owner(), id))
  return { provision, home, env, port, request: api(`http://127.0.0.1:${port}`), clients }
}
const png = Buffer.concat([Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]), Buffer.alloc(64, 1)])

test(
  'a local Codex detected through .zshrc starts on the first machine connection',
  {
    skip: !existsSync('/bin/zsh'),
  },
  async t => {
    const { provision, home, env, port, request, clients } = await localApp(t)
    env.PATH = '/usr/bin:/bin:/usr/sbin:/sbin'
    env.SHELL = '/bin/zsh'
    env.ZDOTDIR = home
    await writeFile(join(home, '.bash_profile'), '')
    await writeFile(join(home, '.zprofile'), '')
    await writeFile(join(home, '.zshrc'), 'export PATH="$HOME/bin:$PATH"\n')
    await symlink(process.execPath, join(home, 'bin', 'node'))
    await writeFile(
      join(home, 'bin', 'codex'),
      `#!/usr/bin/env node
if (process.argv.includes('--version')) console.log('codex-cli fixture')
else if (process.argv[2] !== 'app-server') {
  console.log('CODEX_TERMINAL_READY')
  process.stdin.resume()
}
`,
    )

    const target = await request<Target>('POST', '/targets', { kind: 'local', name: 'This computer' }, 201)
    provision(target.id)
    const path = `/targets/${target.id}`
    const report = await request<SoftwareReport>('GET', path + '/software')
    const codex = report.software.find(item => item.id === 'codex')
    assert.ok(codex)
    assert.equal(codex.status, 'installed', codex.detail ?? 'Codex was not detected')
    assert.equal(codex.path, join(home, 'bin', 'codex'))

    const session = await request<Session>(
      'POST',
      path + '/sessions',
      { name: 'Build', rootDir: home, tool: 'codex' },
      201,
    )
    const { token } = await request<TerminalTicket>('POST', `${path}/sessions/${session.id}/connect`, {})
    const client = new TerminalClient(
      `ws://127.0.0.1:${port}/api/terminal?token=${encodeURIComponent(token)}&cols=80&rows=24`,
    )
    clients.push(client)
    await client.text('CODEX_TERMINAL_READY')
  },
)

test(
  'local target: create, connect from a web client, paste, signal, reconnect, detach, terminate',
  { timeout: 120_000, skip: process.platform !== 'linux' },
  async t => {
    const { provision, home, env, port, request, clients } = await localApp(t)

    const target = await request<Target>('POST', '/targets', { kind: 'local', name: 'This computer' }, 201)
    provision(target.id)
    const report = await request<SoftwareReport>('GET', `/targets/${target.id}/software`)
    assert.deepEqual(
      report.software.map(item => [item.id, item.status]),
      [
        ['bash', 'installed'],
        ['outpost-terminal', 'installed'],
        ['claude', 'installed'],
        ['codex', 'installed'],
        ['kimi', 'installed'],
        ['deepseek', 'installed'],
        ['antigravity', 'installed'],
        ['pi', 'installed'],
        ['omp', 'installed'],
        ['nex', 'installed'],
        ['claude-agent-acp', 'installed'],
      ],
    )
    assert.equal(report.environment.home, home, 'never touches the real home')

    const project = join(home, 'project')
    // A directory the machine lacks is created only on request; clients ask the user first.
    const missing = await request<{ message: string; code?: string }>(
      'POST',
      `/targets/${target.id}/sessions`,
      { name: 'Build', rootDir: '~/project', tool: 'claude' },
      400,
    )
    assert.equal(missing.code, 'directory-missing')
    const session = await request<Session>(
      'POST',
      `/targets/${target.id}/sessions`,
      { name: 'Build', rootDir: '~/project', tool: 'claude', createDirectory: true },
      201,
    )
    assert.equal(session.status, 'ready')
    const deepseek = await request<Session>(
      'POST',
      `/targets/${target.id}/sessions`,
      {
        name: 'DeepSeek session',
        rootDir: '~/project',
        tool: 'deepseek',
      },
      201,
    )
    assert.equal(deepseek.tool, 'deepseek')
    assert.equal(deepseek.name, 'DeepSeek session')
    assert.equal(deepseek.storage.DSH_HOME, join(home, '.dsh'))
    await writeFile(join(project, 'capture-input'), '')

    const connect = async () => {
      const { token } = await request<TerminalTicket>(
        'POST',
        `/targets/${target.id}/sessions/${session.id}/connect`,
        {},
      )
      return token
    }
    const token = await connect()
    const client = new TerminalClient(
      `ws://127.0.0.1:${port}/api/terminal?token=${encodeURIComponent(token)}&cols=100&rows=30`,
    )
    clients.push(client)
    const hello = await client.message('hello')
    assert.equal(hello.session.name, 'Build')
    assert.equal(hello.target.name, 'This computer')
    await client.message('ready')
    await client.text('OUTPOST_FIXTURE_READY')
    await client.text('100x30')

    await t.test('mobile resume probes acknowledge without writing to the process or restarting it', async () => {
      const starts = await readFile(join(project, 'starts.log'), 'utf8')
      const before = await readFile(join(project, 'input.bin'), 'utf8').catch(() => '')
      client.send({ type: 'ping', id: 'mobile-resume-probe' })
      assert.deepEqual(await client.take('result'), { type: 'result', id: 'mobile-resume-probe', ok: true })
      assert.equal(await readFile(join(project, 'input.bin'), 'utf8').catch(() => ''), before)
      assert.equal(await readFile(join(project, 'starts.log'), 'utf8'), starts)
    })

    await t.test('resize and typed input reach the coding tool', async () => {
      client.send({ type: 'resize', cols: 90, rows: 25 })
      await client.text('90x25')
      client.input('typed-by-client')
      await client.until(
        async () => (await readFile(join(project, 'input.bin'), 'utf8').catch(() => '')).includes('typed-by-client'),
        'typed input',
      )
      client.send({ type: 'send', id: 'draft-1', data: 'from-composer' })
      const result = await client.take('result')
      assert.deepEqual(result, { type: 'result', id: 'draft-1', ok: true })
    })

    await t.test('the native agent reads the image and receives only its paste key', async () => {
      const image = await readFile('public/outpost-256.png')
      const before = await readFile(join(project, 'input.bin'))
      await client.pasteImage(await client.uploadImage(image))
      await client.until(
        async () => (await readFile(join(project, 'clipboard.png')).catch(() => Buffer.alloc(0))).equals(image),
        'image pixels',
      )
      assert.deepEqual((await readFile(join(project, 'input.bin'))).subarray(before.length), Buffer.from([22]))
    })

    await t.test('a full 16 MiB upload writes no input until an explicit path paste', async () => {
      const data = Buffer.alloc(16 * 1024 * 1024, 0xa5)
      png.copy(data)
      const before = await readFile(join(project, 'input.bin'))
      const transfer = await client.uploadImage(data)
      assert.deepEqual(await readFile(join(project, 'input.bin')), before)
      await client.pasteImage(transfer, 'path')
      const path = await client.until(async () => {
        const input = (await readFile(join(project, 'input.bin'))).subarray(before.length).toString()
        return input.startsWith('\x1b[200~') && input.endsWith('\x1b[201~') ? input.slice(6, -6) : undefined
      }, 'explicit file path')
      assert.deepEqual(await readFile(path), data)
    })

    await t.test('a dropped file uploads through the relay and its path pastes on the machine', async () => {
      const data = Buffer.alloc(3 * 64 * 1024 + 9, 0x5a)
      const { path, file } = await client.uploadFile('Quarterly report.csv', data)
      assert.equal(file.source, 'uploaded')
      assert.equal(file.size, data.length)
      assert.deepEqual(await readFile(path), data)
      // Viewers learn the session has a new file, as Files does.
      assert.deepEqual((await client.take('signal')).signal, { type: 'files.changed', payload: {} })
      const before = await readFile(join(project, 'input.bin'))
      client.send({ type: 'paste', id: 'upload-paste', data: `'${path}' ` })
      assert.equal((await client.take('result')).ok, true)
      await client.until(
        async () => (await readFile(join(project, 'input.bin'))).subarray(before.length).toString().includes(path),
        'pasted upload path',
      )
    })

    await t.test('browser links from the session reach the attached client', async () => {
      const helper = execute(join(home, '.outpost', 'bin', 'outpost-browser'), ['https://example.com/docs'], {
        env: {
          ...env,
          OUTPOST_SESSION_ID: session.id,
          OUTPOST_DRIVER: 'terminal',
          OUTPOST_STATE_DIRECTORY: join(home, '.outpost'),
        },
      })
      const signal = await client.take('signal')
      assert.deepEqual(signal.signal, { type: 'browser.open', payload: { url: 'https://example.com/docs' } })
      await helper
      await assert.rejects(
        execute(join(home, '.outpost', 'bin', 'outpost-browser'), ['file:///etc/passwd'], {
          env: {
            ...env,
            OUTPOST_SESSION_ID: session.id,
            OUTPOST_DRIVER: 'terminal',
            OUTPOST_STATE_DIRECTORY: join(home, '.outpost'),
          },
        }),
        /HTTP or HTTPS/,
      )
    })

    await t.test('launch tokens are single use; resume tokens reconnect to the same process', async () => {
      const reused = new TerminalClient(`ws://127.0.0.1:${port}/api/terminal?token=${encodeURIComponent(token)}`)
      clients.push(reused)
      assert.equal((await reused.message('closed')).reason, 'expired')
      const pid = JSON.parse(await readFile(join(project, 'heartbeat.json'), 'utf8')).pid
      client.socket.close()
      await client.closed
      await client.until(
        async () =>
          (await request<Session>('GET', `/targets/${target.id}/sessions/${session.id}`)).status === 'detached',
        'detached status',
      )
      const again = new TerminalClient(
        `ws://127.0.0.1:${port}/api/terminal?token=${encodeURIComponent(hello.resume)}&cols=80&rows=24`,
      )
      clients.push(again)
      await again.message('ready')
      await again.text(`OUTPOST_FIXTURE_READY ${pid}`)
      again.socket.close()
      await again.closed
    })

    await t.test('resume can retry when old viewers temporarily occupy all connection slots', async () => {
      const url = `ws://127.0.0.1:${port}/api/terminal?token=${encodeURIComponent(hello.resume)}`
      const viewers = Array.from({ length: 16 }, () => new TerminalClient(url))
      clients.push(...viewers)
      await Promise.all(viewers.map(viewer => viewer.message('ready')))
      const crowded = new TerminalClient(url)
      clients.push(crowded)
      assert.equal((await crowded.message('closed')).reason, 'error')
      await crowded.closed
      viewers[0].socket.terminate()
      await viewers[0].closed
      const recovered = new TerminalClient(url)
      clients.push(recovered)
      await recovered.message('ready')
      for (const viewer of [...viewers, recovered]) viewer.socket.terminate()
      await Promise.all([...viewers, recovered].map(viewer => viewer.closed))
      assert.equal((await readFile(join(project, 'starts.log'), 'utf8')).trim().split('\n').length, 1)
    })

    await t.test('a tool that exits while offline stays ended until an explicit reconnect', async () => {
      const starts = await readFile(join(project, 'starts.log'), 'utf8')
      process.kill(Number(starts.trim()), 'SIGTERM')
      await client.until(
        async () =>
          (await request<Session>('GET', `/targets/${target.id}/sessions/${session.id}`)).status === 'stopped',
        'tool exit',
      )
      const url = `ws://127.0.0.1:${port}/api/terminal?token=${encodeURIComponent(hello.resume)}`
      const automatic = new TerminalClient(`${url}&start=0`)
      clients.push(automatic)
      assert.equal((await automatic.message('closed')).reason, 'ended')
      await automatic.closed
      assert.equal(await readFile(join(project, 'starts.log'), 'utf8'), starts)
      const explicit = new TerminalClient(`${url}&start=1`)
      clients.push(explicit)
      await explicit.message('ready')
      await explicit.text('OUTPOST_FIXTURE_READY')
      assert.equal((await readFile(join(project, 'starts.log'), 'utf8')).trim().split('\n').length, 2)
      explicit.socket.close()
      await explicit.closed
    })

    await t.test('terminating closes terminals and keeps the record', async () => {
      const live = new TerminalClient(
        `ws://127.0.0.1:${port}/api/terminal?token=${encodeURIComponent(await connect())}`,
      )
      clients.push(live)
      await live.message('ready')
      const stopped = await request<Session>('POST', `/targets/${target.id}/sessions/${session.id}/terminate`)
      assert.equal(stopped.status, 'stopped')
      assert.equal((await live.message('closed')).reason, 'ended')
      await request('DELETE', `/targets/${target.id}/sessions/${session.id}`, undefined, 204)
    })
  },
)

test(
  'local sessions connect without a prior software check',
  { timeout: 60_000, skip: process.platform !== 'linux' },
  async t => {
    const { provision, port, request, clients } = await localApp(t)
    const target = await request<Target>('POST', '/targets', { kind: 'local', name: 'Fresh' }, 201)
    provision(target.id)
    assert.equal(target.environment, undefined)
    const session = await request<Session>(
      'POST',
      `/targets/${target.id}/sessions`,
      { name: 'First', rootDir: '~/first', tool: 'codex', createDirectory: true },
      201,
    )
    const { token } = await request<TerminalTicket>('POST', `/targets/${target.id}/sessions/${session.id}/connect`, {})
    const client = new TerminalClient(`ws://127.0.0.1:${port}/api/terminal?token=${encodeURIComponent(token)}`)
    clients.push(client)
    await client.message('ready')
    await client.text('OUTPOST_FIXTURE_READY')
  },
)

test(
  "a session set to a machine proxy gets its own CONNECT listener in its coding tool's environment",
  { timeout: 60_000, skip: process.platform !== 'linux' },
  async t => {
    // The site, and the machine's proxy in front of it, which wants user:secret.
    const site = createServer(socket => socket.pipe(socket))
    const seen: string[] = []
    const upstream = createServer(client => {
      client.on('error', () => {})
      client.once('data', chunk => {
        const head = chunk.toString('latin1')
        seen.push(head.split('\r\n')[0])
        if (!head.includes(`Proxy-Authorization: Basic ${Buffer.from('user:secret').toString('base64')}`))
          return client.end('HTTP/1.1 407 Proxy Authentication Required\r\n\r\n')
        const [host, port] = head.split(' ')[1].split(':')
        // Test's page, served from here: the test needs no internet.
        if (host === 'captive.apple.com') {
          client.write('HTTP/1.1 200 Connection established\r\n\r\n')
          const page = '<HTML><HEAD><TITLE>Success</TITLE></HEAD><BODY>Success</BODY></HTML>'
          return client.once('data', () =>
            client.end(`HTTP/1.1 200 OK\r\nContent-Length: ${page.length}\r\n\r\n${page}`),
          )
        }
        const next = netConnect(Number(port), host, () => {
          client.write('HTTP/1.1 200 Connection established\r\n\r\n')
          client.pipe(next).pipe(client)
        })
      })
    })
    for (const server of [site, upstream]) {
      await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve))
      t.after(() => server.close())
    }
    const port = (server: typeof site) => (server.address() as AddressInfo).port
    const app = await localApp(t)
    const target = await app.request<Target>('POST', '/targets', { kind: 'local', name: 'Behind a proxy' }, 201)
    app.provision(target.id)
    const proxy = await app.request<ProxyView>(
      'POST',
      `/targets/${target.id}/proxies`,
      {
        name: 'Office',
        type: 'http',
        host: '127.0.0.1',
        port: port(upstream),
        username: 'user',
        password: 'secret',
        tls: false,
        skipTlsVerify: false,
        noProxy: ['.corp.example'],
      },
      201,
    )
    assert.equal(proxy.hasPassword, true)
    assert.equal('password' in proxy, false)
    assert.deepEqual(await app.request<ProxyView[]>('GET', `/targets/${target.id}/proxies`), [proxy])
    // Test fetches its page through a session listener, as a coding tool would.
    const tested = await app.request<ProxyTestResult>('POST', `/targets/${target.id}/proxies/${proxy.id}/test`, {})
    assert.deepEqual({ ...tested, milliseconds: 0 }, { url: proxyTestUrl, milliseconds: 0, direct: false })
    assert.ok(seen.includes('CONNECT captive.apple.com:80 HTTP/1.1'))

    const session = await app.request<Session>(
      'POST',
      `/targets/${target.id}/sessions`,
      { name: 'Proxied', rootDir: '~/proxied', tool: 'claude', createDirectory: true, proxy: proxy.id },
      201,
    )
    assert.equal(session.config.proxy, proxy.id)
    const { token } = await app.request<TerminalTicket>(
      'POST',
      `/targets/${target.id}/sessions/${session.id}/connect`,
      {},
    )
    const client = new TerminalClient(`ws://127.0.0.1:${app.port}/api/terminal?token=${encodeURIComponent(token)}`)
    app.clients.push(client)
    await client.message('ready')
    await client.text('OUTPOST_FIXTURE_READY')
    const env = JSON.parse(await readFile(join(app.home, 'proxied', 'proxy-env.json'), 'utf8'))
    const url = new URL(env.HTTPS_PROXY)
    assert.equal(url.username, 'outpost')
    assert.equal(url.hostname, '127.0.0.1')
    assert.equal(env.HTTP_PROXY, env.HTTPS_PROXY)
    assert.equal(env.NO_PROXY, 'localhost,127.0.0.1,::1,.corp.example')
    assert.equal(env.NODE_USE_ENV_PROXY, '1')

    // What the coding tool does with it: a CONNECT tunnel to its site, through the proxy.
    const reply = await new Promise<{ status: string; socket: Socket }>((resolve, reject) => {
      const socket = netConnect(Number(url.port), '127.0.0.1', () =>
        socket.write(
          `CONNECT 127.0.0.1:${port(site)} HTTP/1.1\r\nHost: 127.0.0.1:${port(site)}\r\n` +
            `Proxy-Authorization: Basic ${Buffer.from(`outpost:${url.password}`).toString('base64')}\r\n\r\n`,
        ),
      )
      socket.once('data', chunk => resolve({ status: chunk.toString('latin1'), socket }))
      socket.on('error', reject)
    })
    assert.match(reply.status, /^HTTP\/1\.1 200 /)
    const echoed = await new Promise<string>(resolve => {
      reply.socket.once('data', chunk => resolve(chunk.toString()))
      reply.socket.write('bytes the tool sends')
    })
    reply.socket.destroy()
    assert.equal(echoed, 'bytes the tool sends')
    assert.ok(seen.includes(`CONNECT 127.0.0.1:${port(site)} HTTP/1.1`))

    // A proxy in use stays until its sessions choose another.
    const refused = await app.request<{ message: string; field?: string }>(
      'DELETE',
      `/targets/${target.id}/proxies/${proxy.id}`,
      undefined,
      409,
    )
    assert.match(refused.message, /used by Proxied/)

    // Outpost Desktop manages the same proxies through its own routes, sending the
    // form as typed; the server converts and words it as the web does.
    const verifier = randomBytes(32).toString('base64url')
    const desktop = async (method: string, path: string, body?: object) => {
      const response = await fetch(`http://127.0.0.1:${app.port}/api/desktop${path}`, {
        method,
        headers: {
          'x-outpost-request': '1',
          ...(body ? { 'content-type': 'application/json' } : {}),
          ...(appToken ? { authorization: `Bearer ${appToken}` } : {}),
        },
        ...(body ? { body: JSON.stringify(body) } : {}),
      })
      return { status: response.status, body: response.status === 204 ? undefined : await response.json() }
    }
    let appToken = ''
    const started = await desktop('POST', '/authorizations', {
      state: randomBytes(32).toString('base64url'),
      challenge: createHash('sha256').update(verifier).digest('base64url'),
    })
    const approved = await app.request<{ callback: string }>(
      'POST',
      `/desktop/authorizations/${started.body.requestId}`,
      {
        allow: true,
        accountId: 'local',
      },
    )
    appToken = (await desktop('POST', '/token', { code: parseDesktopLoginCallback(approved.callback).code, verifier }))
      .body.token
    const listed = await desktop('GET', `/targets/${target.id}/proxies`)
    assert.equal(listed.body.proxies[0].summary, `http://127.0.0.1:${port(upstream)} · signs in as user`)
    assert.deepEqual(listed.body.defaults.ports, { http: 3128, socks5: 1080 })
    const form = {
      name: ' Home ',
      type: 'socks5',
      host: '127.0.0.1',
      port: '1080',
      username: '',
      password: '',
      clearPassword: false,
      tls: false,
      skipTlsVerify: false,
      noProxy: 'localhost, .home',
    }
    const added = await desktop('POST', `/targets/${target.id}/proxies`, { form })
    assert.equal(added.status, 201)
    assert.deepEqual([added.body.name, added.body.port, added.body.noProxy], ['Home', 1080, ['localhost', '.home']])
    const refusedForm = await desktop('POST', `/targets/${target.id}/proxies`, {
      form: { ...form, name: 'Bad', port: '' },
    })
    assert.equal(refusedForm.status, 400)
    assert.match(refusedForm.body.message, /port from 1 to 65535/)
    const edited = await desktop('PUT', `/targets/${target.id}/proxies/${added.body.id}`, {
      form: { ...form, port: '1081' },
    })
    assert.equal(edited.body.port, 1081)
    const desktopTest = await desktop('POST', `/targets/${target.id}/proxies/${proxy.id}/test`)
    assert.equal(desktopTest.body.message.startsWith('Reached captive.apple.com through Office in '), true)
    assert.equal((await desktop('DELETE', `/targets/${target.id}/proxies/${added.body.id}`)).status, 204)
    assert.equal((await desktop('GET', `/targets/${target.id}/proxies`)).body.proxies.length, 1)
  },
)
