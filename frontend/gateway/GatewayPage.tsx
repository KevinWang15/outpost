import type { ReactNode } from 'react'
import { ShieldCheck } from 'lucide-react'
import { pagePaths } from '../../shared/pages'
import { useAuth } from '../auth/useAuth'
import '../styles/gateway.scss'

export function GatewayPage({ children }: { children: ReactNode }) {
  const { user, signOut, gateway } = useAuth()
  return (
    <main className="auth-main gateway">
      <div className="card">
        <header className="card-header">
          <img src="/outpost.svg" alt="" width="30" height="30" />
          <div>
            <strong>{gateway ? 'Outpost Gateway' : 'Outpost'}</strong>
            <p className="hint">{user?.email ?? window.location.host}</p>
          </div>
          {gateway ? (
            <button className="button" onClick={() => void signOut()}>
              Sign out
            </button>
          ) : (
            <a className="button" href={pagePaths.workspace}>
              Workspace
            </a>
          )}
        </header>
        {children}
      </div>
    </main>
  )
}

export function Notice({ notice, terminal = false }: { notice: string | null; terminal?: boolean }) {
  return (
    <div className="gateway-policy">
      <strong className="card-tools">
        <ShieldCheck size={17} /> {notice === null ? 'Auditing off' : 'Auditing required'}
      </strong>
      <p>This Gateway can see machine names, session summaries, searches and results.</p>
      {terminal && <p>Remote terminal access gives the Gateway visibility into your screen and input.</p>}
      {notice === null ? (
        <p>The Gateway does not keep an audit log of this access.</p>
      ) : (
        <>
          <p>
            The audit log records your acknowledgement, account, access times, operations and result counts. It excludes
            search queries and results from History Search.
          </p>
          {terminal && (
            <p>
              While connected, the Gateway records the restored screen and all terminal output, including any visible
              secrets. It records input timing and size. Hidden keystrokes are excluded.
            </p>
          )}
          <p>{notice}</p>
        </>
      )}
    </div>
  )
}
