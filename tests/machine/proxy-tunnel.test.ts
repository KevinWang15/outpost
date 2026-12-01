// A session's CONNECT listener and the tunnels it opens through the machine's proxy:
// an HTTP CONNECT proxy (plain or over TLS) or a SOCKS5 proxy. Bytes after CONNECT
// pass through unchanged.
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { connect, createServer, type Server, type Socket } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test, { type TestContext } from 'node:test'
import { createServer as createHttpServer } from 'node:http'
import { createServer as createTlsServer } from 'node:tls'
import type { Proxy } from '../../shared/proxies'
import { saveProxy, testProxy } from '../../machine/proxies'
import { startProxyListener } from '../../machine/proxyTunnel'
import { machine } from './fixtures'

const listen = (t: TestContext, server: Server) =>
  new Promise<number>(resolve => {
    t.after(() => server.close())
    server.listen(0, '127.0.0.1', () => resolve((server.address() as { port: number }).port))
  })

/** The site the tool reaches: echoes what it gets, after a greeting of its own. */
async function echo(t: TestContext) {
  const sockets: Socket[] = []
  t.after(() => sockets.forEach(socket => socket.destroy()))
  return listen(
    t,
    createServer(socket => {
      sockets.push(socket)
      socket.on('error', () => {})
      socket.pipe(socket)
    }),
  )
}

/** A plain or TLS HTTP CONNECT proxy that wants `user:secret`, recording what it saw. */
async function httpProxy(t: TestContext, tls?: { key: string; cert: string }) {
  const seen: string[] = []
  const handle = (client: Socket) => {
    client.on('error', () => {})
    let head = ''
    const data = (chunk: Buffer) => {
      head += chunk.toString('latin1')
      const end = head.indexOf('\r\n\r\n')
      if (end < 0) return
      client.off('data', data)
      seen.push(head.slice(0, end))
      const [, target] = head.split('\r\n')[0].split(' ')
      if (!head.includes(`Proxy-Authorization: Basic ${Buffer.from('user:secret').toString('base64')}`))
        return client.end('HTTP/1.1 407 Proxy Authentication Required\r\n\r\n')
      const [host, port] = target.split(':')
      // site.test stands for a site on the internet; only this proxy knows where it is.
      const upstream = connect(Number(port), host === 'site.test' ? '127.0.0.1' : host, () => {
        client.write('HTTP/1.1 200 Connection established\r\n\r\n')
        const rest = Buffer.from(head.slice(end + 4), 'latin1')
        if (rest.length) upstream.write(rest)
        client.pipe(upstream).pipe(client)
      })
      upstream.on('error', () => client.destroy())
    }
    client.on('data', data)
  }
  const port = await listen(t, tls ? createTlsServer(tls, handle) : createServer(handle))
  return { port, seen }
}

/** A SOCKS5 proxy that wants `user:secret` and connects by host name. */
async function socksProxy(t: TestContext) {
  const seen: string[] = []
  const port = await listen(
    t,
    createServer(client => {
      client.on('error', () => {})
      let buffer = Buffer.alloc(0)
      let stage = 0
      client.on('data', function data(chunk: Buffer) {
        buffer = Buffer.concat([buffer, chunk])
        if (stage === 0 && buffer.length >= 2 + buffer[1]) {
          assert.ok([...buffer.subarray(2, 2 + buffer[1])].includes(2), 'offers username and password')
          buffer = buffer.subarray(2 + buffer[1])
          client.write(Buffer.from([5, 2]))
          stage = 1
        }
        if (stage === 1 && buffer.length >= 2 && buffer.length >= 3 + buffer[1] + buffer[2 + buffer[1]]) {
          const user = buffer.subarray(2, 2 + buffer[1]).toString()
          const pass = buffer.subarray(3 + buffer[1], 3 + buffer[1] + buffer[2 + buffer[1]]).toString()
          buffer = buffer.subarray(3 + buffer[1] + pass.length)
          const ok = user === 'user' && pass === 'secret'
          client.write(Buffer.from([1, ok ? 0 : 1]))
          if (!ok) return client.end()
          stage = 2
        }
        if (stage === 2 && buffer.length >= 7 && buffer[3] === 3 && buffer.length >= 7 + buffer[4]) {
          const host = buffer.subarray(5, 5 + buffer[4]).toString()
          const port = buffer.readUInt16BE(5 + buffer[4])
          seen.push(`${host}:${port}`)
          const rest = buffer.subarray(7 + buffer[4])
          client.off('data', data)
          const upstream = connect(port, host === 'site.test' ? '127.0.0.1' : host, () => {
            client.write(Buffer.from([5, 0, 0, 1, 127, 0, 0, 1, 0, 0]))
            if (rest.length) upstream.write(rest)
            client.pipe(upstream).pipe(client)
          })
          upstream.on('error', () => client.write(Buffer.from([5, 5, 0, 1, 0, 0, 0, 0, 0, 0])))
          stage = 3
        }
      })
    }),
  )
  return { port, seen }
}

const proxy = (fields: Partial<Proxy>): Proxy => ({
  id: 'a'.repeat(32),
  name: 'Office',
  type: 'http',
  host: '127.0.0.1',
  port: 1,
  username: 'user',
  password: 'secret',
  tls: false,
  skipTlsVerify: false,
  noProxy: [],
  ...fields,
})

/** Ask the session listener for a tunnel, as a coding tool does; answer with its reply. */
function tunnel(port: number, password: string | null, target: string, method = 'CONNECT') {
  return new Promise<{ status: string; socket: Socket }>((resolve, reject) => {
    const socket = connect(port, '127.0.0.1', () => {
      const auth =
        password === null
          ? ''
          : `Proxy-Authorization: Basic ${Buffer.from(`outpost:${password}`).toString('base64')}\r\n`
      socket.write(`${method} ${target} HTTP/1.1\r\nHost: ${target}\r\n${auth}\r\n`)
    })
    let head = ''
    socket.on('data', function data(chunk: Buffer) {
      head += chunk.toString('latin1')
      const end = head.indexOf('\r\n\r\n')
      if (end < 0) return
      socket.off('data', data)
      resolve({ status: head.slice(0, end), socket })
    })
    socket.on('error', reject)
  })
}

async function roundTrip(socket: Socket, bytes: Buffer) {
  const received: Buffer[] = []
  let length = 0
  await new Promise<void>(resolve => {
    socket.on('data', chunk => {
      received.push(Buffer.from(chunk))
      length += chunk.length
      if (length >= bytes.length) resolve()
    })
    socket.write(bytes)
  })
  socket.destroy()
  return Buffer.concat(received)
}

// Bytes that look like nothing in particular, so nothing could have parsed them.
const payload = Buffer.from(Array.from({ length: 70_000 }, (_, i) => (i * 7919) % 256))

test('a tunnel through an HTTP CONNECT proxy carries the bytes unchanged, signed in to the proxy', async t => {
  const site = await echo(t)
  const upstream = await httpProxy(t)
  const listener = await startProxyListener(() =>
    proxy({ port: upstream.port, noProxy: ['localhost', '.internal.example.com'] }),
  )
  t.after(() => listener.close())
  const { status, socket } = await tunnel(listener.port, listener.password, `127.0.0.1:${site}`)
  assert.match(status, /^HTTP\/1\.1 200 /)
  assert.deepEqual(await roundTrip(socket, payload), payload)
  assert.match(upstream.seen[0], new RegExp(`^CONNECT 127\\.0\\.0\\.1:${site} HTTP/1\\.1`))
  const env = listener.environment()
  assert.equal(env.HTTPS_PROXY, `http://outpost:${listener.password}@127.0.0.1:${listener.port}`)
  assert.equal(env.HTTP_PROXY, env.HTTPS_PROXY)
  assert.equal(env.NO_PROXY, 'localhost,127.0.0.1,::1,.internal.example.com')
  assert.equal(env.NODE_USE_ENV_PROXY, '1')
})

test('the listener wants its own password, only opens CONNECT tunnels, and explains failures', async t => {
  const site = await echo(t)
  const upstream = await httpProxy(t)
  let current = proxy({ port: upstream.port, password: 'wrong' })
  const listener = await startProxyListener(() => current)
  t.after(() => listener.close())
  const refused = await tunnel(listener.port, null, `127.0.0.1:${site}`)
  assert.match(refused.status, /^HTTP\/1\.1 407 [^\r\n]*\r\n[\s\S]*Proxy-Authenticate: Basic/)
  refused.socket.destroy()
  const guessed = await tunnel(listener.port, 'guess', `127.0.0.1:${site}`)
  assert.match(guessed.status, /^HTTP\/1\.1 407 /)
  guessed.socket.destroy()
  const plain = await tunnel(listener.port, listener.password, `http://127.0.0.1:${site}/`, 'GET')
  assert.match(plain.status, /^HTTP\/1\.1 405 [\s\S]*Allow: CONNECT/)
  plain.socket.destroy()
  // The machine's proxy refuses the stored password: a gateway error that says so.
  const rejected = await tunnel(listener.port, listener.password, `127.0.0.1:${site}`)
  assert.match(rejected.status, /^HTTP\/1\.1 502 /)
  rejected.socket.destroy()
  // Each tunnel reads the proxy afresh: a corrected password applies at once.
  current = proxy({ port: upstream.port })
  const fixed = await tunnel(listener.port, listener.password, `127.0.0.1:${site}`)
  assert.match(fixed.status, /^HTTP\/1\.1 200 /)
  fixed.socket.destroy()
})

test('hosts in No proxy are reached directly, without the machine proxy', async t => {
  const site = await echo(t)
  const upstream = await httpProxy(t)
  const listener = await startProxyListener(() => proxy({ port: upstream.port, noProxy: ['127.0.0.0/8'] }))
  t.after(() => listener.close())
  const { status, socket } = await tunnel(listener.port, listener.password, `127.0.0.1:${site}`)
  assert.match(status, /^HTTP\/1\.1 200 /)
  assert.deepEqual(await roundTrip(socket, payload), payload)
  assert.deepEqual(upstream.seen, [])
})

test('a SOCKS5 proxy gets the host name and the username and password', async t => {
  const site = await echo(t)
  const socks = await socksProxy(t)
  const listener = await startProxyListener(() => proxy({ type: 'socks5', port: socks.port }))
  t.after(() => listener.close())
  const { status, socket } = await tunnel(listener.port, listener.password, `site.test:${site}`)
  assert.match(status, /^HTTP\/1\.1 200 /)
  assert.deepEqual(await roundTrip(socket, payload), payload)
  assert.deepEqual(socks.seen, [`site.test:${site}`])
})

test('a proxy over TLS is verified unless its certificate check is skipped', async t => {
  let pem: { key: string; cert: string }
  const dir = mkdtempSync(join(tmpdir(), 'outpost-proxy-tls-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  try {
    execFileSync(
      'openssl',
      ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1', '-subj', '/CN=proxy.test'].concat([
        '-keyout',
        join(dir, 'key.pem'),
        '-out',
        join(dir, 'cert.pem'),
      ]),
      { stdio: 'ignore' },
    )
    pem = { key: readFileSync(join(dir, 'key.pem'), 'utf8'), cert: readFileSync(join(dir, 'cert.pem'), 'utf8') }
  } catch {
    return t.skip('openssl is not installed')
  }
  const site = await echo(t)
  const upstream = await httpProxy(t, pem)
  let current = proxy({ port: upstream.port, tls: true })
  const listener = await startProxyListener(() => current)
  t.after(() => listener.close())
  const checked = await tunnel(listener.port, listener.password, `127.0.0.1:${site}`)
  assert.match(checked.status, /^HTTP\/1\.1 502 /, 'a self-signed proxy certificate fails verification')
  checked.socket.destroy()
  current = proxy({ port: upstream.port, tls: true, skipTlsVerify: true })
  const skipped = await tunnel(listener.port, listener.password, `127.0.0.1:${site}`)
  assert.match(skipped.status, /^HTTP\/1\.1 200 /)
  assert.deepEqual(await roundTrip(skipped.socket, payload), payload)
})

/** A captive-portal check page: Success, or a portal's own page. */
async function page(t: TestContext, body = '<HTML><HEAD><TITLE>Success</TITLE></HEAD><BODY>Success</BODY></HTML>') {
  return listen(t, createHttpServer((_, response) => response.end(body)) as unknown as Server)
}

test('Test fetches a page with curl through a session listener, the way a coding tool does', async t => {
  try {
    execFileSync('curl', ['--version'], { stdio: 'ignore' })
  } catch {
    return t.skip('curl is not installed')
  }
  machine(t)
  const site = await page(t)
  const upstream = await httpProxy(t)
  const office = { name: 'Office', type: 'http', host: '127.0.0.1', port: upstream.port } as const
  const fields = { tls: false, skipTlsVerify: false, noProxy: [] }
  const good = await saveProxy({ ...office, ...fields, username: 'user', password: 'secret' })
  const url = `http://site.test:${site}/hotspot-detect.html`
  const result = await testProxy(good.id, url)
  assert.equal(result.url, url)
  assert.equal(result.direct, false)
  // Even a plain http:// page goes through a CONNECT tunnel.
  assert.match(upstream.seen.at(-1)!, new RegExp(`^CONNECT site\\.test:${site} HTTP/1\\.1`))

  // The machine's proxy refuses the password: the listener's reason, not curl's.
  const refused = await saveProxy({ ...office, ...fields, name: 'Refused', username: 'user', password: 'wrong' })
  await assert.rejects(
    testProxy(refused.id, url),
    /Could not reach site\.test:\d+ through Refused: the proxy answered HTTP\/1\.1 407/,
  )

  // A page other than Success, such as a captive portal's.
  const portal = await page(t, '<html>Sign in to the Wi-Fi</html>')
  await assert.rejects(testProxy(good.id, `http://site.test:${portal}/hotspot-detect.html`), /without its Success page/)

  // Nothing listens on the proxy's port.
  const closed = await saveProxy({ ...office, ...fields, name: 'Gone', port: 1, username: null, password: null })
  await assert.rejects(testProxy(closed.id, url), /Could not reach site\.test:\d+ through Gone: connect ECONNREFUSED/)
})
