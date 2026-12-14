import { useEffect, useState, type FormEvent } from 'react'
import { ArrowRight, CheckCircle2, Link2, Monitor } from 'lucide-react'
import { api } from '../api'
import { useAuth } from '../auth/useAuth'
import { GatewayPage, Notice } from './GatewayPage'

interface Preview {
  reviewId: string
  address: string
  email: string
  notice: string | null
}
const labels = {
  connecting: 'Connecting…',
  connected: 'Connected to Gateway',
  reconnecting: 'Reconnecting…',
  outdated: 'Update this Outpost server',
  revoked: 'Server access revoked',
}
type Connection =
  | { state: 'disconnected' }
  | { state: keyof typeof labels; terminal?: boolean; address: string; email: string; name: string }

export default function GatewayConnect() {
  const { user } = useAuth()
  const workspace = <strong>{window.location.host}</strong>
  const [connection, setConnection] = useState<Connection>()
  const [token, setToken] = useState('')
  const [name, setName] = useState('')
  const [terminal, setTerminal] = useState(false)
  const [preview, setPreview] = useState<Preview>()
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  useEffect(() => {
    if (busy || connection?.state === 'disconnected') return
    const controller = new AbortController()
    let timer: number
    async function load() {
      try {
        const status = await api<Connection>('/gateway/connection', 'GET', undefined, controller.signal)
        if (controller.signal.aborted) return
        setError('')
        setConnection(status)
        if (status.state === 'connecting' || status.state === 'reconnecting' || status.state === 'connected') {
          timer = window.setTimeout(() => void load(), status.state === 'connected' ? 5000 : 1000)
        }
      } catch (err) {
        if (!controller.signal.aborted) setError((err as Error).message)
      }
    }
    void load()
    return () => {
      controller.abort()
      window.clearTimeout(timer)
    }
  }, [busy, connection?.state])

  async function submit(event: FormEvent) {
    event.preventDefault()
    if (!connection || busy) return
    setBusy(true)
    setError('')
    try {
      if (connection.state !== 'disconnected') {
        await api('/gateway/connection', 'DELETE')
        setConnection({ state: 'disconnected' })
      } else if (!preview) {
        setTerminal(false)
        setPreview(await api<Preview>('/gateway/preview', 'POST', { token }))
        setToken('')
      } else {
        await api('/gateway/connection', 'POST', {
          reviewId: preview.reviewId,
          name,
          ...(terminal && { terminal: true }),
        })
        setPreview(undefined)
        setName('')
        setConnection(undefined)
      }
    } catch (err) {
      setPreview(undefined)
      setError((err as Error).message)
    } finally {
      setBusy(false)
    }
  }
  return (
    <GatewayPage>
      <form className="form" onSubmit={e => void submit(e)}>
        {!connection ? (
          <p role="status">Checking connection…</p>
        ) : connection.state !== 'disconnected' ? (
          <>
            {connection.state === 'connected' ? <CheckCircle2 size={28} /> : <Monitor size={28} />}
            <h1>{labels[connection.state]}</h1>
            <p>
              <strong>{connection.name}</strong> · {connection.address}
            </p>
            <p>Gateway account · {connection.email}</p>
            {connection.terminal && <p>Remote terminal access allowed</p>}
            {connection.state === 'connected' && (
              <p>Return to the Gateway and open this server to view your machines, sessions and history.</p>
            )}
            <p>
              Disconnecting stops remote access and clears the connection on this server. Remove the server on the
              Gateway to revoke its credential.
            </p>
            <button className="button" disabled={busy}>
              Disconnect
            </button>
          </>
        ) : preview ? (
          <>
            <Monitor size={28} />
            <h1>Review remote access</h1>
            <p>
              Connect your workspace on {workspace} to <strong>{preview.address}</strong>.
              {user && (
                <>
                  {' '}
                  Signed in as <strong>{user.email}</strong>.
                </>
              )}
            </p>
            <p>
              The Gateway account <strong>{preview.email}</strong> will be able to view machines and session summaries,
              including project paths, and search all indexed conversations in this workspace, including tool output.
              Continue only if you recognize this account and Gateway.
            </p>
            <label className="gateway-terminal-opt">
              <input type="checkbox" checked={terminal} onChange={event => setTerminal(event.target.checked)} />
              <span>
                Allow remote terminal access
                <br />
                <small>This account can see and type into running terminals with your permissions.</small>
              </span>
            </label>
            <Notice notice={preview.notice} terminal={terminal} />
            <label className="field">
              <span className="label">Server name</span>
              <input
                required
                maxLength={80}
                autoFocus
                placeholder="Work server"
                value={name}
                onChange={e => setName(e.target.value)}
              />
            </label>
            <div className="page-actions">
              <button
                className="button"
                type="button"
                disabled={busy}
                onClick={() => {
                  setPreview(undefined)
                  setToken('')
                  setError('')
                }}
              >
                Cancel
              </button>
              <button className="button primary" disabled={busy || !name.trim()}>
                Connect server
              </button>
            </div>
          </>
        ) : (
          <>
            <Link2 size={28} />
            <h1>Connect this server to a Gateway</h1>
            <p>You’re connecting your workspace on {workspace}.</p>
            <p>
              Select <strong>Generate pairing token</strong> on your Gateway and paste the token here. Only use a token
              you generated yourself.
            </p>
            <label className="field">
              <span className="label">Pairing token</span>
              <input
                type="password"
                required
                autoFocus
                maxLength={512}
                disabled={busy}
                autoComplete="off"
                value={token}
                onChange={e => setToken(e.target.value)}
                placeholder="Paste your one-time token"
              />
            </label>
            <button className="button primary" disabled={busy || !token.trim()}>
              Review connection <ArrowRight size={16} />
            </button>
          </>
        )}
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
      </form>
    </GatewayPage>
  )
}
