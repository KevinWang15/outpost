import { useEffect, useState } from 'react'
import { CheckCircle2, LoaderCircle, ShieldCheck } from 'lucide-react'
import { validDesktopProof } from '../../shared/desktopAuth'
import { acknowledgeServer, api } from '../api'
import { Notice } from '../gateway/GatewayPage'
import { useAuth } from '../auth/useAuth'
import { useShowError } from '../ui/error-context'

type Props = {
  requestId: string
  location?: Pick<Location, 'origin' | 'assign'>
}

export default function DesktopAuthorizePage({ requestId, location = window.location }: Props) {
  const { user, signOut, gateway } = useAuth()
  const [ready, setReady] = useState(false)
  const [expectedAccount, setExpectedAccount] = useState<string | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const showError = useShowError()
  const [result, setResult] = useState<{ callback: string; allowed: boolean } | null>(null)
  const requestValid = validDesktopProof(requestId)
  const mismatch = expectedAccount !== null && expectedAccount !== (user?.id ?? 'local')
  const problem = requestValid
    ? error || (mismatch ? 'Sign in with the same account as the website that opened the app.' : '')
    : 'Start sign-in from the Outpost app to connect this server.'
  useEffect(() => {
    const controller = new AbortController()
    if (!requestValid) return
    void api<{ accountId: string | null }>(`/desktop/authorizations/${requestId}`, 'GET', undefined, controller.signal)
      .then(result => {
        if (!controller.signal.aborted) {
          setExpectedAccount(result.accountId)
          setReady(true)
        }
      })
      .catch(problem => {
        if (!controller.signal.aborted) setError(problem.message)
      })
    return () => controller.abort()
  }, [requestId, requestValid])
  async function decide(allow: boolean) {
    setBusy(true)
    try {
      if (allow && gateway) {
        for (const server of gateway.servers) {
          if (!server.acknowledged) await acknowledgeServer(server)
        }
      }
      const { callback } = await api<{ callback: string }>(`/desktop/authorizations/${requestId}`, 'POST', {
        allow,
        accountId: user?.id ?? 'local',
      })
      setResult({ callback, allowed: allow })
      location.assign(callback)
    } catch (problem) {
      showError(allow ? 'Could not connect the Outpost app' : 'Could not cancel the sign-in', problem)
    } finally {
      setBusy(false)
    }
  }
  return (
    <main className="desktop-authorization">
      <div className="auth-card">
        <header>
          <img src="/outpost.svg" alt="Outpost" width="54" height="54" />
          <h1>
            {result ? (result.allowed ? 'App access approved.' : 'Sign-in cancelled.') : 'Connect the Outpost app?'}
          </h1>
        </header>
        {result ? (
          <>
            <p>
              <CheckCircle2 size={18} />{' '}
              {result.allowed ? 'Return to the app to browse and open your sessions.' : 'No app access was granted.'}
            </p>
            <a className="button" href={result.callback}>
              Return to Outpost
            </a>
            <p className="hint">You can close this browser tab.</p>
          </>
        ) : (
          <>
            <div className="authorization-server">
              <p>
                <strong>{location.origin}</strong>
              </p>
              <p>
                {user ? (
                  <>
                    Signed in as{' '}
                    <strong>
                      {user.name} ({user.email})
                    </strong>
                    .
                  </>
                ) : (
                  'Local server'
                )}
              </p>
            </div>
            <p>
              For 30 days, the app can use your permissions{' '}
              {gateway ? 'on all servers paired with your account' : 'on this server'}. It can run commands, manage
              sessions and files, and change providers, proxies and history settings. You can sign out in the app at any
              time.
            </p>
            {gateway && (
              <>
                {gateway.servers.length > 0 && (
                  <p>
                    <strong>{gateway.servers.map(s => s.name).join(' · ')}</strong>
                  </p>
                )}
                <Notice notice={gateway.notice} />
              </>
            )}
            <p className="authorization-reminder">
              <ShieldCheck size={18} /> Only approve this if you started sign-in in the Outpost app.
            </p>
            {user && (
              <button
                className="button"
                disabled={busy}
                onClick={() => void signOut().catch(error => showError('Could not sign out', error))}
              >
                Use another account
              </button>
            )}
            {ready && (
              <div className="authorization-actions">
                <button className="button" disabled={busy} onClick={() => void decide(false)}>
                  Cancel
                </button>
                <button className="button primary" disabled={busy || mismatch} onClick={() => void decide(true)}>
                  {busy ? <LoaderCircle className="spin" size={15} /> : null} Connect app
                </button>
              </div>
            )}
            {!ready && !problem && <p role="status">Loading sign-in request…</p>}
          </>
        )}
        {problem && (
          <p role="alert" className="error">
            {problem}
          </p>
        )}
      </div>
    </main>
  )
}
