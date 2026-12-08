import { createHash } from 'node:crypto'
import { homedir } from 'node:os'
import { join } from 'node:path'
import { machineSetupLabels, type Target } from '../shared/model'
import type { Command, CommandResult } from '../shared/node/process'
import { quote, shellJoin } from '../shared/shell'
import { windowsMachineExecutable } from './windowsLocal'
import { wslExecutable } from './wsl'
import { loginShell, type LoginMode } from '../shared/node/loginShell'

/** Hosted accounts connect with their own key and known hosts; local mode uses OpenSSH defaults. */
export interface SshIdentity {
  identityFile: string
  knownHostsFile: string
}

/** Software probes and machine nodes must enter the same target login environment. */
export interface Transport {
  readonly label: string
  shell(script: string): Command
  login(mode: LoginMode, command?: string): Command
}

interface TransportOptions {
  /** Directory for OpenSSH connection sharing on supported hosts; omit to disable. */
  multiplex?: string
  /** Distinguishes owners so connection sharing never crosses accounts. */
  scope: string
}

// The SSH client runs on the backend host, independently of the desktop and
// target platforms. Native Windows OpenSSH does not support ControlMaster.
export const supportsSshMultiplexing = () => process.platform !== 'win32'

// OpenSSH appends a 17-byte temporary suffix when binding a master socket.
function canShare(directory: string | undefined): directory is string {
  if (!directory || !supportsSshMultiplexing()) return false
  const pathBytes = Buffer.byteLength(join(directory, 'a'.repeat(12 + 1 + 40 + 17)))
  return pathBytes < (process.platform === 'darwin' ? 104 : 108)
}

const expandHome = (value: string) => (value.startsWith('~/') ? join(homedir(), value.slice(2)) : value)

const multiplexDiagnostics = [
  /^Failed to connect to new control master$/,
  /^Control master terminated unexpectedly$/,
  /^mux_client_[a-z_]+: (?:read from master failed|read packet failed|write packet:|send fds failed|master alive request failed)(?::? .*)?$/,
  /^muxclient: master hello exchange failed$/,
]

function multiplexFailure({ code, stdout, stderr }: CommandResult): boolean {
  if (code !== 255 || stdout.length !== 0) return false
  const diagnostics = stderr
    .split(/\r?\n/)
    .map(line => line.trim())
    .filter(Boolean)
  // OpenSSH may already have fallen back after a mux error. Require every
  // diagnostic to describe a mux failure so a later authentication/configuration
  // error is preserved. Unknown or mixed diagnostics fail closed in any order.
  return diagnostics.length > 0 && diagnostics.every(line => multiplexDiagnostics.some(pattern => pattern.test(line)))
}

export function sshArgs(
  target: Extract<Target, { kind: 'ssh' }>,
  identity: SshIdentity | null,
  options: TransportOptions,
) {
  const args = [
    '-T',
    '-o',
    'BatchMode=yes',
    '-o',
    'ConnectTimeout=10',
    '-o',
    'ServerAliveInterval=15',
    '-o',
    'ServerAliveCountMax=3',
    '-o',
    'StrictHostKeyChecking=accept-new',
    '-e',
    'none',
  ]
  if (target.port) args.push('-p', String(target.port))
  if (identity) {
    const knownHosts = identity.knownHostsFile.replaceAll('\\', '\\\\').replaceAll('"', '\\"').replaceAll('%', '%%')
    args.push(
      '-F',
      'none',
      '-o',
      'IdentityAgent=none',
      '-o',
      'IdentitiesOnly=yes',
      '-o',
      'ForwardAgent=no',
      '-o',
      'PasswordAuthentication=no',
      '-o',
      'KbdInteractiveAuthentication=no',
      '-o',
      `UserKnownHostsFile="${knownHosts}"`,
      '-o',
      'GlobalKnownHostsFile=none',
      '-i',
      identity.identityFile,
    )
  } else if (target.identityFile) args.push('-i', expandHome(target.identityFile))
  if (canShare(options.multiplex)) {
    // Shared masters authenticate once. Scope them by owner and identity so a
    // connection opened with one credential is never reused by another.
    const scope = createHash('sha256')
      .update(JSON.stringify([options.scope, identity?.identityFile ?? target.identityFile ?? '', target.jump]))
      .digest('hex')
      .slice(0, 12)
    args.push(
      '-o',
      'ControlMaster=auto',
      '-o',
      `ControlPath=${join(options.multiplex, `${scope}-%C`)}`,
      '-o',
      'ControlPersist=120',
    )
  } else {
    // ControlMaster=no alone still permits using a configured ControlPath.
    // Explicitly override all sharing options, including ~/.ssh/config.
    args.push('-o', 'ControlMaster=no', '-o', 'ControlPath=none', '-o', 'ControlPersist=no')
  }
  if (target.jump) {
    // A ProxyJump subprocess does not inherit the parent SSH credentials. Both
    // hops must use this owner's identity and host-key policy on a hosted instance.
    const { jump, ...destination } = target
    if (identity) {
      const hop = sshArgs({ ...destination, ...jump, port: jump.port }, identity, { scope: options.scope })
      const at = hop.indexOf('--')
      hop.splice(at, 0, '-W', '[%h]:%p')
      args.push('-o', 'ProxyCommand=' + shellJoin(['ssh', ...hop]))
    } else {
      const host = jump.host.includes(':') ? '[' + jump.host + ']' : jump.host
      args.push('-J', jump.user + '@' + host + (jump.port ? ':' + jump.port : ''))
    }
  }
  args.push('-l', target.user, '--', target.host)
  return args
}

class SshTransport implements Transport {
  readonly label = 'SSH'
  constructor(
    private target: Extract<Target, { kind: 'ssh' }>,
    private identity: SshIdentity | null,
    private options: TransportOptions,
  ) {}
  private command(operation: string): Command {
    const command: Command = {
      executable: 'ssh',
      args: [...sshArgs(this.target, this.identity, this.options), operation],
      label: this.label,
    }
    if (canShare(this.options.multiplex)) {
      command.retry = {
        args: [...sshArgs(this.target, this.identity, { scope: this.options.scope }), operation],
        when: multiplexFailure,
      }
    }
    return command
  }
  shell(script: string): Command {
    return this.command('sh -c ' + quote(script))
  }
  login(mode: LoginMode, command?: string): Command {
    return this.shell(loginShell(mode, command))
  }
}

/** The same commands as SSH, run as the Outpost server's own user. */
class LocalTransport implements Transport {
  readonly label = machineSetupLabels.local
  shell(script: string): Command {
    return { executable: 'sh', args: ['-c', script], label: this.label }
  }
  login(mode: LoginMode, command?: string): Command {
    const helpers = process.env.OUTPOST_LOCAL_HELPER_BIN
    // Login profiles may reset PATH. Add the bundled Ubuntu helpers only on the local machine.
    if (helpers) command = `export PATH="$PATH":${quote(helpers)}\n${command ?? 'exec sh -s'}`
    return this.shell(loginShell(mode, command))
  }
}

/** Runs commands inside a local Windows WSL distribution via `wsl.exe` stdio. */
class WslTransport implements Transport {
  readonly label = machineSetupLabels.wsl
  constructor(private target: Extract<Target, { kind: 'wsl' }>) {}
  shell(script: string): Command {
    return {
      executable: wslExecutable(),
      args: [
        '-d',
        this.target.distro,
        ...(this.target.user ? ['-u', this.target.user] : []),
        '--exec',
        'sh',
        '-c',
        script,
      ],
      label: this.label,
    }
  }
  login(mode: LoginMode, command?: string): Command {
    // The Windows Outpost server's persistent `wsl.exe` child already holds a live
    // Windows-side WSL handle, so the Linux node does not need a second nested keepalive.
    const wrapped = command ? `export OUTPOST_WSL_KEEPALIVE=1\n${command}` : command
    return this.shell(loginShell(mode, wrapped))
  }
}

export function machineNodeCommand(transport: Transport, socket: string): Command {
  if (transport instanceof LocalTransport && process.platform === 'win32') {
    return { executable: windowsMachineExecutable(), args: ['node', '--socket', socket], label: transport.label }
  }
  return transport.login('interactive', `exec "$HOME/.outpost/bin/outpost-terminal" node --socket ${socket}`)
}

export function transportFor(
  target: Exclude<Target, { kind: 'outbound' }>,
  identity: SshIdentity | null,
  options: TransportOptions,
): Transport
export function transportFor(target: Target, identity: SshIdentity | null, options: TransportOptions): Transport | null
export function transportFor(
  target: Target,
  identity: SshIdentity | null,
  options: TransportOptions,
): Transport | null {
  switch (target.kind) {
    case 'ssh':
      return new SshTransport(target, identity, options)
    case 'local':
      return new LocalTransport()
    case 'wsl':
      return new WslTransport(target)
    case 'outbound':
      return null
  }
}
