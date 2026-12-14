import { serverOrigin } from './serverOrigin'
import type { GatewayAccess } from './auth'
import type { HarnessId } from './harnesses'

/** First-party native app login. Passwords and browser cookies never enter the app. */
export const desktopLoginLifetime = 30 * 24 * 60 * 60_000
export const desktopAuthorizationLifetime = 10 * 60_000
export const desktopProofPattern = '^[A-Za-z0-9_-]{43}$'
export const validDesktopProof = (value: unknown): value is string =>
  typeof value === 'string' && /^[A-Za-z0-9_-]{43}$/.test(value)

export interface DesktopAccount {
  id: string
  name: string
  email: string | null
}
export interface DesktopLogin {
  gateway?: GatewayAccess
  account: DesktopAccount
  expiresAt: number
}
export interface DesktopCredential extends DesktopLogin {
  token: string
}
export interface DesktopAuthorization {
  requestId: string
  expiresAt: number
}
export interface DesktopTarget {
  id: string
  name: string
}
export interface DesktopSession {
  sessionId: string
  targetId: string
  title: string
  detail: string
  tool: HarnessId
  /** Epoch milliseconds of most recent session activity/connection/creation. */
  lastUsedAt?: number
}
interface DesktopSessionReference {
  server: string
  accountId: string
  targetId: string
  sessionId: string
}

export function desktopLoginCallback(state: string, code: string) {
  return `outpost://login/${state}/${code}`
}

/** Session links identify their owner. A public download link only identifies its server. */
export type DesktopEntry = { server: string } & (
  | { accountId?: never; session?: never }
  | { accountId: string; session?: Pick<DesktopSessionReference, 'targetId' | 'sessionId'> & { serverId?: string } }
)
export function desktopEntryUrl(entry: DesktopEntry): string {
  const url = new URL('outpost://server')
  url.searchParams.set('origin', serverOrigin(entry.server))
  if (entry.accountId !== undefined) url.searchParams.set('account', entry.accountId)
  if (entry.session) {
    if (entry.session.serverId) url.searchParams.set('server', entry.session.serverId)
    url.searchParams.set('target', entry.session.targetId)
    url.searchParams.set('session', entry.session.sessionId)
  }
  return url.href
}

/** A session-scoped terminal grant obtained over authenticated HTTP. */
export interface DesktopLaunch extends DesktopSessionReference {
  loginId: string
  token: string
  title: string
}
