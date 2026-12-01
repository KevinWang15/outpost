import {
  desktopSessionId,
  validDesktopId,
  validDesktopSession,
  type DesktopSessionChoice,
  type DesktopAccount,
} from '../../shared/desktopAuth'
import type { DirectorySuggestions, Session, SessionInput, SessionUpdate } from '../../shared/model'
import { harnessIds } from '../../shared/harnesses'
import { softwareIds } from '../../shared/schemas'
import type { SessionFormOptions } from '../../shared/sessionCreation'
import {
  maxProxies,
  proxyIdPattern,
  proxyTypes,
  type ProxyInput,
  type ProxyTestResult,
  type ProxyView,
} from '../../shared/proxies'
import { parseServerTargets } from './server-targets'
import { ServerApiError } from './server-api'

type Request = (
  path: string,
  options?: { signal?: AbortSignal; body?: unknown; method?: string; timeoutMs?: number },
) => Promise<unknown>

/** Creating and editing sessions, bound to one saved login. ServerAccounts rechecks that
 * login before and after every request; the forms never select a credential. */
export function sessionServer(summary: { origin: string; account: DesktopAccount }, request: Request) {
  const path = (targetId: string) => {
    if (!validDesktopId(targetId)) throw new Error('Choose a machine.')
    return `/targets/${encodeURIComponent(targetId)}`
  }
  const sessionPath = (targetId: string, sessionId: string) => {
    if (!validDesktopId(sessionId)) throw new Error('Choose a session.')
    return `${path(targetId)}/sessions/${encodeURIComponent(sessionId)}`
  }
  const proxyPath = (targetId: string, proxyId?: string) => {
    if (proxyId !== undefined && !proxyIdPattern.test(proxyId)) throw new Error('Choose a proxy.')
    return `${path(targetId)}/proxies${proxyId === undefined ? '' : `/${proxyId}`}`
  }
  /** A proxy as the server describes it, checked before the native app shows it. */
  const proxy = (value: unknown): ProxyView => {
    const item = value as ProxyView
    const text = (field: unknown, max: number) => typeof field === 'string' && field.length > 0 && field.length <= max
    if (
      !item ||
      typeof item !== 'object' ||
      !proxyIdPattern.test(String(item.id)) ||
      !text(item.name, 80) ||
      !proxyTypes.includes(item.type) ||
      !text(item.host, 253) ||
      !Number.isInteger(item.port) ||
      !(item.username === null || text(item.username, 255)) ||
      typeof item.tls !== 'boolean' ||
      typeof item.skipTlsVerify !== 'boolean' ||
      typeof item.hasPassword !== 'boolean' ||
      !Array.isArray(item.noProxy) ||
      item.noProxy.length > 64 ||
      !item.noProxy.every(entry => text(entry, 253))
    )
      throw new Error('Invalid proxy response.')
    const { id, name, type, host, port, username, tls, skipTlsVerify, noProxy, hasPassword } = item
    return { id, name, type, host, port, username, tls, skipTlsVerify, noProxy, hasPassword }
  }
  /** A session as the server describes it; its fields are checked where they are used. */
  const session = (value: unknown, sessionId: string) => {
    const result = value as Session
    if (!result || typeof result !== 'object' || result.id !== sessionId || !result.config)
      throw new Error('Invalid session response.')
    return result
  }
  return {
    async session(targetId: string, sessionId: string, signal?: AbortSignal) {
      return session(await request(sessionPath(targetId, sessionId), { signal }), sessionId)
    },
    async update(targetId: string, sessionId: string, update: SessionUpdate) {
      return session(await request(sessionPath(targetId, sessionId), { method: 'PATCH', body: update }), sessionId)
    },
    async terminate(targetId: string, sessionId: string) {
      await request(`${sessionPath(targetId, sessionId)}/terminate`, { method: 'POST' })
    },
    async targets(signal: AbortSignal) {
      return parseServerTargets(await request('/targets', { signal }))
    },
    async options(targetId: string, signal: AbortSignal): Promise<SessionFormOptions> {
      const result = (await request(`${path(targetId)}/session-options`, { signal })) as SessionFormOptions
      if (
        !result ||
        !Array.isArray(result.tools) ||
        !Array.isArray(result.missing) ||
        !Array.isArray(result.proxies) ||
        result.tools.length > harnessIds.length ||
        result.missing.length > softwareIds.length ||
        result.proxies.length > maxProxies ||
        !result.tools.every(id => harnessIds.includes(id)) ||
        !result.missing.every(id => softwareIds.includes(id)) ||
        !result.proxies.every(item => proxyIdPattern.test(item?.id) && typeof item.name === 'string')
      )
        throw new Error('Invalid session creation options.')
      return {
        tools: result.tools,
        missing: result.missing,
        proxies: result.proxies.map(({ id, name }) => ({ id, name: name.slice(0, 80) })),
      }
    },
    async proxies(targetId: string, signal?: AbortSignal): Promise<ProxyView[]> {
      const result = await request(proxyPath(targetId), { signal })
      if (!Array.isArray(result) || result.length > maxProxies) throw new Error('Invalid proxy response.')
      return result.map(proxy)
    },
    /** Add a proxy, or change the one with `id`. */
    async saveProxy(targetId: string, input: ProxyInput, id?: string) {
      return proxy(await request(proxyPath(targetId, id), { method: id === undefined ? 'POST' : 'PUT', body: input }))
    },
    async removeProxy(targetId: string, id: string) {
      await request(proxyPath(targetId, id), { method: 'DELETE' })
    },
    async testProxy(targetId: string, id: string): Promise<ProxyTestResult> {
      // The machine allows curl 30 seconds, and the server 45.
      const result = (await request(`${proxyPath(targetId, id)}/test`, { method: 'POST', timeoutMs: 50_000 })) as
        ProxyTestResult | undefined
      if (
        !result ||
        typeof result.url !== 'string' ||
        !Number.isFinite(result.milliseconds) ||
        typeof result.direct !== 'boolean'
      )
        throw new Error('Invalid proxy test response.')
      return { url: result.url, milliseconds: result.milliseconds, direct: result.direct }
    },
    async directories(targetId: string, prefix: string, signal: AbortSignal): Promise<DirectorySuggestions> {
      const result = (await request(`${path(targetId)}/directories?path=${encodeURIComponent(prefix)}`, {
        signal,
      })) as DirectorySuggestions
      if (
        !result ||
        !Array.isArray(result.directories) ||
        result.directories.length > 200 ||
        !result.directories.every(item => typeof item === 'string' && item.length > 0 && item.length <= 4096) ||
        typeof result.truncated !== 'boolean'
      )
        throw new Error('Invalid directory suggestions.')
      return { directories: result.directories, truncated: result.truncated }
    },
    async create(targetId: string, input: SessionInput, requestId: string): Promise<DesktopSessionChoice> {
      try {
        const result = await request(`${path(targetId)}/sessions`, { body: { requestId, input } })
        if (!validDesktopSession(result, targetId)) throw new Error('Invalid created session response.')
        const reference = {
          server: summary.origin,
          accountId: summary.account.id,
          targetId,
          sessionId: result.sessionId,
        }
        return {
          ...reference,
          id: desktopSessionId(reference),
          title: result.title,
          detail: result.detail,
          tool: result.tool,
          ...(result.lastUsedAt !== undefined ? { lastUsedAt: result.lastUsedAt } : {}),
        }
      } catch (error) {
        if (error instanceof ServerApiError && error.status >= 400 && error.status < 500 && error.status !== 408)
          throw error
        throw new Error('Creation could not be confirmed. Try again with the same settings to recover the session.', {
          cause: error,
        })
      }
    },
  }
}
