import { useState } from 'react'
import { Monitor, Server, Terminal } from 'lucide-react'
import type { MachineMethodOption } from '../../shared/model'
import AccountKey from '../auth/AccountKey'
import type { MachineKind, MethodOption } from './machineMethods'

const defaultWslName = (distro: string, user = '') => {
  if (!distro) return ''
  const trimmed = user.trim()
  return trimmed ? `${distro} (WSL · ${trimmed})` : `${distro} (WSL)`
}

function NameField({ defaultValue, placeholder = 'dev-box' }: { defaultValue?: string; placeholder?: string }) {
  return (
    <label className="field">
      <span className="label">Name</span>
      <input name="name" required maxLength={80} defaultValue={defaultValue} placeholder={placeholder} />
    </label>
  )
}

function WslFields({ option, draft }: { option: MethodOption<'wsl'>; draft: Record<string, string> }) {
  const initialDistro = draft.distro && option.distros.includes(draft.distro) ? draft.distro : (option.distros[0] ?? '')
  const initialUser = draft.user ?? ''
  const [distro, setDistro] = useState(initialDistro)
  const [user, setUser] = useState(initialUser)
  const [name, setName] = useState(() => draft.name ?? defaultWslName(initialDistro, initialUser))
  const [customName, setCustomName] = useState(() =>
    Boolean(draft.name && draft.name !== defaultWslName(initialDistro, initialUser)),
  )

  return (
    <>
      <label className="field">
        <span className="label">WSL distribution</span>
        <select
          name="distro"
          required
          value={distro}
          onChange={event => {
            const nextDistro = event.target.value
            setDistro(nextDistro)
            if (!customName) setName(defaultWslName(nextDistro, user))
          }}
        >
          {option.distros.map(item => (
            <option key={item} value={item}>
              {item}
            </option>
          ))}
        </select>
        <small>Outpost connects directly through wsl.exe without requiring SSH.</small>
      </label>
      <label className="field">
        <span className="label">
          User <em>optional</em>
        </span>
        <input
          name="user"
          spellCheck={false}
          autoCapitalize="off"
          maxLength={32}
          pattern="[A-Za-z_][A-Za-z0-9._\-]*"
          value={user}
          onChange={event => {
            const nextUser = event.target.value
            setUser(nextUser)
            if (!customName) setName(defaultWslName(distro, nextUser))
          }}
          placeholder="Default WSL user (e.g. root)"
        />
        <small>
          Leave blank for the distribution’s default user, or enter a Linux user such as root (no password required).
        </small>
      </label>
      <label className="field">
        <span className="label">Name</span>
        <input
          name="name"
          required
          maxLength={80}
          value={name}
          onChange={event => {
            const nextName = event.target.value
            setName(nextName)
            setCustomName(Boolean(nextName.trim() && nextName !== defaultWslName(distro, user)))
          }}
          placeholder="Ubuntu (WSL)"
        />
      </label>
    </>
  )
}

function SshFields({ draft, hosted }: { draft: Record<string, string>; hosted: boolean }) {
  return (
    <>
      <NameField defaultValue={draft.name} />
      <div className="form-row">
        <label className="field grow">
          <span className="label">Host</span>
          <input
            name="host"
            defaultValue={draft.host}
            required
            spellCheck={false}
            autoCapitalize="off"
            placeholder={hosted ? 'dev.example.com' : 'dev.example.com or an SSH alias'}
          />
        </label>
        <label className="field port">
          <span className="label">Port</span>
          <input name="port" defaultValue={draft.port} type="number" min={1} max={65535} placeholder="22" />
        </label>
      </div>
      <label className="field">
        <span className="label">User</span>
        <input
          name="user"
          defaultValue={draft.user}
          required
          spellCheck={false}
          autoCapitalize="off"
          maxLength={32}
          placeholder="ubuntu"
        />
        <small>
          Sessions run as this Linux user. Outpost installs everything in this account and never needs administrator
          rights.
        </small>
      </label>
      {!hosted && (
        <label className="field">
          <span className="label">
            Identity file <em>optional</em>
          </span>
          <input
            name="identityFile"
            defaultValue={draft.identityFile}
            spellCheck={false}
            placeholder="~/.ssh/id_ed25519"
          />
          <small>Otherwise Outpost uses your SSH config and agent.</small>
        </label>
      )}
      <details>
        <summary>Use an SSH bastion</summary>
        <label className="field">
          <span className="label">Bastion host</span>
          <input name="jumpHost" defaultValue={draft.jumpHost} autoCapitalize="off" spellCheck={false} />
        </label>
        <div className="form-row">
          <label className="field grow">
            <span className="label">Bastion user</span>
            <input name="jumpUser" defaultValue={draft.jumpUser} placeholder="Same as the machine user" />
          </label>
          <label className="field port">
            <span className="label">Bastion port</span>
            <input name="jumpPort" type="number" min={1} max={65535} defaultValue={draft.jumpPort} placeholder="22" />
          </label>
        </div>
        {hosted && <small>Authorize your account key on both the bastion and the machine.</small>}
      </details>
      {hosted && <AccountKey />}
    </>
  )
}

function OutboundFields({ draft }: { draft: Record<string, string> }) {
  return (
    <>
      <NameField defaultValue={draft.name} />
      <p className="hint">
        After adding the machine, copy the install command from its machine page and run it on the machine.
      </p>
    </>
  )
}

export function MachineIcon({ kind, size }: { kind: MachineKind; size: number }) {
  if (kind === 'local') return <Monitor size={size} />
  if (kind === 'wsl') return <Terminal size={size} />
  return <Server size={size} />
}

export function MethodFields({
  option,
  draft,
  hosted,
}: {
  option: MachineMethodOption
  draft: Record<string, string>
  hosted: boolean
}) {
  switch (option.kind) {
    case 'local':
      return null
    case 'wsl':
      return <WslFields option={option} draft={draft} />
    case 'ssh':
      return <SshFields draft={draft} hosted={hosted} />
    case 'outbound':
      return <OutboundFields draft={draft} />
  }
}
