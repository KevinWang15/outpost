import { useEffect, useState } from 'react'
import { quote } from '../../shared/shell'
import { useWorkspace } from './useWorkspace'
import { CopyField } from '../ui/CopyField'
import { useShowError } from '../ui/error-context'

const psQuote = (value: string) => "'" + value.replaceAll("'", "''") + "'"

type Enrollment = { code: string; expiresAt: string; origin: string }

export default function MachineInstall({ id, onReady }: { id: string; onReady: (ready: boolean) => void }) {
  const { api } = useWorkspace()
  const [setup, setSetup] = useState<Enrollment | null>(null)
  const [enrolled, setEnrolled] = useState(false)
  const [connected, setConnected] = useState(false)
  const [platform, setPlatform] = useState<'unix' | 'windows'>('unix')
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState('')
  const showError = useShowError()
  const path = '/targets/' + encodeURIComponent(id) + '/enrollment'
  useEffect(() => {
    const controller = new AbortController()
    async function check() {
      try {
        const result = await api<{ enrolled: boolean; connected: boolean }>(path, 'GET', undefined, controller.signal)
        if (!controller.signal.aborted) {
          setEnrolled(result.enrolled)
          setConnected(result.connected)
          onReady(result.connected)
          if (result.connected && setup) setSetup(null)
        }
      } catch (problem) {
        if (!controller.signal.aborted) setError((problem as Error).message)
      }
    }
    void check()
    const poll = setInterval(
      () => {
        if (document.visibilityState === 'visible') void check()
      },
      connected ? 15_000 : 2500,
    )
    return () => {
      controller.abort()
      if (poll) clearInterval(poll)
    }
  }, [api, path, setup, connected, onReady])
  useEffect(() => {
    if (!setup) return
    const timer = setTimeout(
      () => {
        setSetup(null)
        setError('The command expired. Generate a new one to enroll this machine.')
      },
      Math.max(0, Date.parse(setup.expiresAt) - Date.now()),
    )
    return () => clearTimeout(timer)
  }, [setup])

  async function generate() {
    setBusy(true)
    setError('')
    try {
      setSetup(await api<Enrollment>(path, 'POST'))
    } catch (problem) {
      showError('Could not create the install command', problem)
    } finally {
      setBusy(false)
    }
  }
  if (connected) return null
  return (
    <section className="card machine-install" aria-label="Machine installation">
      <h2>{enrolled ? 'Waiting for the machine' : 'Run setup on the machine'}</h2>
      {enrolled ? (
        <p>
          The machine is enrolled. To reconnect, run the setup command again under the account that owns its sessions.
        </p>
      ) : (
        <p>
          Open a shell as the user who will run the coding agents. Setup installs the machine service and connects it to
          this Outpost server.
        </p>
      )}
      <label>
        Machine operating system{' '}
        <select value={platform} onChange={event => setPlatform(event.target.value === 'windows' ? 'windows' : 'unix')}>
          <option value="unix">Linux or WSL</option>
          <option value="windows">Windows · PowerShell</option>
        </select>
      </label>{' '}
      <button type="button" className="button" disabled={busy} onClick={() => void generate()}>
        {busy ? 'Preparing…' : setup ? 'Generate new command' : 'Get install command'}
      </button>
      {error && (
        <p className="error" role="alert">
          {error}
        </p>
      )}
      {setup && (
        <>
          <p>
            This private command expires in five minutes.{' '}
            {platform === 'windows'
              ? 'Run it in Windows PowerShell. The service reconnects each time you sign in.'
              : 'Run it in your Linux shell. Setup configures the account’s systemd service or crontab when available.'}
          </p>
          <CopyField
            label="Install command"
            value={
              platform === 'windows'
                ? '& ([ScriptBlock]::Create((Invoke-RestMethod -MaximumRedirection 0 -Uri ' +
                  psQuote(setup.origin + '/api/install/machine.ps1') +
                  '))) ' +
                  [setup.origin, id, setup.code].map(psQuote).join(' ')
                : 'curl -fsS ' +
                  quote(setup.origin + '/api/install/machine.sh') +
                  ' | OUTPOST_ENROLLMENT=' +
                  quote(setup.code) +
                  ' sh -s -- ' +
                  quote(setup.origin) +
                  ' ' +
                  quote(id)
            }
          />
        </>
      )}
    </section>
  )
}
