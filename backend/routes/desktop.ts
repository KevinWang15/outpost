import type { FastifyInstance, FastifyRequest } from 'fastify'
import Type from 'typebox'
import { desktopProofPattern, type DesktopLaunch, type DesktopTarget } from '../../shared/desktopAuth'
import { serverOrigin } from '../../shared/serverOrigin'
import { AppError } from '../errors'
import type { DesktopAccess } from '../desktop-access'
import { RateLimit } from '../rate-limit'
import { withRequestSignal } from '../request'
import type { Services } from '../services'
import type { SessionCreationRequest, SessionUpdate } from '../../shared/model'
import { desktopSessionCreationInput, directoryQuery, sessionUpdate } from '../../shared/schemas'
import type { TargetContext } from '../sessions'
import { proxyInputSchema, type ProxyInput } from '../../shared/proxies'
import { listProxies, proxyParams, removeProxy, saveProxy, testProxy } from '../proxy-actions'
import {
  createSession,
  desktopSession,
  sessionFormOptions,
  terminalLaunch,
  terminateSession,
  updateSession,
} from '../session-actions'

const proof = Type.String({ pattern: desktopProofPattern })
const strict = { additionalProperties: false }
type TargetParams = { targetId: string }
type SessionParams = TargetParams & { sessionId: string }
type ProxyParams = TargetParams & { proxyId: string }

/** App bearers can browse, create and edit sessions and issue scoped terminal launches.
 * Browser credentials alone can approve access; app credentials cannot approve themselves. */
export function desktopRoutes(app: FastifyInstance, services: Services, access: DesktopAccess) {
  const { deployment, sessions } = services
  const limits = new RateLimit()
  /** Run `action` on a machine as the app's account. The login is checked again after it,
   * so an answer never outlives the sign-in it was asked under. */
  const asApp = async <T>(
    request: FastifyRequest<{ Params: TargetParams }>,
    action: (context: TargetContext) => Promise<T>,
  ) => {
    const owner = access.authorize(request)
    const result = await action(await services.resolve(owner, request.params.targetId))
    if (!access.active(owner)) throw new AppError('App sign-in expired.', 401)
    return result
  }
  app.post<{ Body: { challenge: string; state: string; accountId?: string } }>(
    '/api/desktop/authorizations',
    {
      schema: {
        body: Type.Object(
          {
            challenge: proof,
            state: proof,
            accountId: Type.Optional(Type.String({ pattern: '^[A-Za-z0-9_-]{1,128}$' })),
          },
          strict,
        ),
      },
    },
    async request => {
      serverOrigin(deployment.origin(request))
      limits.consume(`start:${request.ip}`, 30)
      return access.start(request.body.challenge, request.body.state, request.body.accountId)
    },
  )
  app.get<{ Params: { id: string } }>('/api/desktop/authorizations/:id', async request => {
    deployment.owner(request)
    limits.consume(`review:${request.ip}`, 120)
    return access.describe(request.params.id)
  })
  app.post<{ Params: { id: string }; Body: { allow: boolean; accountId: string } }>(
    '/api/desktop/authorizations/:id',
    {
      schema: {
        body: Type.Object({ allow: Type.Boolean(), accountId: Type.String({ minLength: 1, maxLength: 128 }) }, strict),
      },
    },
    async request => {
      const owner = deployment.owner(request)
      if (owner.userId !== request.body.accountId)
        throw new AppError('Your signed-in account changed. Reload this page before connecting the app.', 409)
      limits.consume(`approve:${request.ip}`, 60)
      return access.approve(request.params.id, owner, request.body.allow)
    },
  )
  app.post<{ Body: { code: string; verifier: string } }>(
    '/api/desktop/token',
    {
      schema: { body: Type.Object({ code: proof, verifier: proof }, strict) },
    },
    async request => {
      limits.consume(`exchange:${request.ip}`, 60)
      return access.exchange(request.body.code, request.body.verifier)
    },
  )
  app.get('/api/desktop/account', async request => access.describeLogin(access.authorize(request)))
  app.post('/api/desktop/logout', async (request, reply) => {
    access.revoke(access.authorize(request))
    return reply.code(204).send()
  })
  app.get('/api/desktop/targets', async request => {
    const owner = access.authorize(request)
    const targets = await deployment.workspace(owner).list()
    if (!access.active(owner)) throw new AppError('App sign-in expired.', 401)
    return targets.map(({ id, name }) => ({ id, name }) satisfies DesktopTarget)
  })
  app.get<{ Params: TargetParams }>('/api/desktop/targets/:targetId/session-options', async (request, reply) =>
    withRequestSignal(reply, signal => asApp(request, context => sessionFormOptions(services, context, signal))),
  )
  // The machine's proxies, managed from the session form's Proxy field.
  app.get<{ Params: TargetParams }>('/api/desktop/targets/:targetId/proxies', async (request, reply) =>
    withRequestSignal(reply, signal => asApp(request, context => listProxies(context, signal))),
  )
  app.post<{ Params: TargetParams; Body: ProxyInput }>(
    '/api/desktop/targets/:targetId/proxies',
    { schema: { body: proxyInputSchema } },
    async (request, reply) => reply.code(201).send(await asApp(request, context => saveProxy(context, request.body))),
  )
  app.put<{ Params: ProxyParams; Body: ProxyInput }>(
    '/api/desktop/targets/:targetId/proxies/:proxyId',
    { schema: { params: proxyParams, body: proxyInputSchema } },
    async request => asApp(request, context => saveProxy(context, request.body, request.params.proxyId)),
  )
  app.delete<{ Params: ProxyParams }>(
    '/api/desktop/targets/:targetId/proxies/:proxyId',
    { schema: { params: proxyParams } },
    async (request, reply) => {
      await asApp(request, context => removeProxy(context, request.params.proxyId))
      return reply.code(204).send()
    },
  )
  app.post<{ Params: ProxyParams }>(
    '/api/desktop/targets/:targetId/proxies/:proxyId/test',
    { schema: { params: proxyParams } },
    async request => asApp(request, context => testProxy(context, request.params.proxyId)),
  )
  app.get<{ Params: TargetParams; Querystring: { path: string } }>(
    '/api/desktop/targets/:targetId/directories',
    { schema: { querystring: directoryQuery } },
    async (request, reply) =>
      withRequestSignal(reply, signal =>
        asApp(request, context => sessions.directories(context, request.query.path, signal)),
      ),
  )
  app.post<{ Params: TargetParams; Body: SessionCreationRequest }>(
    '/api/desktop/targets/:targetId/sessions',
    { schema: { body: desktopSessionCreationInput } },
    async (request, reply) => {
      const { input, requestId } = request.body
      // Display metadata makes the confirmed session immediately selectable,
      // even if the next catalogue request fails. Authorization remains separate.
      const created = await asApp(request, async context =>
        desktopSession(await createSession(services, context, input, requestId), context.target),
      )
      return reply.code(201).send(created)
    },
  )
  app.get<{ Params: TargetParams }>('/api/desktop/targets/:targetId/sessions', async (request, reply) =>
    withRequestSignal(reply, signal =>
      asApp(request, async context =>
        (await sessions.list(context, signal)).sessions.map(session => desktopSession(session, context.target)),
      ),
    ),
  )
  // Edit session: the same operations, and the same activity log entries, as the web's.
  app.get<{ Params: SessionParams }>('/api/desktop/targets/:targetId/sessions/:sessionId', async (request, reply) =>
    withRequestSignal(reply, signal =>
      asApp(request, context => sessions.get(context, request.params.sessionId, signal)),
    ),
  )
  app.patch<{ Params: SessionParams; Body: SessionUpdate }>(
    '/api/desktop/targets/:targetId/sessions/:sessionId',
    { schema: { body: sessionUpdate } },
    async request =>
      asApp(request, context => updateSession(services, context, request.params.sessionId, request.body)),
  )
  app.post<{ Params: SessionParams }>('/api/desktop/targets/:targetId/sessions/:sessionId/terminate', async request =>
    asApp(request, context => terminateSession(services, context, request.params.sessionId)),
  )
  app.post<{ Params: SessionParams }>(
    '/api/desktop/targets/:targetId/sessions/:sessionId/connect',
    async (request, reply) =>
      withRequestSignal(reply, signal =>
        asApp(request, async context => {
          const { sessionId } = request.params
          const { launch, title } = await terminalLaunch(services, context, sessionId, signal)
          return {
            server: serverOrigin(deployment.origin(request)),
            accountId: context.owner.userId,
            targetId: context.target.id,
            sessionId,
            loginId: context.owner.loginId,
            token: launch.token,
            title,
          } satisfies DesktopLaunch
        }),
      ),
  )
}
