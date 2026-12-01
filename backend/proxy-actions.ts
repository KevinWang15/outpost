// A machine's proxies, on its machine: what the web's routes and Outpost Desktop's
// routes do with them, over the machine's connection.
import Type from 'typebox'
import { proxyId, type ProxyInput, type ProxyTestResult, type ProxyView } from '../shared/proxies'
import type { TargetContext } from './sessions'

export const proxyParams = Type.Object({ targetId: Type.String(), proxyId })

export async function listProxies(context: TargetContext, signal?: AbortSignal) {
  return (await context.machine.call<{ proxies: ProxyView[] }>('proxies.list', {}, { signal })).proxies
}

/** Add a proxy, or change the one with `id`. */
export function saveProxy(context: TargetContext, input: ProxyInput, id?: string) {
  return context.machine.call<ProxyView>('proxies.save', id === undefined ? { input } : { input, id })
}

export async function removeProxy(context: TargetContext, id: string) {
  await context.machine.call('proxies.remove', { id })
}

export function testProxy(context: TargetContext, id: string) {
  // curl's own limit is 30 seconds.
  return context.machine.call<ProxyTestResult>('proxies.test', { id }, { timeoutMs: 45_000 })
}
