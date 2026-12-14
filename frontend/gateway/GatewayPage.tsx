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
              Back to machines
            </a>
          )}
        </header>
        {children}
      </div>
    </main>
  )
}

export function Notice({ notice }: { notice: string | null }) {
  return (
    <div className="gateway-policy">
      <strong className="card-tools">
        <ShieldCheck size={17} /> {notice === null ? 'Auditing off' : 'Auditing required'}
      </strong>
      <p>
        This Gateway can see all remote traffic, including terminal input and output, settings, files, Chat, searches
        and results.
      </p>
      {notice === null ? (
        <p>The Gateway does not keep an audit log of this access.</p>
      ) : (
        <>
          <p>
            The audit log records your acknowledgement, account, server name, access times, operations and available
            size information. It excludes Chat messages, file contents, and History Search queries and results.
          </p>
          <p>
            While connected, the Gateway records the restored screen and all terminal output, including any visible
            secrets. It records input timing and size. Hidden keystrokes are excluded.
          </p>
          <p>{notice}</p>
        </>
      )}
    </div>
  )
}
