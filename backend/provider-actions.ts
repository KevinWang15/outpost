// A machine's 3rd-party providers, on its machine: what the web's routes and
// Outpost Desktop's routes do with them, over the machine's connection.
import Type from 'typebox'
import { providerId, type ProviderInput, type ProviderView } from '../shared/providers'
import type { TargetContext } from './sessions'

export const providerParams = Type.Object({ targetId: Type.String(), providerId })

export async function listProviders(context: TargetContext, signal?: AbortSignal) {
  return (await context.machine.call<{ providers: ProviderView[] }>('providers.list', {}, { signal })).providers
}

/** Add a 3rd-party provider, or change the one with `id`. */
export function saveProvider(context: TargetContext, input: ProviderInput, id?: string) {
  return context.machine.call<ProviderView>('providers.save', id === undefined ? { input } : { input, id })
}

export async function removeProvider(context: TargetContext, id: string) {
  await context.machine.call('providers.remove', { id })
}
