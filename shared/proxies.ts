// Proxies a machine defines for its sessions' coding tools. A session that uses one
// gets HTTP(S)_PROXY pointing at a CONNECT listener its own Outpost process opens on
// 127.0.0.1; each tunnel goes through the machine's proxy, an HTTP CONNECT proxy
// (optionally over TLS) or a SOCKS5 proxy. Outpost only opens tunnels and copies their
// bytes: the coding tool's TLS runs end to end to its provider, as with any proxy.
import Type, { type Static } from 'typebox'
import { Value } from 'typebox/value'

export const proxyTypes = ['http', 'socks5'] as const
export type ProxyType = (typeof proxyTypes)[number]
export const proxyTypeLabels: Record<ProxyType, string> = { http: 'HTTP (CONNECT)', socks5: 'SOCKS5' }

/** How sessions and clients name a proxy. */
export const proxyIdPattern = /^[0-9a-f]{32}$/
export const proxyId = Type.String({ pattern: proxyIdPattern.source })
/** A proxy as a session form lists it. */
export interface ProxyChoice {
  id: string
  name: string
}

/** Hosts that bypass a proxy by default: this machine itself. */
export const defaultNoProxy = ['localhost', '127.0.0.1', '::1']
export const maxProxies = 32

const plain = (maxLength: number) => Type.String({ minLength: 1, maxLength, pattern: '^[^\\u0000-\\u001f\\u007f]+$' })
/** A host name or an IP address, without scheme, path or port. */
const host = Type.String({ minLength: 1, maxLength: 253, pattern: '^[A-Za-z0-9._:\\[\\]-]+$' })
const noProxyEntry = Type.String({ minLength: 1, maxLength: 253, pattern: '^[A-Za-z0-9.*_:\\[\\]/-]+$' })
const fields = {
  name: Type.String({ minLength: 1, maxLength: 80, pattern: '^(?=.*\\S)[^\\u0000-\\u001f\\u007f]+$' }),
  type: Type.Enum(proxyTypes),
  host,
  port: Type.Integer({ minimum: 1, maximum: 65535 }),
  username: Type.Union([plain(255), Type.Null()]),
  /** HTTP: the proxy is reached over TLS (an https:// proxy). */
  tls: Type.Boolean(),
  /** HTTP over TLS: do not verify the proxy's own certificate. Tunnelled traffic is
   * the coding tool's own TLS and is never touched. */
  skipTlsVerify: Type.Boolean(),
  noProxy: Type.Array(noProxyEntry, { maxItems: 64 }),
}
const strict = { additionalProperties: false } as const

/** A proxy as the machine stores it, password included. */
export const proxySchema = Type.Object(
  { id: proxyId, ...fields, password: Type.Union([plain(255), Type.Null()]) },
  strict,
)
export type Proxy = Static<typeof proxySchema>

/** A proxy as clients see it: whether it has a password, never the password. */
export type ProxyView = Omit<Proxy, 'password'> & { hasPassword: boolean }

/** Adding or changing a proxy. A missing password keeps the stored one; null clears it. */
export const proxyInputSchema = Type.Object(
  { ...fields, password: Type.Optional(Type.Union([plain(255), Type.Null()])) },
  strict,
)
export type ProxyInput = Static<typeof proxyInputSchema>

/** The page a proxy test fetches, as a coding tool would through its session proxy. */
export const proxyTestUrl = 'https://captive.apple.com/hotspot-detect.html'

/** A test that reached the page: in how long, and whether No proxy sent it direct. */
export interface ProxyTestResult {
  url: string
  milliseconds: number
  direct: boolean
}

export const proxyView = ({ password, ...proxy }: Proxy): ProxyView => ({ ...proxy, hasPassword: password !== null })

/** The port each type usually listens on, a new proxy's default. */
export const proxyDefaultPorts: Record<ProxyType, number> = { http: 3128, socks5: 1080 }

/** Add or Edit proxy as typed, in the web's dialog and Outpost Desktop's form alike. */
export interface ProxyForm {
  name: string
  type: ProxyType
  host: string
  port: string
  username: string
  password: string
  /** Edit: remove the stored password. */
  clearPassword: boolean
  tls: boolean
  skipTlsVerify: boolean
  /** Separated by commas, spaces or lines. */
  noProxy: string
}

/** What a proxy form saves. On an edit, an empty password field keeps the stored
 * password (left out); a new proxy without one has none. */
export function proxyFormInput(form: ProxyForm, editing: boolean): ProxyInput {
  const username = form.username.trim() || null
  const typed = form.password || (editing ? undefined : null)
  const password = form.clearPassword || username === null ? null : typed
  const tls = form.type === 'http' && form.tls
  return {
    name: form.name.trim(),
    type: form.type,
    host: form.host.trim(),
    port: Number(form.port.trim() || NaN),
    username,
    ...(password === undefined ? {} : { password }),
    tls,
    skipTlsVerify: tls && form.skipTlsVerify,
    noProxy: form.noProxy.split(/[\s,]+/).filter(Boolean),
  }
}

/** A proxy in one line, as both apps list it: its address, then how it signs in. */
export function proxySummary(proxy: ProxyView) {
  const scheme = proxy.type === 'socks5' ? 'socks5' : proxy.tls ? 'https' : 'http'
  return [
    `${scheme}://${proxy.host}:${proxy.port}`,
    ...(proxy.username ? [`signs in as ${proxy.username}`] : []),
    ...(proxy.skipTlsVerify ? ['certificate not checked'] : []),
  ].join(' · ')
}

/** What a passed Test says, for the proxy it tested. */
export function proxyTestMessage(proxy: Pick<ProxyView, 'name'>, result: ProxyTestResult) {
  const host = new URL(result.url).hostname
  return result.direct
    ? `Reached ${host} directly in ${result.milliseconds} ms: it is in ${proxy.name}’s No proxy list`
    : `Reached ${host} through ${proxy.name} in ${result.milliseconds} ms`
}

/** What is wrong with a proxy input, in words, or null. */
export function proxyProblem(value: unknown): string | null {
  if (Value.Check(proxyInputSchema, value)) {
    const input = value as ProxyInput
    if (input.type === 'socks5' && (input.tls || input.skipTlsVerify)) return 'TLS settings apply to HTTP proxies only.'
    if (input.skipTlsVerify && !input.tls) return 'Skip TLS verification applies to a proxy reached over TLS.'
    if ((input.password ?? null) !== null && input.username === null) return 'Enter the username for the password.'
    return null
  }
  const error = [...Value.Errors(proxyInputSchema, value)][0]
  const field = error?.instancePath.split('/')[1]
  switch (field) {
    case 'name':
      return 'Enter a name of up to 80 characters.'
    case 'host':
      return 'Enter the proxy host name or IP address, without a scheme or port.'
    case 'port':
      return 'Enter a port from 1 to 65535.'
    case 'username':
    case 'password':
      return 'Usernames and passwords are up to 255 characters, without control characters.'
    case 'noProxy':
      return 'No proxy entries are host names, domains like .example.com, IP addresses or CIDR ranges, up to 64.'
    default:
      return 'These proxy settings are not valid.'
  }
}

/** Whether a tunnel to `host` bypasses the proxy: an exact name or address, a domain
 * suffix (`example.com` or `.example.com`), `*`, or an IPv4 CIDR range. */
export function bypassesProxy(host: string, noProxy: readonly string[]) {
  const name = host.replace(/^\[|\]$/g, '').toLowerCase()
  return noProxy.some(raw => {
    const entry = raw.toLowerCase().replace(/^\[|\]$/g, '')
    if (entry === '*') return true
    if (entry.includes('/')) return inCidr(name, entry)
    const domain = entry.replace(/^\*?\./, '')
    return name === domain || name.endsWith('.' + domain)
  })
}

function inCidr(address: string, cidr: string) {
  const [base, bits] = cidr.split('/')
  const ip = ipv4(address),
    network = ipv4(base),
    prefix = Number(bits)
  if (ip === null || network === null || !Number.isInteger(prefix) || prefix < 0 || prefix > 32) return false
  const mask = prefix === 0 ? 0 : (~0 << (32 - prefix)) >>> 0
  return (ip & mask) >>> 0 === (network & mask) >>> 0
}

function ipv4(value: string) {
  const parts = value.split('.')
  if (parts.length !== 4 || !parts.every(part => /^\d{1,3}$/.test(part) && Number(part) <= 255)) return null
  return parts.reduce((sum, part) => sum * 256 + Number(part), 0)
}

/** The variables a coding tool reads to use the session's local CONNECT listener. */
export function proxyEnvironment(port: number, password: string, noProxy: readonly string[]) {
  const url = `http://outpost:${password}@127.0.0.1:${port}`
  const bypass = [...new Set([...defaultNoProxy, ...noProxy])].join(',')
  return {
    HTTPS_PROXY: url,
    HTTP_PROXY: url,
    ALL_PROXY: url,
    https_proxy: url,
    http_proxy: url,
    all_proxy: url,
    NO_PROXY: bypass,
    no_proxy: bypass,
    // Node's own switch to honor these in its built-in fetch.
    NODE_USE_ENV_PROXY: '1',
  }
}
