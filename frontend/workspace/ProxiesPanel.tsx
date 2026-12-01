// A machine's proxies for its sessions' coding tools: listed on the machine page, with
// Add, Edit, Test and Remove. They are stored on the machine itself.
import { useId, useState, type FormEvent } from 'react'
import { ChevronDown, Globe, Pencil, Plug, Plus, Trash2 } from 'lucide-react'
import {
  defaultNoProxy,
  proxyProblem,
  proxyTypeLabels,
  proxyTypes,
  type ProxyInput,
  type ProxyTestResult,
  type ProxyType,
  type ProxyView,
} from '../../shared/proxies'
import { api } from '../api'
import { Confirm, Dialog } from '../ui/Dialog'
import { useShowError } from '../ui/error-context'
import { useToast } from '../ui/toast-context'
import type { useProxies } from './useProxies'

/** The port each type usually listens on. */
const defaultPorts: Record<ProxyType, number> = { http: 3128, socks5: 1080 }

const address = (proxy: ProxyView) =>
  `${proxy.type === 'socks5' ? 'socks5' : proxy.tls ? 'https' : 'http'}://${proxy.host}:${proxy.port}`

export function ProxiesPanel({ targetId, state }: { targetId: string; state: ReturnType<typeof useProxies> }) {
  const { proxies, error, refresh } = state
  const showError = useShowError()
  const toast = useToast()
  const [open, setOpen] = useState(false)
  const [editing, setEditing] = useState<ProxyView | 'new' | null>(null)
  const [removing, setRemoving] = useState<ProxyView | null>(null)
  const [testing, setTesting] = useState<string | null>(null)
  const count = proxies?.length ?? 0
  async function test(proxy: ProxyView) {
    setTesting(proxy.id)
    try {
      const result = await api<ProxyTestResult>(`/targets/${targetId}/proxies/${proxy.id}/test`, 'POST')
      const host = new URL(result.url).hostname
      toast(
        result.direct
          ? `Reached ${host} directly in ${result.milliseconds} ms: it is in ${proxy.name}’s No proxy list`
          : `Reached ${host} through ${proxy.name} in ${result.milliseconds} ms`,
      )
    } catch (problem) {
      showError('Could not reach the network through the proxy', problem)
    } finally {
      setTesting(null)
    }
  }
  return (
    <section className="card software proxies" aria-label="Proxies">
      <div className="software-summary">
        <button className="software-toggle" aria-expanded={open} onClick={() => setOpen(!open)}>
          <Globe size={16} />
          <strong>Proxies</strong>
          <span>
            {proxies === null && !error
              ? 'Loading…'
              : count === 0
                ? 'None · sessions connect directly'
                : count === 1
                  ? '1 proxy'
                  : `${count} proxies`}
          </span>
          <ChevronDown size={15} className="chevron" />
        </button>
        <button
          className="icon-button"
          aria-label="Add proxy"
          title="Add proxy"
          onClick={() => {
            setOpen(true)
            setEditing('new')
          }}
        >
          <Plus size={15} />
        </button>
      </div>
      {open && (
        <div className="software-details">
          {error && (
            <p className="error" role="alert">
              {error}
            </p>
          )}
          <p className="hint">
            A session set to a proxy reaches the network through it: its coding tool gets HTTP_PROXY and HTTPS_PROXY for
            a CONNECT proxy that Outpost opens for that session alone. Its own TLS goes end to end, and the connection
            to this machine is unchanged.
          </p>
          {count > 0 && (
            <ul>
              {proxies!.map(proxy => (
                <li key={proxy.id} className="proxy-row">
                  <span className="proxy-name">
                    <strong>{proxy.name}</strong>
                    <small>
                      {address(proxy)}
                      {proxy.username ? ` · signs in as ${proxy.username}` : ''}
                      {proxy.skipTlsVerify ? ' · certificate not checked' : ''}
                    </small>
                  </span>
                  <button
                    className="button small"
                    disabled={testing !== null}
                    onClick={() => void test(proxy)}
                    title="Fetch a test page through the proxy, as a session’s coding tool would"
                  >
                    <Plug size={14} /> {testing === proxy.id ? 'Testing…' : 'Test'}
                  </button>
                  <button
                    className="icon-button"
                    aria-label={`Edit ${proxy.name}`}
                    title="Edit"
                    onClick={() => setEditing(proxy)}
                  >
                    <Pencil size={15} />
                  </button>
                  <button
                    className="icon-button"
                    aria-label={`Remove ${proxy.name}`}
                    title="Remove"
                    onClick={() => setRemoving(proxy)}
                  >
                    <Trash2 size={15} />
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
      {editing && (
        <ProxyDialog
          targetId={targetId}
          proxy={editing === 'new' ? null : editing}
          onSaved={() => {
            setEditing(null)
            refresh()
          }}
          onClose={() => setEditing(null)}
        />
      )}
      {removing && (
        <Confirm
          title={`Remove ${removing.name}?`}
          description="Sessions can no longer choose it. A proxy that a session uses cannot be removed."
          action="Remove proxy"
          failure="Could not remove the proxy"
          onClose={() => setRemoving(null)}
          onConfirm={async () => {
            await api(`/targets/${targetId}/proxies/${removing.id}`, 'DELETE')
            refresh()
          }}
        />
      )}
    </section>
  )
}

function ProxyDialog({
  targetId,
  proxy,
  onSaved,
  onClose,
}: {
  targetId: string
  proxy: ProxyView | null
  onSaved: () => void
  onClose: () => void
}) {
  const showError = useShowError()
  const id = useId()
  const [type, setType] = useState<ProxyType>(proxy?.type ?? 'http')
  const [tls, setTls] = useState(proxy?.tls ?? false)
  const [port, setPort] = useState(String(proxy?.port ?? defaultPorts.http))
  const [busy, setBusy] = useState(false)
  const [clearPassword, setClearPassword] = useState(false)
  const failure = proxy ? 'Could not save the proxy' : 'Could not add the proxy'
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const data = new FormData(event.currentTarget)
    const text = (name: string) => String(data.get(name) ?? '').trim()
    const username = text('username') || null
    // An empty field keeps a stored password (undefined), and a new proxy has none.
    const typed = String(data.get('password') ?? '') || (proxy ? undefined : null)
    const password = clearPassword || username === null ? null : typed
    const input: ProxyInput = {
      name: text('name'),
      type,
      host: text('host'),
      port: Number(port),
      username,
      ...(password === undefined ? {} : { password }),
      tls: type === 'http' && tls,
      skipTlsVerify: type === 'http' && tls && data.get('skipTlsVerify') === 'on',
      noProxy: text('noProxy')
        .split(/[\s,]+/)
        .filter(Boolean),
    }
    const problem = proxyProblem(input)
    if (problem) return showError(failure, problem)
    setBusy(true)
    try {
      await api(`/targets/${targetId}/proxies${proxy ? `/${proxy.id}` : ''}`, proxy ? 'PUT' : 'POST', input)
      onSaved()
    } catch (problem) {
      setBusy(false)
      showError(failure, problem)
    }
  }
  return (
    <Dialog
      title={proxy ? `Edit ${proxy.name}` : 'Add a proxy'}
      description="Stored on this machine. Sessions you set to it reach the network through it."
      busy={busy}
      onClose={onClose}
      footer={
        <>
          <button className="button" type="button" disabled={busy} onClick={onClose}>
            Cancel
          </button>
          <button className="button primary" form={`${id}-form`} disabled={busy}>
            {busy ? 'Saving…' : proxy ? 'Save' : 'Add proxy'}
          </button>
        </>
      }
    >
      <form id={`${id}-form`} className="form" onSubmit={event => void submit(event)}>
        <label className="field">
          <span className="label">Name</span>
          <input name="name" required maxLength={80} autoFocus defaultValue={proxy?.name} placeholder="Office proxy" />
        </label>
        <fieldset className="field">
          <legend className="label">Type</legend>
          <div className="toggle-group">
            {proxyTypes.map(value => (
              <label key={value} className="toggle">
                <input
                  type="radio"
                  name="type"
                  checked={type === value}
                  onChange={() => {
                    // A port left at the other type's usual one follows the type.
                    if (port === String(defaultPorts[type])) setPort(String(defaultPorts[value]))
                    setType(value)
                  }}
                />
                {proxyTypeLabels[value]}
              </label>
            ))}
          </div>
        </fieldset>
        <div className="form-row">
          <label className="field grow">
            <span className="label">Host</span>
            <input name="host" required spellCheck={false} defaultValue={proxy?.host} placeholder="proxy.example.com" />
          </label>
          <label className="field port">
            <span className="label">Port</span>
            <input
              name="port"
              required
              type="number"
              min={1}
              max={65535}
              value={port}
              onChange={event => setPort(event.target.value)}
            />
          </label>
        </div>
        <div className="field-pair">
          <label className="field">
            <span className="label">
              Username <em>optional</em>
            </span>
            <input name="username" autoComplete="off" spellCheck={false} defaultValue={proxy?.username ?? ''} />
          </label>
          <label className="field">
            <span className="label">Password</span>
            <input
              name="password"
              type="password"
              autoComplete="new-password"
              disabled={clearPassword}
              placeholder={proxy?.hasPassword ? 'Unchanged' : ''}
            />
          </label>
        </div>
        {proxy?.hasPassword && (
          <label className="check">
            <input type="checkbox" checked={clearPassword} onChange={event => setClearPassword(event.target.checked)} />
            Remove the stored password
          </label>
        )}
        {type === 'http' && (
          <>
            <label className="check">
              <input type="checkbox" checked={tls} onChange={event => setTls(event.target.checked)} />
              Reach the proxy over TLS (an https:// proxy)
            </label>
            {tls && (
              <label className="check">
                <input type="checkbox" name="skipTlsVerify" defaultChecked={proxy?.skipTlsVerify ?? false} />
                Skip verifying the proxy’s certificate
              </label>
            )}
          </>
        )}
        <label className="field">
          <span className="label">No proxy for</span>
          <input
            name="noProxy"
            spellCheck={false}
            defaultValue={(proxy?.noProxy ?? defaultNoProxy).join(', ')}
            placeholder="localhost, .internal.example.com, 10.0.0.0/8"
          />
          <small>Hosts, domains and IPv4 ranges the session reaches directly, separated by commas.</small>
        </label>
      </form>
    </Dialog>
  )
}
