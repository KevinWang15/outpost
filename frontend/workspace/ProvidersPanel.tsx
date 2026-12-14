// A machine's 3rd-party model providers for its sessions' coding tools: listed on the
// machine page, with Add, Edit and Remove. They are stored owner-only on the machine.
import { useId, useState, type FormEvent } from 'react'
import { ChevronDown, KeyRound, Pencil, Plus, Trash2 } from 'lucide-react'
import {
  providerApiLabels,
  providerApis,
  providerFormInput,
  providerProblem,
  providerSummary,
  type ProviderApi,
  type ProviderView,
} from '../../shared/providers'
import { useWorkspace } from './useWorkspace'
import { Confirm, Dialog } from '../ui/Dialog'
import { useShowError } from '../ui/error-context'
import type { useProviders } from './useProviders'

export function ProvidersPanel({ targetId, state }: { targetId: string; state: ReturnType<typeof useProviders> }) {
  const { api } = useWorkspace()
  const { providers, error, refresh } = state
  const [open, setOpen] = useState(false)
  const [editing, setEditing] = useState<ProviderView | 'new' | null>(null)
  const [removing, setRemoving] = useState<ProviderView | null>(null)
  const count = providers?.length ?? 0
  return (
    <section className="card software providers" aria-label="Providers">
      <div className="software-summary">
        <button className="software-toggle" aria-expanded={open} onClick={() => setOpen(!open)}>
          <KeyRound size={16} />
          <strong>Providers</strong>
          <span>
            {providers === null && !error
              ? 'Loading…'
              : count === 0
                ? 'None · sessions use tool defaults'
                : count === 1
                  ? '1 provider'
                  : `${count} providers`}
          </span>
          <ChevronDown size={15} className="chevron" />
        </button>
        <button
          className="icon-button"
          aria-label="Add provider"
          title="Add provider"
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
            A session set to a 3rd-party provider routes its model requests to that base URL with its API token. Tokens
            stay on this machine and are never sent back to clients.
          </p>
          {count > 0 && (
            <ul>
              {providers!.map(provider => (
                <li key={provider.id} className="provider-row">
                  <span className="proxy-name">
                    <strong>{provider.name}</strong>
                    <small>{providerSummary(provider)}</small>
                  </span>
                  <button
                    className="icon-button"
                    aria-label={`Edit ${provider.name}`}
                    title="Edit"
                    onClick={() => setEditing(provider)}
                  >
                    <Pencil size={15} />
                  </button>
                  <button
                    className="icon-button"
                    aria-label={`Remove ${provider.name}`}
                    title="Remove"
                    onClick={() => setRemoving(provider)}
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
        <ProviderDialog
          targetId={targetId}
          provider={editing === 'new' ? null : editing}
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
          description="Sessions can no longer choose it. A provider that a session uses cannot be removed."
          action="Remove provider"
          failure="Could not remove the provider"
          onClose={() => setRemoving(null)}
          onConfirm={async () => {
            await api(`/targets/${targetId}/providers/${removing.id}`, 'DELETE')
            refresh()
          }}
        />
      )}
    </section>
  )
}

function ProviderDialog({
  targetId,
  provider,
  onSaved,
  onClose,
}: {
  targetId: string
  provider: ProviderView | null
  onSaved: () => void
  onClose: () => void
}) {
  const { api } = useWorkspace()
  const showError = useShowError()
  const id = useId()
  const [apiProtocol, setApiProtocol] = useState<ProviderApi>(provider?.api ?? 'anthropic')
  const [busy, setBusy] = useState(false)
  const failure = provider ? 'Could not save the provider' : 'Could not add the provider'
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    const data = new FormData(event.currentTarget)
    const text = (name: string) => String(data.get(name) ?? '')
    const input = providerFormInput(
      {
        name: text('name'),
        api: apiProtocol,
        baseUrl: text('baseUrl'),
        apiKey: text('apiKey'),
        model: text('model'),
        skipTlsVerify: data.get('skipTlsVerify') === 'on',
      },
      provider !== null,
    )
    const problem = providerProblem(input, provider !== null)
    if (problem) return showError(failure, problem)
    setBusy(true)
    try {
      await api(`/targets/${targetId}/providers${provider ? `/${provider.id}` : ''}`, provider ? 'PUT' : 'POST', input)
      onSaved()
    } catch (problem) {
      setBusy(false)
      showError(failure, problem)
    }
  }
  return (
    <Dialog
      title={provider ? `Edit ${provider.name}` : 'Add a provider'}
      description="Stored owner-only on this machine. Choose it in any session to route its coding tool through this endpoint."
      busy={busy}
      onClose={onClose}
      footer={
        <>
          <button className="button" type="button" disabled={busy} onClick={onClose}>
            Cancel
          </button>
          <button className="button primary" form={`${id}-form`} disabled={busy}>
            {busy ? 'Saving…' : provider ? 'Save' : 'Add provider'}
          </button>
        </>
      }
    >
      <form id={`${id}-form`} className="form" onSubmit={event => void submit(event)}>
        <label className="field">
          <span className="label">Name</span>
          <input
            name="name"
            required
            maxLength={80}
            autoFocus
            defaultValue={provider?.name}
            placeholder="Corporate gateway"
          />
        </label>
        <label className="field">
          <span className="label">API protocol</span>
          <select name="api" value={apiProtocol} onChange={event => setApiProtocol(event.target.value as ProviderApi)}>
            {providerApis.map(value => (
              <option key={value} value={value}>
                {providerApiLabels[value]}
              </option>
            ))}
          </select>
          <small>
            Outpost does not convert protocols — match the endpoint’s native protocol (Claude: Anthropic; Codex: OpenAI
            Responses; Kimi, DeepSeek, Antigravity, Pi, omp and OpenCode support multiple).
          </small>
        </label>
        <label className="field">
          <span className="label">Base URL</span>
          <input
            name="baseUrl"
            required
            type="url"
            spellCheck={false}
            defaultValue={provider?.baseUrl}
            placeholder="https://gateway.example.com/v1"
          />
        </label>
        <label className="check">
          <input type="checkbox" name="skipTlsVerify" defaultChecked={provider?.skipTlsVerify ?? false} />
          Skip TLS certificate verification
        </label>
        <label className="field">
          <span className="label">API token</span>
          <input
            name="apiKey"
            type="password"
            required={provider === null}
            autoComplete="new-password"
            placeholder={provider?.hasApiKey ? 'Unchanged' : 'sk-…'}
          />
          {provider?.hasApiKey && <small>Leave blank to keep the stored token.</small>}
        </label>
        <label className="field">
          <span className="label">
            Default model <em>optional</em>
          </span>
          <input
            name="model"
            maxLength={200}
            spellCheck={false}
            defaultValue={provider?.model ?? ''}
            placeholder="e.g. claude-sonnet-4-6, gpt-5.4, qwen3-coder"
          />
          <small>Used when a session does not set its own model.</small>
        </label>
      </form>
    </Dialog>
  )
}
