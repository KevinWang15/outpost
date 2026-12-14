import type { GatewayServer } from '../shared/auth'
import { outpostVersion } from '../shared/outpostRelease'
import type { InstallationEvent } from '../shared/model'
import { errorDetails, type ErrorDetails, type ErrorField, type ErrorCode } from '../shared/errors'

export class ApiError extends Error {
  readonly code?: ErrorCode
  readonly field?: ErrorField
  constructor(
    message: string,
    readonly status: number,
    details: ErrorDetails = {},
  ) {
    super(message)
    Object.assign(this, errorDetails(details))
  }
}

function unauthorized(path: string, status: number) {
  if (status === 401 && !path.startsWith('/auth/')) window.dispatchEvent(new Event('outpost:unauthorized'))
}

export type WorkspaceClient = ReturnType<typeof createClient>

// All operations, including cleanup saves, stay bound to the workspace that
// created them even if a different server is selected while they're in flight.
export function createClient(server?: { id: string; revision: string; onStale: () => void }) {
  async function request(path: string, init: RequestInit = {}) {
    const headers = new Headers(init.headers)
    headers.set('x-outpost-request', '1')
    headers.set('x-outpost-version', outpostVersion)
    if (server) {
      headers.set('x-outpost-server', server.id)
      headers.set('x-outpost-revision', server.revision)
    }
    const response = await fetch(path, { cache: 'no-store', credentials: 'same-origin', ...init, headers })
    if (response.status === 412 && !init.signal?.aborted) server?.onStale()
    return response
  }

  // EventSource, WebSocket and native browser downloads cannot set headers.
  function select(path: string) {
    if (!server) return path
    return (
      path + (path.includes('?') ? '&' : '?') + '_outpost=' + [server.id, server.revision, outpostVersion].join('.')
    )
  }

  function url(path: string) {
    // Signed file links come from the paired server and must stay on this origin.
    if (!path.startsWith('/api/')) throw new Error('Invalid workspace link.')
    return select(path)
  }

  function open(endpoint: URL) {
    return new WebSocket(select(endpoint.href))
  }

  async function api<T>(path: string, method = 'GET', body?: unknown, signal?: AbortSignal): Promise<T> {
    const response = await request(`/api${path}`, {
      signal,
      method,
      ...(body instanceof Blob
        ? { headers: { 'content-type': 'application/octet-stream' }, body }
        : body
          ? { headers: { 'content-type': 'application/json' }, body: JSON.stringify(body) }
          : {}),
    })
    if (!response.ok) {
      const error = await response.json().catch(() => ({ message: response.statusText }))
      unauthorized(path, response.status)
      throw new ApiError(error.message, response.status, errorDetails(error))
    }
    return response.status === 204 ? (undefined as T) : response.json()
  }
  return { api, request, url, open, serverId: server?.id }
}

export const direct = createClient()
export const { api } = direct

export async function streamInstallation(
  client: WorkspaceClient,
  targetId: string,
  jobId: string,
  onEvent: (event: InstallationEvent) => void,
  signal: AbortSignal,
) {
  const response = await client.request(`/api/targets/${targetId}/installations/${jobId}/events`, {
    signal,
  })
  if (!response.ok) {
    const error = await response.json().catch(() => ({ message: response.statusText }))
    unauthorized('/targets', response.status)
    throw new ApiError(error.message, response.status, errorDetails(error))
  }
  if (!response.body) throw new Error('Installation output stream is unavailable')
  const reader = response.body.getReader(),
    decoder = new TextDecoder()
  let pending = ''
  try {
    while (true) {
      const { value, done } = await reader.read()
      pending += decoder.decode(value, { stream: !done })
      let end
      while ((end = pending.indexOf('\n')) >= 0) {
        const line = pending.slice(0, end)
        pending = pending.slice(end + 1)
        if (line) onEvent(JSON.parse(line))
      }
      if (pending.length > 1024 * 1024) throw new Error('Invalid installation log stream')
      if (done) {
        if (pending.trim()) throw new Error('Incomplete installation log stream')
        break
      }
    }
  } finally {
    await reader.cancel().catch(() => {})
    reader.releaseLock()
  }
}

export function acknowledgeServer(server: GatewayServer) {
  return api('/gateway/servers/' + server.id + '/acknowledge', 'POST', { revision: server.revision })
}
