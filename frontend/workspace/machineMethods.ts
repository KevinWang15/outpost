import { Cable, HardDrive, Laptop, Monitor, Server, SquareTerminal, Terminal, type LucideIcon } from 'lucide-react'
import { machineSetupLabels, type MachineMethodOption, type Target, type TargetInput } from '../../shared/model'

export type MachineKind = Target['kind']
export type MethodOption<K extends MachineKind = MachineKind> = Extract<MachineMethodOption, { kind: K }>
export type IconComponent = LucideIcon

export interface RouteNode {
  icon: IconComponent
  label: string
}

export interface MethodGuide {
  title: string
  when: string
  needs: string
  next: string
  route: {
    local?: boolean
    nodes: RouteNode[]
    /** Direction of the final arrow between the last two nodes (default: right). */
    lastArrow?: 'left' | 'right'
  }
}

export interface DirectAddAction {
  buttonLabel: string
  busyLabel: string
  createInput: () => TargetInput
}

export interface MachineMethodSpec<K extends MachineKind = MachineKind> {
  kind: K
  tabLabel: string
  stepTitle: string
  tabIcon: IconComponent
  sidebarIcon: IconComponent
  guide: (context: { hosted: boolean; option: MethodOption<K> }) => MethodGuide
  directAdd?: (option: MethodOption<K>) => DirectAddAction
  buildInput?: (data: FormData) => TargetInput
}

const formText = (data: FormData, name: string) => String(data.get(name) ?? '').trim()

/** Registry of every machine connection method's metadata, guide copy, and input parser. */
const registry: { [K in MachineKind]: MachineMethodSpec<K> } = {
  local: {
    kind: 'local',
    tabLabel: 'Add local machine',
    stepTitle: machineSetupLabels.local,
    tabIcon: Monitor,
    sidebarIcon: Monitor,
    guide: () => ({
      title: 'Run sessions on this machine',
      when: 'Use the machine that runs Outpost to work with its projects and coding tools directly.',
      needs: 'Sessions use the same account that runs the local Outpost server.',
      next: 'Outpost installs its machine service automatically and detects your coding tools. You can add more tools from the machine page.',
      route: {
        local: true,
        nodes: [
          { icon: Laptop, label: 'Your browser' },
          { icon: Monitor, label: 'Outpost and sessions on this machine' },
        ],
      },
    }),
    directAdd: () => ({
      buttonLabel: 'Add local machine',
      busyLabel: 'Adding…',
      createInput: () => ({ kind: 'local', name: 'This computer' }),
    }),
  },
  wsl: {
    kind: 'wsl',
    tabLabel: 'Add local WSL',
    stepTitle: machineSetupLabels.wsl,
    tabIcon: Terminal,
    sidebarIcon: Terminal,
    guide: ({ option }) => ({
      title: 'Run sessions in a local WSL distribution',
      when: 'Use a Linux distribution installed under Windows Subsystem for Linux on this computer without configuring SSH.',
      needs:
        option.distros.length > 0
          ? `An initialized WSL distribution on this Windows computer. Available: ${option.distros.join(', ')}.`
          : 'An initialized WSL distribution on this Windows computer.',
      next: 'Outpost installs its Linux machine service inside WSL automatically and keeps the distribution alive while connected.',
      route: {
        local: true,
        nodes: [
          { icon: Laptop, label: 'Your browser' },
          { icon: Monitor, label: 'Local Outpost' },
          { icon: Terminal, label: 'WSL distribution' },
        ],
      },
    }),
    buildInput: data => ({
      kind: 'wsl',
      name: formText(data, 'name'),
      distro: formText(data, 'distro'),
      ...(formText(data, 'user') && { user: formText(data, 'user') }),
    }),
  },
  ssh: {
    kind: 'ssh',
    tabLabel: machineSetupLabels.ssh,
    stepTitle: machineSetupLabels.ssh,
    tabIcon: SquareTerminal,
    sidebarIcon: Server,
    guide: ({ hosted }) => ({
      title: 'Outpost can SSH to this machine',
      when: hosted
        ? 'The hosted server opens SSH with your account key. A bastion must be reachable from that server.'
        : 'This computer opens SSH with your OpenSSH configuration, keys and jump hosts.',
      needs: 'The Linux execution account, host and SSH port. This machine never connects back to Outpost.',
      next: 'Outpost checks installed software and sets up the machine service over SSH. Coding tools already on the machine are detected automatically, and you can set up more from the machine page.',
      route: {
        nodes: [
          { icon: Laptop, label: 'Your browser' },
          { icon: Server, label: hosted ? 'Hosted Outpost' : 'Local Outpost' },
          { icon: HardDrive, label: 'Linux machine' },
        ],
      },
    }),
    buildInput: data => ({
      kind: 'ssh',
      name: formText(data, 'name'),
      host: formText(data, 'host'),
      user: formText(data, 'user'),
      ...(formText(data, 'port') && { port: Number(formText(data, 'port')) }),
      ...(formText(data, 'jumpHost') && {
        jump: {
          host: formText(data, 'jumpHost'),
          user: formText(data, 'jumpUser') || formText(data, 'user'),
          ...(formText(data, 'jumpPort') && { port: Number(formText(data, 'jumpPort')) }),
        },
      }),
      ...(formText(data, 'identityFile') && { identityFile: formText(data, 'identityFile') }),
    }),
  },
  outbound: {
    kind: 'outbound',
    tabLabel: machineSetupLabels.outbound,
    stepTitle: machineSetupLabels.outbound,
    tabIcon: Cable,
    sidebarIcon: Server,
    guide: ({ hosted }) => ({
      title: 'The machine can reach Outpost',
      when: 'Choose this when Outpost cannot open SSH to the machine. Running the setup command explicitly allows a persistent outbound connection.',
      needs: hosted
        ? 'A Linux shell or Windows PowerShell on the machine and access to this Outpost server.'
        : 'A Linux shell or Windows PowerShell on the machine and a reachable address for this instance. A remote machine cannot reach the default workstation loopback address.',
      next: 'Run the one-time command on the machine as the user who will own its sessions. Setup configures reconnection at Linux startup or Windows sign-in.',
      route: {
        nodes: [
          { icon: Laptop, label: 'Your browser' },
          { icon: Server, label: hosted ? 'Hosted Outpost' : 'Local Outpost' },
          { icon: HardDrive, label: 'Linux or Windows machine' },
        ],
        lastArrow: 'left',
      },
    }),
    buildInput: data => ({
      kind: 'outbound',
      name: formText(data, 'name'),
    }),
  },
}

/** Remote methods always available before local host discovery completes (or in hosted mode). */
export const remoteMachineMethods: readonly MachineMethodOption[] = [{ kind: 'ssh' }, { kind: 'outbound' }]

export function machineMethod<K extends MachineKind>(kind: K): MachineMethodSpec<K> {
  return registry[kind]
}

export function methodGuide(option: MachineMethodOption, hosted: boolean): MethodGuide {
  switch (option.kind) {
    case 'local':
      return registry.local.guide({ hosted, option })
    case 'wsl':
      return registry.wsl.guide({ hosted, option })
    case 'ssh':
      return registry.ssh.guide({ hosted, option })
    case 'outbound':
      return registry.outbound.guide({ hosted, option })
  }
}

export function methodDirectAdd(option: MachineMethodOption): DirectAddAction | undefined {
  switch (option.kind) {
    case 'local':
      return registry.local.directAdd?.(option)
    case 'wsl':
      return registry.wsl.directAdd?.(option)
    case 'ssh':
      return registry.ssh.directAdd?.(option)
    case 'outbound':
      return registry.outbound.directAdd?.(option)
  }
}

export function buildMethodInput(kind: MachineKind, data: FormData): TargetInput {
  const build = registry[kind].buildInput
  if (!build) throw new Error(`Connection method "${kind}" does not accept form fields.`)
  return build(data)
}
