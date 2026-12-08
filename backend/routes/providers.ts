// A machine's 3rd-party model providers for its sessions' coding tools. They live
// on the machine; these routes read and change them over the machine's connection.
import type { FastifyInstance } from 'fastify'
import { providerInputSchema, type ProviderInput } from '../../shared/providers'
import { listProviders, providerParams, removeProvider, saveProvider } from '../provider-actions'
import type { Services } from '../services'

type Params = { targetId: string; providerId: string }

export function providerRoutes(app: FastifyInstance, services: Services) {
  app.get<{ Params: Pick<Params, 'targetId'> }>('/api/targets/:targetId/providers', async request =>
    listProviders(await services.context(request, request.params.targetId)),
  )
  app.post<{ Params: Pick<Params, 'targetId'>; Body: ProviderInput }>(
    '/api/targets/:targetId/providers',
    { schema: { body: providerInputSchema } },
    async (request, reply) => {
      const saved = await saveProvider(await services.context(request, request.params.targetId), request.body)
      return reply.code(201).send(saved)
    },
  )
  app.put<{ Params: Params; Body: ProviderInput }>(
    '/api/targets/:targetId/providers/:providerId',
    { schema: { params: providerParams, body: providerInputSchema } },
    async request =>
      saveProvider(await services.context(request, request.params.targetId), request.body, request.params.providerId),
  )
  app.delete<{ Params: Params }>(
    '/api/targets/:targetId/providers/:providerId',
    { schema: { params: providerParams } },
    async (request, reply) => {
      await removeProvider(await services.context(request, request.params.targetId), request.params.providerId)
      return reply.code(204).send()
    },
  )
}
