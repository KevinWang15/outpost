import { harnessIds, type HarnessId } from './harnesses'
import { coreSoftware, type SoftwareId, type SoftwareStatus } from './model'
import type { ProxyChoice } from './proxies'

export interface SessionCreationOptions {
  /** Coding harnesses detected as installed on the machine. */
  tools: HarnessId[]
  /** Core machine requirements that are missing or broken. */
  missing: SoftwareId[]
}

/** What Chat and Outpost Desktop load for a session form: readiness and the
 * machine's proxies. The web workspace has both on the machine page already. */
export interface SessionFormOptions extends SessionCreationOptions {
  proxies: ProxyChoice[]
}

/** The web workspace, chat and desktop creator use the same readiness criteria. */
export function sessionCreationOptions(software: SoftwareStatus[]): SessionCreationOptions {
  const installed = new Set(software.filter(item => item.status === 'installed').map(item => item.id))
  return {
    tools: harnessIds.filter(tool => installed.has(tool)),
    missing: coreSoftware.filter(id => !installed.has(id)),
  }
}
