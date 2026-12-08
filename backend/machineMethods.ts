import type { MachineMethodOption, Target } from '../shared/model'
import type { Deployment } from './deployment'
import { listWslDistros } from './wsl'

export interface MachineMethodDiscovery {
  listWslDistros?: () => Promise<string[]>
}

/** Connection methods currently available to add in this workspace, ordered by default preference. */
export async function availableMachineMethods(
  deployment: Pick<Deployment, 'localTargets'>,
  existing: readonly Target[],
  discovery: MachineMethodDiscovery = {},
): Promise<MachineMethodOption[]> {
  const methods: MachineMethodOption[] = []
  if (deployment.localTargets) {
    if (!existing.some(machine => machine.kind === 'local')) {
      methods.push({ kind: 'local' })
    }
    const existingWsl = new Set(
      existing.filter(machine => machine.kind === 'wsl').map(machine => machine.distro.toLowerCase()),
    )
    const listDistros = discovery.listWslDistros ?? listWslDistros
    const distros = (await listDistros()).filter(distro => !existingWsl.has(distro.toLowerCase()))
    if (distros.length > 0) {
      methods.push({ kind: 'wsl', distros })
    }
  }
  methods.push({ kind: 'ssh' }, { kind: 'outbound' })
  return methods
}
