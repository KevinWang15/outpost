// The 3rd-party model providers this machine defines for its sessions' coding
// tools, in `~/.outpost/providers.json`, owner-only. Clients never see API tokens.
import { createHash, randomBytes } from 'node:crypto'
import { existsSync, mkdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { Value } from 'typebox/value'
import {
  maxProviders,
  providerProblem,
  providerSchema,
  providerView,
  type Provider,
  type ProviderInput,
  type ProviderView,
} from '../shared/providers'
import { readRegistry, RegistryError } from './registry'
import { locked, readJson, statePath, writeFile, writeJson } from './state'

const path = () => statePath('providers.json')

export function readProviders(): Provider[] {
  const stored = readJson<unknown>(path(), [])
  if (!Array.isArray(stored) || !stored.every(item => Value.Check(providerSchema, item)))
    throw new RegistryError(`${path()} is not a valid provider list. Fix or remove it.`, 500)
  return stored as Provider[]
}

export const listProviders = (): ProviderView[] => readProviders().map(providerView)

function findProvider(id: unknown, providers = readProviders()) {
  const provider = providers.find(item => item.id === id)
  if (!provider) throw new RegistryError('Provider not found.', 404)
  return provider
}

/** The 3rd-party provider a session names, or an error a person can act on. */
export function sessionProvider(id: string) {
  const provider = readProviders().find(item => item.id === id)
  if (!provider)
    throw new RegistryError(
      "This session's provider was removed from the machine. Edit the session to choose another provider, or Default.",
      409,
      { field: 'provider' },
    )
  return provider
}

/** Add a 3rd-party provider, or change the one with `id`. */
export async function saveProvider(input: unknown, id?: unknown): Promise<ProviderView> {
  const editing = id !== undefined
  const problem = providerProblem(input, editing)
  if (problem) throw new RegistryError(problem, 400)
  const fields = input as ProviderInput
  return locked('providers', () => {
    const providers = readProviders()
    const index = editing ? providers.indexOf(findProvider(id, providers)) : -1
    if (providers.some((item, i) => i !== index && item.name.toLowerCase() === fields.name.trim().toLowerCase()))
      throw new RegistryError('A provider with this name already exists on this machine. Choose another name.', 409)
    if (index < 0 && providers.length >= maxProviders)
      throw new RegistryError(`A machine holds at most ${maxProviders} providers.`, 409)
    const previous = index >= 0 ? providers[index] : null
    const apiKey = fields.apiKey !== undefined ? fields.apiKey : previous?.apiKey
    if (!apiKey) throw new RegistryError('Enter an API token.', 400)
    const provider: Provider = {
      id: previous?.id ?? randomBytes(16).toString('hex'),
      name: fields.name.trim(),
      api: fields.api,
      baseUrl: fields.baseUrl.trim(),
      model: fields.model?.trim() || null,
      apiKey,
    }
    if (index < 0) providers.push(provider)
    else providers[index] = provider
    writeJson(path(), providers)
    return providerView(provider)
  })
}

/** Remove a 3rd-party provider no session uses. */
export async function removeProvider(id: unknown) {
  return locked('providers', () => {
    const providers = readProviders()
    const provider = findProvider(id, providers)
    const users = readRegistry().sessions.filter(session => session.config.provider === provider.id)
    if (users.length)
      throw new RegistryError(
        `${provider.name} is used by ${users.map(session => session.name).join(', ')}. Choose another provider for them first.`,
        409,
      )
    writeJson(
      path(),
      providers.filter(item => item !== provider),
    )
  })
}

/** Write a content-addressed provider config file (`<prefix>.<hash>.<ext>`),
 * avoiding duplicate generated files across repeated launches with identical config. */
export function writeHashedProviderFile(harnessId: string, prefix: string, extension: string, content: string): string {
  const dir = statePath('providers', harnessId)
  mkdirSync(dir, { recursive: true, mode: 0o700 })
  const hash = createHash('sha256').update(content).digest('hex').slice(0, 16)
  const file = join(dir, `${prefix}.${hash}.${extension}`)
  if (!existsSync(file) || readFileSync(file, 'utf8') !== content) writeFile(file, content, 0o600)
  return file
}
