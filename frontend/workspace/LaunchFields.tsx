import { useState } from 'react'
import { ChevronRight, Plus, Trash2 } from 'lucide-react'
import { appliesIn, harnessLabel, supportsTerminal, type HarnessId } from '../../shared/harnesses'
import { envRow, type LaunchDraft } from '../../shared/sessionSettings'
import type { ErrorField } from '../../shared/errors'
import {
  providerApiLabels,
  providerCompatibilityWarning,
  providerSupportsTool,
  toolProviderHint,
  type ProviderChoice,
} from '../../shared/providers'
import { FieldMessage } from '../ui/FieldMessage'

const where = (drivers: readonly string[]) =>
  drivers.length === 2 ? 'in terminals and in chat' : `in ${drivers[0]} only`

const serversExample = `{
  "docs": { "type": "http", "url": "https://example.com/mcp" },
  "db": { "command": "npx", "args": ["-y", "my-db-mcp"], "env": { "DB_URL": "…" } }
}`

/** What a session's coding tool starts with: instructions in view, the
 * technical settings in a disclosure. */
export default function LaunchFields({
  tool,
  value,
  onChange,
  proxies,
  providers,
  errorFor = () => undefined,
}: {
  tool: HarnessId | undefined
  value: LaunchDraft
  onChange: (value: LaunchDraft) => void
  /** The machine's proxies for the Proxy field, or null while they load. */
  proxies?: readonly { id: string; name: string }[] | null
  /** The machine's 3rd-party providers for the Provider field, or null while they load. */
  providers?: readonly ProviderChoice[] | null
  /** What an error said about one of these fields, until it is edited. */
  errorFor?: (field: ErrorField) => string | undefined
}) {
  const label = tool ? harnessLabel(tool) : 'the coding tool'
  const set = (change: Partial<LaunchDraft>) => onChange({ ...value, ...change })
  const invalid = (field: ErrorField) => (errorFor(field) ? true : undefined)
  const instructions = tool ? appliesIn(tool, 'instructions') : ['terminal', 'chat']
  const servers = tool ? appliesIn(tool, 'servers') : ['terminal', 'chat']
  const terminal = !tool || supportsTerminal(tool)
  // Open when something in it is set; the user's toggling stands after that.
  const [open] = useState(
    () => [value.model, value.mode, value.servers, value.args].some(item => item.trim()) || value.env.length > 0,
  )
  return (
    <>
      <label className="field" data-error-field="instructions">
        <span className="label">Instructions</span>
        <textarea
          name="instructions"
          rows={3}
          maxLength={32000}
          value={value.instructions}
          onChange={event => set({ instructions: event.target.value })}
          placeholder="Optional. A role or rules for this session, e.g. “You review pull requests. Be concise.”"
          aria-invalid={invalid('instructions')}
        />
        <FieldMessage text={errorFor('instructions')} />
        <small>
          {instructions.length
            ? `Added to ${label}’s own instructions, ${where(instructions)}.`
            : `${label} does not accept session instructions yet.`}
        </small>
      </label>
      <details className="disclosure" open={open}>
        <summary>
          <ChevronRight size={14} />
          Model, MCP servers and launch
        </summary>
        <div className="field">
          <div className="field-pair">
            <label className="field" data-error-field="model">
              <span className="label">Model</span>
              <input
                name="model"
                maxLength={200}
                spellCheck={false}
                value={value.model}
                onChange={event => set({ model: event.target.value })}
                placeholder="Tool default"
                aria-invalid={invalid('model')}
              />
              <FieldMessage text={errorFor('model')} />
            </label>
            <label className="field" data-error-field="mode">
              <span className="label">Agent mode in Chat</span>
              <input
                name="mode"
                maxLength={200}
                spellCheck={false}
                value={value.mode}
                onChange={event => set({ mode: event.target.value })}
                placeholder="Tool default"
                aria-invalid={invalid('mode')}
              />
              <FieldMessage text={errorFor('mode')} />
            </label>
          </div>
          <small>
            Use the model and mode names that {label} accepts. {terminal && 'Terminal sessions use the model. '}
            Chat applies both settings when it opens a conversation.
          </small>
        </div>
        <label className="field" data-error-field="mcpServers">
          <span className="label">MCP servers</span>
          <textarea
            name="mcpServers"
            rows={value.servers ? 6 : 2}
            spellCheck={false}
            className="code"
            value={value.servers}
            onChange={event => set({ servers: event.target.value })}
            placeholder={serversExample}
            aria-invalid={invalid('mcpServers')}
          />
          <FieldMessage text={errorFor('mcpServers')} />
          <small>
            A JSON object in the usual mcpServers format: a command with args and env, or "type": "http" with a url and
            headers. Added alongside Outpost’s own server, {where(servers)}.
          </small>
        </label>
        {terminal && (
          <label className="field" data-error-field="args">
            <span className="label">Arguments</span>
            <textarea
              name="args"
              rows={2}
              maxLength={8192}
              spellCheck={false}
              value={value.args}
              onChange={event => set({ args: event.target.value })}
              placeholder="--verbose"
              aria-invalid={invalid('args')}
            />
            <FieldMessage text={errorFor('args')} />
            <small>Appended to the {label} command in terminals. Bash quoting and expansion apply.</small>
          </label>
        )}
        <div className={errorFor('env') ? 'field invalid' : 'field'} data-error-field="env">
          <span className="label">Environment variables</span>
          <FieldMessage text={errorFor('env')} />
          {value.env.map((variable, index) => (
            <div className="env-row" key={variable.id}>
              <input
                aria-label={`Variable ${index + 1} name`}
                required
                pattern="[A-Za-z_][A-Za-z0-9_]*"
                maxLength={128}
                placeholder="NAME"
                spellCheck={false}
                value={variable.name}
                onChange={event =>
                  set({
                    env: value.env.map(row => (row.id === variable.id ? { ...row, name: event.target.value } : row)),
                  })
                }
              />
              <input
                aria-label={`Variable ${index + 1} value`}
                maxLength={4096}
                placeholder="value"
                spellCheck={false}
                value={variable.value}
                onChange={event =>
                  set({
                    env: value.env.map(row => (row.id === variable.id ? { ...row, value: event.target.value } : row)),
                  })
                }
              />
              <button
                type="button"
                className="icon-button"
                aria-label={`Remove variable ${index + 1}`}
                onClick={() => set({ env: value.env.filter(row => row.id !== variable.id) })}
              >
                <Trash2 size={15} />
              </button>
            </div>
          ))}
          <button
            type="button"
            className="button small"
            disabled={value.env.length >= 32}
            onClick={() => set({ env: [...value.env, envRow()] })}
          >
            <Plus size={14} />
            Add variable
          </button>
        </div>
      </details>
      <label className="field" data-error-field="provider">
        <span className="label">Provider</span>
        <select
          name="provider"
          value={value.provider}
          onChange={event => set({ provider: event.target.value })}
          aria-invalid={invalid('provider')}
        >
          <option value="">Default · {label}’s own provider</option>
          {(providers ?? []).map(provider => {
            const compatible = !tool || providerSupportsTool(provider.api, tool)
            return (
              <option key={provider.id} value={provider.id} disabled={!compatible}>
                {provider.name} · {providerApiLabels[provider.api]}
                {compatible ? '' : ' (incompatible)'}
              </option>
            )
          })}
          {value.provider && providers && !providers.some(provider => provider.id === value.provider) && (
            <option value={value.provider}>A removed provider</option>
          )}
        </select>
        <FieldMessage text={errorFor('provider')} />
        {(() => {
          const chosen = (providers ?? []).find(provider => provider.id === value.provider)
          const warning = chosen && tool ? providerCompatibilityWarning(chosen, tool) : null
          if (warning) return <small className="warning">{warning}</small>
          const protocolHint = tool ? `${toolProviderHint(tool)} ` : ''
          return (
            <small>
              {providers && providers.length === 0
                ? `${protocolHint}Add 3rd-party providers under Providers on the machine page.`
                : value.provider
                  ? `${label} uses this 3rd-party provider for this session.`
                  : `${protocolHint}Currently using ${label}’s default provider.`}
            </small>
          )
        })()}
      </label>
      <label className="field" data-error-field="proxy">
        <span className="label">Proxy</span>
        <select
          name="proxy"
          value={value.proxy}
          onChange={event => set({ proxy: event.target.value })}
          aria-invalid={invalid('proxy')}
        >
          <option value="">No proxy · connect directly</option>
          {(proxies ?? []).map(proxy => (
            <option key={proxy.id} value={proxy.id}>
              {proxy.name}
            </option>
          ))}
          {value.proxy && proxies && !proxies.some(proxy => proxy.id === value.proxy) && (
            <option value={value.proxy}>A removed proxy</option>
          )}
        </select>
        <FieldMessage text={errorFor('proxy')} />
        <small>
          {proxies && proxies.length === 0
            ? 'Add proxies under Proxies on the machine page.'
            : value.proxy
              ? `${label} reaches the network through this proxy.`
              : `${label} connects to the network directly.`}
        </small>
      </label>
    </>
  )
}
