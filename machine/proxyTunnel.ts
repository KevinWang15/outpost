// A session's proxy: a CONNECT listener on 127.0.0.1 that the session's own Outpost
// process opens for its coding tool, and the tunnels it opens through the machine's
// proxy. After CONNECT, Outpost only copies bytes in both directions: the tool's TLS
// runs end to end to its provider, as through any proxy.
import { randomBytes, timingSafeEqual } from 'node:crypto'
import { connect as tcp, createServer, isIP, type Socket } from 'node:net'
import { connect as tlsConnect } from 'node:tls'
import { bypassesProxy, proxyEnvironment, type Proxy } from '../shared/proxies'

/** Reads a socket's bytes in order, for a handshake, then hands back the rest. */
function reader(socket: Socket) {
  let buffer = Buffer.alloc(0)
  let wake: (() => void) | null = null
  let failure: Error | null = null
  const data = (chunk: Buffer) => {
    buffer = Buffer.concat([buffer, chunk])
    wake?.()
  }
  const end = (error?: Error) => {
    failure = error ?? new Error('the connection closed during the handshake')
    wake?.()
  }
  const closed = () => end()
  socket.on('data', data)
  socket.once('error', end)
  socket.once('close', closed)
  const wait = async (ready: () => boolean) => {
    while (!ready()) {
      if (failure) throw failure
      await new Promise<void>(resolve => (wake = resolve))
      wake = null
    }
  }
  return {
    async bytes(count: number) {
      await wait(() => buffer.length >= count)
      const taken = buffer.subarray(0, count)
      buffer = buffer.subarray(count)
      return taken
    },
    async until(separator: string, limit: number) {
      await wait(() => {
        if (buffer.indexOf(separator) >= 0) return true
        if (buffer.length > limit) throw new Error('the handshake is too long')
        return false
      })
      const at = buffer.indexOf(separator) + separator.length
      const taken = buffer.subarray(0, at)
      buffer = buffer.subarray(at)
      return taken.toString('latin1')
    },
    /** Stop reading; what arrived after the handshake. */
    release() {
      socket.off('data', data)
      socket.off('error', end)
      socket.off('close', closed)
      socket.pause()
      return buffer
    },
  }
}

/** `host:port` or `[v6]:port`, as CONNECT names a target. */
export function parseTarget(authority: string) {
  const match = /^(?:\[([0-9a-fA-F:.]+)\]|([A-Za-z0-9._-]+)):(\d{1,5})$/.exec(authority)
  const port = Number(match?.[3])
  if (!match || port < 1 || port > 65535) return null
  return { host: match[1] ?? match[2], port }
}

const socksErrors: Record<number, string> = {
  1: 'general failure',
  2: 'connection not allowed by its rules',
  3: 'network unreachable',
  4: 'host unreachable',
  5: 'connection refused',
  6: 'time to live expired',
  7: 'command not supported',
  8: 'address type not supported',
}

function opened(socket: Socket, event: 'connect' | 'secureConnect', signal: AbortSignal) {
  return new Promise<void>((resolve, reject) => {
    const abort = () => reject(new Error('it did not answer in time'))
    signal.addEventListener('abort', abort, { once: true })
    socket.once(event, () => {
      signal.removeEventListener('abort', abort)
      resolve()
    })
    socket.once('error', error => {
      signal.removeEventListener('abort', abort)
      reject(error)
    })
  })
}

/** A tunnel to `target` through `proxy`, ready to carry the tool's own bytes, and any
 * bytes the target already sent. */
export async function openTunnel(proxy: Proxy, target: string, signal: AbortSignal) {
  const destination = parseTarget(target)
  if (!destination) throw new Error(`${target} is not a host and port`)
  let socket: Socket
  if (proxy.type === 'http' && proxy.tls) {
    socket = tlsConnect({
      host: proxy.host,
      port: proxy.port,
      servername: isIP(proxy.host) ? undefined : proxy.host,
      // Only the proxy's own certificate; tunnelled TLS is the tool's own.
      rejectUnauthorized: !proxy.skipTlsVerify,
      ALPNProtocols: ['http/1.1'],
    })
    await opened(socket, 'secureConnect', signal)
  } else {
    socket = tcp({ host: proxy.host, port: proxy.port })
    await opened(socket, 'connect', signal)
  }
  const abort = () => socket.destroy(new Error('it did not answer in time'))
  signal.addEventListener('abort', abort, { once: true })
  const read = reader(socket)
  try {
    if (proxy.type === 'http') {
      const credentials =
        proxy.username !== null
          ? `Proxy-Authorization: Basic ${Buffer.from(`${proxy.username}:${proxy.password ?? ''}`).toString('base64')}\r\n`
          : ''
      socket.write(`CONNECT ${target} HTTP/1.1\r\nHost: ${target}\r\n${credentials}\r\n`)
      const response = await read.until('\r\n\r\n', 16 * 1024)
      const status = /^HTTP\/1\.[01] (\d{3})[^\r\n]*/.exec(response)
      if (status?.[1] !== '200') throw new Error(`the proxy answered ${status?.[0] ?? 'something other than HTTP'}`)
    } else {
      const methods = proxy.username !== null ? [0x00, 0x02] : [0x00]
      socket.write(Buffer.from([5, methods.length, ...methods]))
      const [version, method] = await read.bytes(2)
      if (version !== 5) throw new Error('it is not a SOCKS5 proxy')
      if (method === 0xff) throw new Error('it accepts none of the offered sign-in methods')
      if (method === 0x02) {
        const user = Buffer.from(proxy.username ?? ''),
          pass = Buffer.from(proxy.password ?? '')
        socket.write(Buffer.concat([Buffer.from([1, user.length]), user, Buffer.from([pass.length]), pass]))
        const [, status] = await read.bytes(2)
        if (status !== 0) throw new Error('it refused the username or password')
      }
      const { host, port } = destination
      const kind = isIP(host)
      const address =
        kind === 4
          ? Buffer.from([1, ...host.split('.').map(Number)])
          : kind === 6
            ? Buffer.concat([Buffer.from([4]), ipv6Bytes(host)])
            : Buffer.concat([Buffer.from([3, Buffer.byteLength(host)]), Buffer.from(host)])
      socket.write(Buffer.concat([Buffer.from([5, 1, 0]), address, Buffer.from([port >> 8, port & 0xff])]))
      const [, reply, , type] = await read.bytes(4)
      if (reply !== 0) throw new Error(`it could not connect: ${socksErrors[reply] ?? `error ${reply}`}`)
      const length = type === 1 ? 4 : type === 4 ? 16 : (await read.bytes(1))[0]
      await read.bytes(length + 2)
    }
    signal.removeEventListener('abort', abort)
    return { socket, head: read.release() }
  } catch (error) {
    signal.removeEventListener('abort', abort)
    socket.destroy()
    throw signal.aborted ? new Error('it did not answer in time') : error
  }
}

function ipv6Bytes(address: string) {
  const [head, tail = ''] = address.split('::')
  const parts = (text: string) => (text ? text.split(':') : [])
  const left = parts(head),
    right = parts(tail)
  const groups = [...left, ...Array(8 - left.length - right.length).fill('0'), ...right]
  return Buffer.from(groups.flatMap(group => [parseInt(group, 16) >> 8, parseInt(group, 16) & 0xff]))
}

function reply(socket: Socket, code: number, reason: string, body: string, extra = '') {
  const text = Buffer.from(body + '\n')
  socket.end(
    `HTTP/1.1 ${code} ${reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: ${text.length}\r\n${extra}Connection: close\r\n\r\n` +
      text.toString(),
  )
}

/** The session's CONNECT listener, for as long as the session's process runs. Each
 * tunnel reads the proxy afresh, so edits apply to the next connection. `onFailure`
 * hears why a tunnel could not open, beyond the 502 the client gets. */
export async function startProxyListener(
  proxyFor: () => Proxy,
  { onFailure }: { onFailure?: (message: string) => void } = {},
) {
  const password = randomBytes(9).toString('base64url')
  const expected = Buffer.from('Basic ' + Buffer.from(`outpost:${password}`).toString('base64'))
  const server = createServer(client => void serve(client))
  server.maxConnections = 512
  async function serve(client: Socket) {
    client.on('error', () => client.destroy())
    client.setTimeout(30_000, () => client.destroy())
    const read = reader(client)
    let head: string
    try {
      head = await read.until('\r\n\r\n', 16 * 1024)
    } catch {
      return client.destroy()
    }
    const [line, ...headers] = head.split('\r\n')
    const [method, target] = line.split(' ')
    const authorization = headers.find(header => /^proxy-authorization:/i.test(header))?.replace(/^[^:]*:\s*/, '')
    const given = Buffer.from(authorization ?? '')
    if (given.length !== expected.length || !timingSafeEqual(given, expected))
      return reply(
        client,
        407,
        'Proxy Authentication Required',
        "Use the session's own proxy address.",
        'Proxy-Authenticate: Basic realm="Outpost"\r\n',
      )
    if (method !== 'CONNECT')
      return reply(
        client,
        405,
        'Method Not Allowed',
        "Outpost's session proxy only opens CONNECT tunnels. Add this host to the proxy's No proxy list to reach it directly.",
        'Allow: CONNECT\r\n',
      )
    const destination = parseTarget(target ?? '')
    if (!destination) return reply(client, 400, 'Bad Request', `${target} is not a host and port.`)
    const fail = (message: string) => {
      onFailure?.(message)
      reply(client, 502, 'Bad Gateway', message)
    }
    let proxy: Proxy
    try {
      proxy = proxyFor()
    } catch (error) {
      return fail((error as Error).message)
    }
    let upstream: Socket, early: Buffer
    try {
      if (bypassesProxy(destination.host, proxy.noProxy)) {
        upstream = tcp({ host: destination.host, port: destination.port })
        await opened(upstream, 'connect', AbortSignal.timeout(20_000))
        early = Buffer.alloc(0)
      } else ({ socket: upstream, head: early } = await openTunnel(proxy, target, AbortSignal.timeout(20_000)))
    } catch (error) {
      return fail(`Could not reach ${target} through ${proxy.name}: ${(error as Error).message}.`)
    }
    if (client.destroyed) return upstream.destroy()
    client.setTimeout(0)
    const sent = read.release()
    client.write('HTTP/1.1 200 Connection established\r\n\r\n')
    if (early.length) client.write(early)
    if (sent.length) upstream.write(sent)
    const close = () => {
      client.destroy()
      upstream.destroy()
    }
    upstream.on('error', close)
    client.on('error', close)
    upstream.on('close', close)
    client.on('close', close)
    client.pipe(upstream)
    upstream.pipe(client)
    client.resume()
    upstream.resume()
  }
  await new Promise<void>((resolve, reject) => {
    server.once('error', reject)
    server.listen(0, '127.0.0.1', () => resolve())
  })
  const address = server.address()
  const port = typeof address === 'object' && address ? address.port : 0
  server.unref()
  return {
    port,
    password,
    /** The coding tool's proxy variables, with the proxy's No proxy list as it is now. */
    environment: () => proxyEnvironment(port, password, proxyFor().noProxy),
    close: () => new Promise<void>(resolve => server.close(() => resolve())),
  }
}
