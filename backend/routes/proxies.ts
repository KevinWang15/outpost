// A machine's proxies for its sessions' coding tools. They live on the machine; these
// routes read and change them over the machine's connection.
import type { FastifyInstance } from 'fastify'
import Type from 'typebox'
import { proxyId, proxyInputSchema, type ProxyInput, type ProxyTestResult, type ProxyView } from '../../shared/proxies'
import type { Services } from '../services'

type Params = { targetId: string; proxyId: string }
const proxyParams = Type.Object({ targetId: Type.String(), proxyId })

export function proxyRoutes(app: FastifyInstance, services: Services) {
  app.get<{ Params: Pick<Params, 'targetId'> }>('/api/targets/:targetId/proxies', async request => {
    const { machine } = await services.context(request, request.params.targetId)
    return (await machine.call<{ proxies: ProxyView[] }>('proxies.list', {})).proxies
  })
  app.post<{ Params: Pick<Params, 'targetId'>; Body: ProxyInput }>(
    '/api/targets/:targetId/proxies',
    { schema: { body: proxyInputSchema } },
    async (request, reply) => {
      const { machine } = await services.context(request, request.params.targetId)
      reply.code(201)
      return machine.call<ProxyView>('proxies.save', { input: request.body })
    },
  )
  app.put<{ Params: Params; Body: ProxyInput }>(
    '/api/targets/:targetId/proxies/:proxyId',
    { schema: { params: proxyParams, body: proxyInputSchema } },
    async request => {
      const { machine } = await services.context(request, request.params.targetId)
      return machine.call<ProxyView>('proxies.save', { input: request.body, id: request.params.proxyId })
    },
  )
  app.delete<{ Params: Params }>(
    '/api/targets/:targetId/proxies/:proxyId',
    { schema: { params: proxyParams } },
    async (request, reply) => {
      const { machine } = await services.context(request, request.params.targetId)
      await machine.call('proxies.remove', { id: request.params.proxyId })
      return reply.code(204).send()
    },
  )
  app.post<{ Params: Params }>(
    '/api/targets/:targetId/proxies/:proxyId/test',
    { schema: { params: proxyParams } },
    async request => {
      const { machine } = await services.context(request, request.params.targetId)
      // curl's own limit is 30 seconds.
      return machine.call<ProxyTestResult>('proxies.test', { id: request.params.proxyId }, { timeoutMs: 45_000 })
    },
  )
}
