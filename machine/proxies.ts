// The proxies this machine defines for its sessions' coding tools, in
// `~/.outpost/proxies.json`, owner-only. Clients see them without passwords.
import { execFile } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { Value } from 'typebox/value'
import {
  bypassesProxy,
  maxProxies,
  proxyProblem,
  proxySchema,
  proxyTestUrl,
  proxyView,
  type Proxy,
  type ProxyInput,
  type ProxyTestResult,
  type ProxyView,
} from '../shared/proxies'
import { readRegistry, RegistryError } from './registry'
import { locked, readJson, statePath, writeJson } from './state'
import { startProxyListener } from './proxyTunnel'

const path = () => statePath('proxies.json')

export function readProxies(): Proxy[] {
  const stored = readJson<unknown>(path(), [])
  if (!Array.isArray(stored) || !stored.every(item => Value.Check(proxySchema, item)))
    throw new RegistryError(`${path()} is not a valid proxy list. Fix or remove it.`, 500)
  return stored as Proxy[]
}

export const listProxies = (): ProxyView[] => readProxies().map(proxyView)

function findProxy(id: unknown, proxies = readProxies()) {
  const proxy = proxies.find(item => item.id === id)
  if (!proxy) throw new RegistryError('Proxy not found.', 404)
  return proxy
}

/** The proxy a session names, or an error a person can act on. */
export function sessionProxy(id: string) {
  const proxy = readProxies().find(item => item.id === id)
  if (!proxy)
    throw new RegistryError(
      "This session's proxy was removed from the machine. Edit the session to choose another proxy, or No proxy.",
      409,
      { field: 'proxy' },
    )
  return proxy
}

/** A session's CONNECT listener for the proxy it names, open until `close`. The
 * terminal service, the chat host and Test all reach a proxy through this. */
export async function openSessionProxy(id: string, options?: Parameters<typeof startProxyListener>[1]) {
  sessionProxy(id) // A removed proxy stops the start, before any port opens.
  return startProxyListener(() => sessionProxy(id), options)
}

/** Add a proxy, or change the one with `id`. */
export async function saveProxy(input: unknown, id?: unknown): Promise<ProxyView> {
  const problem = proxyProblem(input)
  if (problem) throw new RegistryError(problem, 400)
  const fields = input as ProxyInput
  return locked('proxies', () => {
    const proxies = readProxies()
    const index = id === undefined ? -1 : proxies.indexOf(findProxy(id, proxies))
    if (proxies.some((item, i) => i !== index && item.name.toLowerCase() === fields.name.trim().toLowerCase()))
      throw new RegistryError('A proxy with this name already exists on this machine. Choose another name.', 409)
    if (index < 0 && proxies.length >= maxProxies)
      throw new RegistryError(`A machine holds at most ${maxProxies} proxies.`, 409)
    const previous = index >= 0 ? proxies[index] : null
    const proxy: Proxy = {
      ...fields,
      id: previous?.id ?? randomBytes(16).toString('hex'),
      name: fields.name.trim(),
      password:
        fields.username === null
          ? null
          : fields.password === undefined
            ? (previous?.password ?? null)
            : fields.password,
    }
    if (index < 0) proxies.push(proxy)
    else proxies[index] = proxy
    writeJson(path(), proxies)
    return proxyView(proxy)
  })
}

/** Remove a proxy no session uses. */
export async function removeProxy(id: unknown) {
  return locked('proxies', () => {
    const proxies = readProxies()
    const proxy = findProxy(id, proxies)
    const users = readRegistry().sessions.filter(session => session.config.proxy === proxy.id)
    if (users.length)
      throw new RegistryError(
        `${proxy.name} is used by ${users.map(session => session.name).join(', ')}. Choose another proxy for them first.`,
        409,
      )
    writeJson(
      path(),
      proxies.filter(item => item !== proxy),
    )
  })
}

/** Check a proxy the way a session uses it. Open a session's own CONNECT listener,
 * then fetch the test page with curl, given only the proxy variables a coding tool
 * gets. curl tunnels it with CONNECT (`--proxytunnel`), as coding tools reach their
 * providers, so a pass means a session's tool can get through. */
export async function testProxy(id: unknown, url = proxyTestUrl): Promise<ProxyTestResult> {
  const proxy = findProxy(id)
  let failure: string | null = null
  const listener = await openSessionProxy(proxy.id, { onFailure: message => (failure = message) })
  const started = performance.now()
  try {
    const env = { PATH: process.env.PATH ?? '/usr/local/bin:/usr/bin:/bin', ...listener.environment() }
    const marker = '\nOUTPOST-STATUS:'
    const args = ['-q', '--silent', '--show-error', '--proxytunnel', '--max-time', '30']
    const result = await run('curl', [...args, '--write-out', `${marker}%{http_code}`, url], env)
    if (result.missing)
      throw new RegistryError('Testing a proxy runs curl on the machine. Install curl, then test again.', 424)
    const at = result.stdout.lastIndexOf(marker)
    const status = at < 0 ? '' : result.stdout.slice(at + marker.length).trim()
    if (result.code !== 0 || at < 0)
      throw new RegistryError(failure ?? (result.stderr.trim() || `curl exited with code ${result.code}.`), 502)
    if (status !== '200' || !/<TITLE>Success<\/TITLE>/i.test(result.stdout.slice(0, at)))
      throw new RegistryError(
        `${url} answered HTTP ${status} without its Success page. The proxy may block it or want a sign-in page first.`,
        502,
      )
    return {
      url,
      milliseconds: Math.round(performance.now() - started),
      direct: bypassesProxy(new URL(url).hostname, proxy.noProxy),
    }
  } finally {
    void listener.close()
  }
}

/** Run a program to its end, keeping what it printed. */
function run(command: string, args: string[], env: NodeJS.ProcessEnv) {
  return new Promise<{ code: number | null; stdout: string; stderr: string; missing: boolean }>(resolve => {
    execFile(command, args, { env, maxBuffer: 1024 * 1024, timeout: 40_000 }, (error, stdout, stderr) => {
      const code = error ? (typeof error.code === 'number' ? error.code : null) : 0
      resolve({ code, stdout, stderr, missing: (error as NodeJS.ErrnoException | null)?.code === 'ENOENT' })
    })
  })
}
