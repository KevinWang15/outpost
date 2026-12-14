import { createContext, useContext } from 'react'
import type { GatewayServer } from '../../shared/auth'
import { direct, type WorkspaceClient } from '../api'
import { useAuth } from '../auth/useAuth'

export const RemoteWorkspace = createContext<{
  server: GatewayServer
  client: WorkspaceClient
  auditRequired: boolean
  switchServer: () => void
} | null>(null)

// Bind only workspace requests. Account and pairing requests always belong
// to the origin where the user signed in.
export function useWorkspace() {
  const { user } = useAuth()
  const remote = useContext(RemoteWorkspace)
  const client = remote?.client ?? direct
  const account = user?.id ?? 'local'
  return {
    client,
    api: client.api,
    accountKey: remote ? `${account}:${remote.server.id}:${remote.server.revision}` : account,
    remote,
  }
}
