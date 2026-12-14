import { createContext, useContext, useMemo } from 'react'
import type { GatewayServer } from '../../shared/auth'
import { api, createApi } from '../api'
import { useAuth } from '../auth/useAuth'

// UI controls only. The server independently admits each supported operation.
const directActions = { manageMachines: true, manageIndex: true, openChat: true }
const gatewayActions = { manageMachines: false, manageIndex: false, openChat: false }

export const RemoteWorkspace = createContext<{
  server: GatewayServer
  switchServer: () => void
} | null>(null)

// Bind only workspace requests. Account and pairing requests always belong
// to the origin where the user signed in.
export function useWorkspace() {
  const { user, refresh, gateway } = useAuth()
  const remote = useContext(RemoteWorkspace)
  const id = remote?.server.id
  const revision = remote?.server.revision
  const client = useMemo(() => {
    if (!id || !revision) return api
    return createApi({ id, revision, onStale: () => void refresh(false).catch(() => {}) })
  }, [id, revision, refresh])
  const account = user?.id ?? 'local'
  return {
    api: client,
    accountKey: remote ? `${account}:${remote.server.id}:${remote.server.revision}` : account,
    can: gateway ? gatewayActions : directActions,
    remote,
  }
}
