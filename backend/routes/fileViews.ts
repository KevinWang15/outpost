import type { FastifyInstance } from 'fastify'
import { uuidRegex } from '../../shared/schemas'
import previews from '../../shared/filePreviews.json' with { type: 'json' }
import { sessionFileId } from '../../shared/sessionFiles'
import type { ChatServer } from '../chat/socket'
import { AppError } from '../errors'
import { sendFileView, type FileViews } from '../fileViews'
import { transferLimiter } from '../rate-limit'
import { withRequestSignal } from '../request'
import type { Services } from '../services'

/** Preview frames for HTML and PDF session files: the web terminal asks for a
 * view URL with the page's sign-in (Chat asks with its grant, in its routes),
 * and the frame loads it. */
export function fileViewRoutes(app: FastifyInstance, services: Services, chat: ChatServer, views: FileViews) {
  type Params = { targetId: string; sessionId: string; fileId: string }
  app.post<{ Params: Params }>('/api/targets/:targetId/sessions/:sessionId/files/:fileId/view', async request => {
    const { targetId, sessionId, fileId } = request.params
    if (!uuidRegex.test(sessionId)) throw new AppError('Invalid session.')
    if (!sessionFileId(fileId)) throw new AppError('Invalid session file ID.')
    const { owner } = await services.context(request, targetId)
    return views.url(owner, { targetId, sessionId, fileId })
  })

  const acquire = transferLimiter(2, 4, 'Too many previews at once. Try again shortly.')
  app.get<{ Params: { token: string } }>('/api/file-views/:token', (request, reply) =>
    withRequestSignal(reply, async signal => {
      const view = views.open(request.params.token)
      if (!view || !services.active(view.owner)) throw new AppError('This preview expired. Open the file again.', 401)
      const release = acquire(view.owner.userId)
      try {
        const { file } = view
        const { file: stored, bytes } =
          'channelId' in file
            ? await chat.hub.readChannelFile(view.owner, file.channelId, file.fileId, previews.maxPageBytes)
            : await services.files.read(
                await services.resolve(view.owner, file.targetId),
                file.sessionId,
                file.fileId,
                signal,
                previews.maxPageBytes,
              )
        reply.raw.once('close', release)
        return sendFileView(reply, stored, bytes)
      } catch (error) {
        release()
        throw error
      }
    }),
  )
}
