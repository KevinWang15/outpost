import { randomBytes, createHash } from 'node:crypto'
import type { APIRequestContext, WebSocketRoute } from '@playwright/test'
import { parseDesktopLoginCallback } from '../fixtures/desktop-login'
import type { DesktopLaunch } from '../../shared/desktopAuth'
import type { Checkpoint } from '../../frontend/types/generated/Checkpoint'

// Inspect xterm's DOM fallback deterministically on both engines. GPU coverage lives separately.
export function useDomRenderer() {
  const getContext = HTMLCanvasElement.prototype.getContext
  HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, type, ...args) {
    if (String(type).includes('webgl')) return null
    return getContext.call(this, type, ...args)
  } as typeof getContext
}

/** Browser socket fixtures use the same Checkpoint v1 initial handshake as the real service. */
export function restoreEmptyTerminal(socket: WebSocketRoute) {
  const params = new URL(socket.url()).searchParams
  const cols = Number(params.get('cols')) || 80
  const rows = Number(params.get('rows')) || 24
  const parts: Checkpoint[] = [
    { phase: 'begin', version: 1, cols, rows, altScreen: false },
    { phase: 'end', footer: '' },
  ]
  for (const checkpoint of parts) socket.send(JSON.stringify({ type: 'restore', checkpoint }))
  socket.send(JSON.stringify({ type: 'ready' }))
}

/** Obtain app-owned terminal grants through the same approval/exchange API as the Desktop bridge. */
export async function appConnection(
  request: APIRequestContext,
  targetId: string,
  sessionId: string,
): Promise<DesktopLaunch> {
  const headers = { 'x-outpost-request': '1' },
    verifier = randomBytes(32).toString('base64url')
  const start = await request.post('/api/desktop/authorizations', {
    headers,
    data: {
      state: randomBytes(32).toString('base64url'),
      challenge: createHash('sha256').update(verifier).digest('base64url'),
    },
  })
  const { requestId } = await start.json()
  const approval = await request.post(`/api/desktop/authorizations/${requestId}`, {
    headers,
    data: { allow: true, accountId: 'local' },
  })
  const { code } = parseDesktopLoginCallback((await approval.json()).callback)
  const login = await request.post('/api/desktop/token', { headers, data: { code, verifier } })
  const { token } = await login.json()
  return (
    await request.post(`/api/desktop/targets/${targetId}/sessions/${sessionId}/connect`, {
      headers: { ...headers, authorization: `Bearer ${token}` },
    })
  ).json()
}
