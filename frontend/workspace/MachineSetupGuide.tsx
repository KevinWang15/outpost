import { useId, type KeyboardEvent } from 'react'
import { ArrowLeft, ArrowRight, Cable, HardDrive, Laptop, Monitor, Server, SquareTerminal } from 'lucide-react'
import { machineSetupLabels, type Target } from '../../shared/model'

type Kind = Target['kind']

export default function MachineSetupGuide({
  kind,
  localAvailable,
  wslAvailable,
  hosted,
  onSelect,
}: {
  kind: Kind
  localAvailable: boolean
  wslAvailable?: boolean
  hosted: boolean
  onSelect: (kind: Kind) => void
}) {
  const id = useId()
  const options: Kind[] = [
    ...(localAvailable ? (['local'] as Kind[]) : []),
    ...(wslAvailable ? (['wsl'] as Kind[]) : []),
    'ssh',
    'outbound',
  ]
  const tabs = {
    local: { label: 'Add local machine', icon: Monitor },
    wsl: { label: 'Add WSL distribution', icon: SquareTerminal },
    ssh: { label: machineSetupLabels.ssh, icon: SquareTerminal },
    outbound: { label: machineSetupLabels.outbound, icon: Cable },
  }
  const method = options.includes(kind) ? kind : 'ssh'
  const description = {
    local: {
      title: 'Run sessions on this machine',
      when: 'Use the machine that runs Outpost to work with its projects and coding tools directly.',
      needs: 'Sessions use the same account that runs the local Outpost server.',
      next: 'Outpost installs its machine service automatically and detects your coding tools. You can add more tools from the machine page.',
    },
    wsl: {
      title: 'Run sessions in a local WSL distribution',
      when: 'Use a Linux distribution installed under Windows Subsystem for Linux without configuring SSH.',
      needs: 'An initialized WSL distribution on this Windows computer.',
      next: 'Outpost installs its Linux machine service inside WSL automatically and keeps the distribution alive while connected.',
    },
    ssh: {
      title: 'Outpost can SSH to this machine',
      when: hosted
        ? 'The hosted server opens SSH with your account key. A bastion must be reachable from that server.'
        : 'This computer opens SSH with your OpenSSH configuration, keys and jump hosts.',
      needs: 'The Linux execution account, host and SSH port. This machine never connects back to Outpost.',
      next: 'Outpost checks installed software and sets up the machine service over SSH. Coding tools already on the machine are detected automatically, and you can set up more from the machine page.',
    },
    outbound: {
      title: 'The machine can reach Outpost',
      when: 'Choose this when Outpost cannot open SSH to the machine. Running the setup command explicitly allows a persistent outbound connection.',
      needs: hosted
        ? 'A Linux shell or Windows PowerShell on the machine and access to this Outpost server.'
        : 'A Linux shell or Windows PowerShell on the machine and a reachable address for this instance. A remote machine cannot reach the default workstation loopback address.',
      next: 'Run the one-time command on the machine as the user who will own its sessions. Setup configures reconnection at Linux startup or Windows sign-in.',
    },
  }[method]

  function navigate(event: KeyboardEvent<HTMLButtonElement>, index: number) {
    const next = {
      ArrowRight: (index + 1) % options.length,
      ArrowDown: (index + 1) % options.length,
      ArrowLeft: (index + options.length - 1) % options.length,
      ArrowUp: (index + options.length - 1) % options.length,
      Home: 0,
      End: options.length - 1,
    }[event.key]
    if (next === undefined) return
    event.preventDefault()
    onSelect(options[next])
    document.getElementById(id + options[next])?.focus()
  }

  return (
    <div className="machine-guide">
      <div className="machine-methods" role="tablist" aria-label="Connection method">
        {options.map((option, index) => {
          const { icon: Icon, label } = tabs[option]
          return (
            <button
              key={option}
              id={id + option}
              type="button"
              role="tab"
              aria-selected={option === method}
              aria-controls={id + '-panel'}
              tabIndex={option === method ? 0 : -1}
              onClick={() => onSelect(option)}
              onKeyDown={event => navigate(event, index)}
            >
              <Icon size={17} aria-hidden="true" />
              {label}
            </button>
          )
        })}
      </div>
      <section
        role="tabpanel"
        id={id + '-panel'}
        aria-labelledby={id + method}
        tabIndex={0}
        className="machine-guide-panel"
      >
        <h3>{description.title}</h3>
        <p>{description.when}</p>
        <div className={`machine-path${method === 'local' || method === 'wsl' ? ' machine-path-local' : ''}`}>
          <div className="machine-route" aria-hidden="true">
            <span>
              <Laptop size={18} />
              Your browser
            </span>
            <ArrowRight size={15} />
            {method === 'local' || method === 'wsl' ? (
              <span>
                <Monitor size={18} />
                {method === 'wsl' ? 'Local Outpost → WSL distribution' : 'Outpost and sessions on this machine'}
              </span>
            ) : (
              <>
                <span>
                  <Server size={18} />
                  {hosted ? 'Hosted Outpost' : 'Local Outpost'}
                </span>
                {method === 'outbound' ? <ArrowLeft size={15} /> : <ArrowRight size={15} />}
                <span>
                  <HardDrive size={18} />
                  {method === 'outbound' ? 'Linux or Windows machine' : 'Linux machine'}
                </span>
              </>
            )}
          </div>
        </div>
        <dl>
          <div>
            <dt>What you need</dt>
            <dd>{description.needs}</dd>
          </div>
          <div>
            <dt>After adding</dt>
            <dd>{description.next}</dd>
          </div>
        </dl>
      </section>
    </div>
  )
}
