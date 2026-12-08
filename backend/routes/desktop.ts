import type { FastifyInstance, FastifyRequest } from 'fastify'
import Type, { type Static } from 'typebox'
import { desktopProofPattern, type DesktopLaunch, type DesktopTarget } from '../../shared/desktopAuth'
import { serverOrigin } from '../../shared/serverOrigin'
import { AppError } from '../errors'
import type { DesktopAccess } from '../desktop-access'
import { RateLimit } from '../rate-limit'
import { withRequestSignal } from '../request'
import type { Services } from '../services'
import { softwareLabel } from '../../shared/model'
import { directoryQuery } from '../../shared/schemas'
import { proxyDefaultPorts, defaultNoProxy, proxySummary, proxyTestMessage } from '../../shared/proxies'
import { providerSummary } from '../../shared/providers'
import { settingsChange } from '../../shared/sessionSettings'
import {
  createForm,
  editSessionForm,
  newSession,
  proxyForm,
  proxyInput,
  providerForm,
  providerInput,
  readSource,
  readSourceForm,
  saveForm,
  saveResult,
  savedSettings,
  sessionSource,
  sourceForm,
  startCommand,
  startCommandForm,
  type CreateForm,
  type EditForm,
  type SaveForm,
  type StartCommandForm,
} from '../desktop-forms'
import type { TargetContext } from '../sessions'
import { listProxies, proxyParams, removeProxy, saveProxy, testProxy } from '../proxy-actions'
import { listProviders, providerParams, removeProvider, saveProvider } from '../provider-actions'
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
type ProviderParams = TargetParams & { providerId: string }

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
  app.get('/api/desktop/events', async (request, reply) => {
    const owner = access.authorize(request)
    if (!access.active(owner)) throw new AppError('App sign-in expired.', 401)
    reply.hijack()
    const raw = reply.raw
    raw.writeHead(200, {
      'Content-Type': 'text/event-stream; charset=utf-8',
      'Cache-Control': 'no-cache, no-transform',
      Connection: 'keep-alive',
      'X-Accel-Buffering': 'no',
    })
    const write = (chunk: string) => {
      if (!raw.destroyed && !raw.writableEnded) raw.write(chunk)
    }
    write(': connected\n\n')
    const unsubscribe = services.log.subscribe(owner, event => {
      if (!access.active(owner)) {
        cleanup()
        if (!raw.destroyed && !raw.writableEnded) raw.end()
        return
      }
      if (event.kind !== 'agent' || event.type !== 'status' || !event.machine || !event.session) return
      const payload = {
        targetId: event.machine.id,
        targetName: event.machine.name,
        sessionId: event.session.id,
        sessionName: event.session.name,
        state: typeof event.details.state === 'string' ? event.details.state : '',
        previous: typeof event.details.previous === 'string' ? event.details.previous : null,
        detail: typeof event.details.detail === 'string' ? event.details.detail : null,
        time: event.time,
      }
      write(`event: activity\ndata: ${JSON.stringify(payload)}\n\n`)
    })
    const heartbeat = setInterval(() => {
      if (!access.active(owner)) {
        cleanup()
        if (!raw.destroyed && !raw.writableEnded) raw.end()
        return
      }
      write(': ping\n\n')
    }, 25_000)
    heartbeat.unref()
    let closed = false
    const cleanup = () => {
      if (closed) return
      closed = true
      clearInterval(heartbeat)
      unsubscribe()
    }
    request.raw.on('close', cleanup)
    raw.on('close', cleanup)
  })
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
    withRequestSignal(reply, signal =>
      asApp(request, async context => {
        // Desktop shows what is missing by name.
        const options = await sessionFormOptions(services, context, signal)
        return { ...options, missing: options.missing.map(softwareLabel) }
      }),
    ),
  )
  // The machine's proxies, managed from the session form's Proxy field. The server
  // turns the form into the machine's input and words each proxy, as the web does.
  const proxyList = async (context: TargetContext, signal?: AbortSignal) => ({
    proxies: (await listProxies(context, signal)).map(proxy => ({ ...proxy, summary: proxySummary(proxy) })),
    defaults: { noProxy: defaultNoProxy, ports: proxyDefaultPorts },
  })
  app.get<{ Params: TargetParams }>('/api/desktop/targets/:targetId/proxies', async (request, reply) =>
    withRequestSignal(reply, signal => asApp(request, context => proxyList(context, signal))),
  )
  app.post<{ Params: TargetParams; Body: Static<typeof proxyForm> }>(
    '/api/desktop/targets/:targetId/proxies',
    { schema: { body: proxyForm } },
    async (request, reply) =>
      reply.code(201).send(await asApp(request, context => saveProxy(context, proxyInput(request.body.form, false)))),
  )
  app.put<{ Params: ProxyParams; Body: Static<typeof proxyForm> }>(
    '/api/desktop/targets/:targetId/proxies/:proxyId',
    { schema: { params: proxyParams, body: proxyForm } },
    async request =>
      asApp(request, context => saveProxy(context, proxyInput(request.body.form, true), request.params.proxyId)),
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
    async request =>
      asApp(request, async context => {
        const { proxyId } = request.params
        const proxy = (await listProxies(context)).find(item => item.id === proxyId)
        if (!proxy) throw new AppError('Proxy not found.', 404)
        return { message: proxyTestMessage(proxy, await testProxy(context, proxyId)) }
      }),
  )
  // The machine's 3rd-party providers, managed from the session form's Provider field.
  const providerList = async (context: TargetContext, signal?: AbortSignal) => ({
    providers: (await listProviders(context, signal)).map(provider => ({
      ...provider,
      summary: providerSummary(provider),
    })),
  })
  app.get<{ Params: TargetParams }>('/api/desktop/targets/:targetId/providers', async (request, reply) =>
    withRequestSignal(reply, signal => asApp(request, context => providerList(context, signal))),
  )
  app.post<{ Params: TargetParams; Body: Static<typeof providerForm> }>(
    '/api/desktop/targets/:targetId/providers',
    { schema: { body: providerForm } },
    async (request, reply) =>
      reply
        .code(201)
        .send(await asApp(request, context => saveProvider(context, providerInput(request.body.form, false)))),
  )
  app.put<{ Params: ProviderParams; Body: Static<typeof providerForm> }>(
    '/api/desktop/targets/:targetId/providers/:providerId',
    { schema: { params: providerParams, body: providerForm } },
    async request =>
      asApp(request, context =>
        saveProvider(context, providerInput(request.body.form, true), request.params.providerId),
      ),
  )
  app.delete<{ Params: ProviderParams }>(
    '/api/desktop/targets/:targetId/providers/:providerId',
    { schema: { params: providerParams } },
    async (request, reply) => {
      await asApp(request, context => removeProvider(context, request.params.providerId))
      return reply.code(204).send()
    },
  )
  // Session forms: the server checks and words them with the web's code.
  app.post<{ Body: StartCommandForm }>(
    '/api/desktop/session-form/start-command',
    { schema: { body: startCommandForm } },
    async request => {
      access.authorize(request)
      return startCommand(request.body)
    },
  )
  app.post<{ Body: { form: EditForm } }>(
    '/api/desktop/session-form/source',
    { schema: { body: sourceForm } },
    async request => {
      access.authorize(request)
      return { source: sessionSource(request.body.form) }
    },
  )
  app.post<{ Body: { source: string } }>(
    '/api/desktop/session-form/read',
    { schema: { body: readSourceForm } },
    async request => {
      access.authorize(request)
      return { form: readSource(request.body.source) }
    },
  )
  app.get<{ Params: TargetParams; Querystring: { path: string } }>(
    '/api/desktop/targets/:targetId/directories',
    { schema: { querystring: directoryQuery } },
    async (request, reply) =>
      withRequestSignal(reply, signal =>
        asApp(request, context => sessions.directories(context, request.query.path, signal)),
      ),
  )
  app.post<{ Params: TargetParams; Body: CreateForm }>(
    '/api/desktop/targets/:targetId/sessions',
    { schema: { body: createForm } },
    async (request, reply) => {
      const { form, requestId } = request.body
      const input = newSession(form)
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
  app.get<{ Params: SessionParams }>(
    '/api/desktop/targets/:targetId/sessions/:sessionId/form',
    async (request, reply) =>
      withRequestSignal(reply, signal =>
        asApp(request, async context => editSessionForm(await sessions.get(context, request.params.sessionId, signal))),
      ),
  )
  // Save Edit session's form, or its source, against the revision the form showed.
  app.patch<{ Params: SessionParams; Body: SaveForm }>(
    '/api/desktop/targets/:targetId/sessions/:sessionId',
    { schema: { body: saveForm } },
    async request =>
      asApp(request, async context => {
        const { sessionId } = request.params
        const settings = savedSettings(request.body)
        const current = await sessions.get(context, sessionId)
        if (current.config.revision !== request.body.revision)
          throw new AppError(
            'This session changed since you opened Edit session. Open it again to see the change.',
            409,
          )
        const { update, restart } = settingsChange(current, settings)
        const saved = update ? await updateSession(services, context, sessionId, update) : current
        return saveResult(saved, restart)
      }),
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
