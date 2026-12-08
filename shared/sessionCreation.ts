import { harnessIds, type HarnessId } from './harnesses'
import { coreSoftware, type SoftwareId, type SoftwareStatus } from './model'
import type { ProxyChoice } from './proxies'
import type { ProviderChoice } from './providers'

interface SessionCreationOptions {
  /** Coding harnesses detected as installed on the machine. */
  tools: HarnessId[]
  /** Core machine requirements that are missing or broken. */
  missing: SoftwareId[]
}

/** What Chat and Outpost Desktop load for a session form: readiness, the machine's
 * proxies and its 3rd-party providers. The web workspace has all three on the machine page. */
export interface SessionFormOptions extends SessionCreationOptions {
  proxies: ProxyChoice[]
  providers: ProviderChoice[]
}

/** The web workspace, chat and desktop creator use the same readiness criteria. */
export function sessionCreationOptions(software: SoftwareStatus[]): SessionCreationOptions {
  const byId = new Map(software.map(item => [item.id, item]))
  // Windows software reports omit `bash` (Windows sessions run under PowerShell),
  // so only require core items that apply to the machine; before a report loads,
  // treat all core requirements as missing so creation stays disabled.
  const requiredCore =
    software.length === 0 ? coreSoftware : coreSoftware.filter(id => id === 'outpost-terminal' || byId.has(id))
  return {
    tools: harnessIds.filter(tool => byId.get(tool)?.status === 'installed'),
    missing: requiredCore.filter(id => byId.get(id)?.status !== 'installed'),
  }
}
