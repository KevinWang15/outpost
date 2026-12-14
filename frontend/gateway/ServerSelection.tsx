import { useEffect, useMemo, useState, useTransition, type ReactNode } from 'react'
import { ArrowLeft, Monitor, Plus, ShieldCheck, Trash2 } from 'lucide-react'
import type { GatewayAccess, GatewayServer } from '../../shared/auth'
import { pagePaths } from '../../shared/pages'
import { api, ApiError, createClient } from '../api'
import { useAuth } from '../auth/useAuth'
import { replaceUrl } from '../router'
import { CopyField } from '../ui/CopyField'
import { clearWorkspaceCache } from '../workspace/cache'
import { RemoteWorkspace } from '../workspace/useWorkspace'
import { Confirm } from '../ui/Dialog'
import { useShowError } from '../ui/error-context'
import { GatewayPage, Notice } from './GatewayPage'
import { acknowledgeServer } from '../api'

function Pair({ access }: { access: GatewayAccess }) {
  const { refresh } = useAuth()
  const [token, setToken] = useState('')
  const [busy, run] = useTransition()
  const showError = useShowError()
  useEffect(() => {
    if (!token && !access.servers.length) return
    const expires = token
      ? window.setTimeout(() => {
          setToken('')
          showError('Pairing token expired', new Error('Generate a new token to continue.'))
        }, 300000)
      : undefined
    const timer = window.setInterval(
      () => {
        if (!document.hidden) void refresh(false).catch(() => {})
      },
      token ? 2500 : 5000,
    )
    return () => {
      window.clearTimeout(expires)
      window.clearInterval(timer)
    }
  }, [token, refresh, showError, access.servers.length])
  function generate() {
    run(async () => {
      try {
        const next = await api<{ token: string }>('/gateway/token', 'POST')
        setToken(next.token)
      } catch (err) {
        showError('Could not generate pairing token', err)
      }
    })
  }
  return (
    <>
      {!token && access.servers.length === 0 && (
        <>
          <p>Generate a token here, then paste it into the Outpost server you want to connect.</p>
          <Notice notice={access.notice} />
        </>
      )}
      {token && (
        <>
          <h2>Copy your pairing token</h2>
          <p>This token works once and expires in five minutes. Keep it private.</p>
          <CopyField secret value={token} label="Pairing token" key={token} />
          <ol className="form">
            <li>Open the Outpost server you want to connect. Sign in if prompted.</li>
            <li>
              In <strong>Connection preferences</strong>, choose <strong>Gateway connection</strong> or go to{' '}
              <code>{pagePaths.gatewayConnect}</code> on that server.
            </li>
            <li>
              Paste the token, select <strong>Review connection</strong>, then name and connect the server.
            </li>
          </ol>
          <p className="hint" role="status">
            Waiting for confirmation on your Outpost server…
          </p>
        </>
      )}
      <button className={token ? 'button' : 'button primary'} disabled={busy} onClick={generate}>
        <Plus size={16} />
        {token ? 'Generate a new token' : 'Generate pairing token'}
      </button>
    </>
  )
}

function Servers({ access, open }: { access: GatewayAccess; open: (id: string) => void }) {
  const { refresh } = useAuth()
  const [removing, setRemoving] = useState<GatewayServer>()
  return (
    <section className="form">
      <Monitor size={26} />
      <h1>{access.servers.length ? 'Your servers' : 'Connect your first server'}</h1>
      {access.servers.map(server => (
        <div key={server.id} className="card-tools">
          <div>
            <strong>{server.name}</strong>
            <p className="hint">{server.online ? 'Online' : 'Offline'}</p>
          </div>
          <button className="button small" onClick={() => open(server.id)}>
            Open
          </button>
          <button className="icon-button" aria-label={'Remove ' + server.name} onClick={() => setRemoving(server)}>
            <Trash2 size={16} />
          </button>
        </div>
      ))}
      {removing && (
        <Confirm
          title={`Remove ${removing.name}?`}
          description="Remote access will end. Pair this server again to reconnect."
          action="Remove server"
          failure="Could not remove server"
          onClose={() => setRemoving(undefined)}
          onConfirm={async () => {
            await api('/gateway/servers/' + removing.id, 'DELETE')
            await refresh()
          }}
        />
      )}
      <Pair access={access} key={access.servers.map(s => s.id).join(',')} />
    </section>
  )
}

export default function ServerSelection({ access, children }: { access: GatewayAccess; children: ReactNode }) {
  const { refresh } = useAuth()
  const [busy, run] = useTransition()
  const showError = useShowError()
  // Each tab (including a new terminal window) owns its selection. Always
  // obtain the current revision and acknowledgement from the signed-in session.
  const selection = 'outpost.gateway.server'
  const [id, setId] = useState(
    () => new URLSearchParams(window.location.search).get('server') ?? sessionStorage.getItem(selection) ?? '',
  )
  const server = access.servers.find(s => s.id === id)
  // Native machine and review links select this tab, even if a previous
  // workspace was open. Leave the rest of the URL to the normal router.
  useEffect(() => {
    const url = new URL(window.location.href)
    if (!url.searchParams.has('server')) return
    if (server) sessionStorage.setItem(selection, server.id)
    else sessionStorage.removeItem(selection)
    url.searchParams.delete('server')
    replaceUrl(url.href)
  }, [server])
  const revision = server?.revision
  const client = useMemo(() => {
    if (!revision) return
    return createClient({ id, revision, onStale: () => void refresh(false).catch(() => {}) })
  }, [id, revision, refresh])
  function select(next: string) {
    if (next) sessionStorage.setItem(selection, next)
    else {
      sessionStorage.removeItem(selection)
      replaceUrl(pagePaths.workspace)
    }
    setId(next)
  }
  function acknowledge(selected: GatewayServer) {
    run(async () => {
      try {
        await acknowledgeServer(selected)
        await refresh()
      } catch (error) {
        if (error instanceof ApiError && error.status === 409) await refresh(false).catch(() => {})
        showError('Could not open server', error)
      }
    })
  }
  useEffect(() => clearWorkspaceCache, [id, server?.revision, server?.acknowledged])
  if (server?.acknowledged && client) {
    return (
      <RemoteWorkspace.Provider
        key={server.id + server.revision}
        value={{ server, client, auditRequired: access.notice !== null, switchServer: () => select('') }}
      >
        {children}
      </RemoteWorkspace.Provider>
    )
  }
  return (
    <GatewayPage>
      {server ? (
        <section className="form">
          <ShieldCheck size={28} />
          <h1>Remote access</h1>
          <p>
            Open the full workspace on <strong>{server.name}</strong> through <strong>{window.location.host}</strong>.
          </p>
          <Notice notice={access.notice} />
          <p>You can sign out and keep using your Outpost server directly.</p>
          <div className="page-actions">
            <button className="button" onClick={() => select('')} disabled={busy}>
              <ArrowLeft size={14} /> Servers
            </button>
            <button className="button primary" disabled={busy} onClick={() => acknowledge(server)}>
              I understand, continue
            </button>
          </div>
        </section>
      ) : (
        <Servers access={access} open={select} />
      )}
    </GatewayPage>
  )
}
