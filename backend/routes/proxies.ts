// A machine's proxies for its sessions' coding tools. They live on the machine; these
// routes read and change them over the machine's connection.
import type { FastifyInstance } from 'fastify'
import { proxyInputSchema, type ProxyInput } from '../../shared/proxies'
import { listProxies, proxyParams, removeProxy, saveProxy, testProxy } from '../proxy-actions'
import type { Services } from '../services'

type Params = { targetId: string; proxyId: string }

export function proxyRoutes(app: FastifyInstance, services: Services) {
  app.get<{ Params: Pick<Params, 'targetId'> }>('/api/targets/:targetId/proxies', async request =>
    listProxies(await services.context(request, request.params.targetId)),
  )
  app.post<{ Params: Pick<Params, 'targetId'>; Body: ProxyInput }>(
    '/api/targets/:targetId/proxies',
    { schema: { body: proxyInputSchema } },
    async (request, reply) => {
      const saved = await saveProxy(await services.context(request, request.params.targetId), request.body)
      return reply.code(201).send(saved)
    },
  )
  app.put<{ Params: Params; Body: ProxyInput }>(
    '/api/targets/:targetId/proxies/:proxyId',
    { schema: { params: proxyParams, body: proxyInputSchema } },
    async request =>
      saveProxy(await services.context(request, request.params.targetId), request.body, request.params.proxyId),
  )
  app.delete<{ Params: Params }>(
    '/api/targets/:targetId/proxies/:proxyId',
    { schema: { params: proxyParams } },
    async (request, reply) => {
      await removeProxy(await services.context(request, request.params.targetId), request.params.proxyId)
      return reply.code(204).send()
    },
  )
  app.post<{ Params: Params }>(
    '/api/targets/:targetId/proxies/:proxyId/test',
    { schema: { params: proxyParams } },
    async request => testProxy(await services.context(request, request.params.targetId), request.params.proxyId),
  )
}
