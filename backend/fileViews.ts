import type { FastifyReply } from 'fastify'
import { previewKind, previewLimit, type SessionFile } from '../shared/sessionFiles'
import type { Owner } from './deployment'
import { AppError } from './errors'
import { Signer, text } from './signed'

/** Long enough for a frame to load and reload, short enough that a copied URL soon stops working. */
const viewLifetime = 10 * 60_000

/** The file a view URL shows: a session's on its machine, or one attached to a channel post. */
export type ViewedFile = { targetId: string; sessionId: string; fileId: string } | { channelId: string; fileId: string }

/** Signed, short-lived URLs that let a preview frame load one HTML or PDF file.
 * A frame cannot send the page's credentials, so the URL carries a grant
 * bound to the owner and that one file. */
export class FileViews {
  private signer: Signer
  constructor(secret: string) {
    this.signer = new Signer(secret, 'outpost-file-view', 2048)
  }
  url(owner: Owner, file: ViewedFile) {
    const token = this.signer.seal({ v: 1, u: owner.userId, l: owner.loginId, ...file, e: Date.now() + viewLifetime })
    return { url: `/api/file-views/${token}` }
  }
  open(token: string): { owner: Owner; file: ViewedFile } | null {
    const p = this.signer.open(token)
    if (
      p?.v !== 1 ||
      !text(p.u) ||
      !text(p.l) ||
      !text(p.fileId) ||
      !Number.isSafeInteger(p.e) ||
      (p.e as number) <= Date.now()
    )
      return null
    const owner = { userId: p.u, loginId: p.l }
    if (text(p.channelId)) return { owner, file: { channelId: p.channelId, fileId: p.fileId } }
    if (text(p.targetId) && text(p.sessionId))
      return { owner, file: { targetId: p.targetId, sessionId: p.sessionId, fileId: p.fileId } }
    return null
  }
}

/** Sandbox flags for a page: its scripts run with an opaque origin, so it cannot
 * read Outpost's cookies or storage, and it cannot navigate the page around it. */
const pageSandbox = 'allow-scripts allow-forms allow-modals allow-popups allow-popups-to-escape-sandbox'

/** An HTML page that opens links and form results in a new window, which the
 * frame hands to a browser tab, so the frame keeps showing the file. */
export function framedPage(html: Buffer): Buffer {
  const doctype = /^(?:\xef\xbb\xbf)?\s*<!doctype[^>]*>/i.exec(html.subarray(0, 1024).toString('latin1'))
  const at = doctype ? doctype[0].length : 0
  return Buffer.concat([html.subarray(0, at), Buffer.from('<base target="_blank">'), html.subarray(at)])
}

/** A session file as a page in a preview frame: HTML sandboxed, PDF for the browser's viewer. */
export function sendFileView(reply: FastifyReply, file: SessionFile, bytes: Buffer) {
  const kind = previewKind(file)
  if (kind !== 'html' && kind !== 'pdf') throw new AppError('This file has no page preview.', 415)
  if (bytes.length > previewLimit(kind)) throw new AppError('This file is too large to preview.', 413)
  const name = encodeURIComponent(file.name).replace(/['()*]/g, c => '%' + c.charCodeAt(0).toString(16))
  reply
    .header('Content-Disposition', `inline; filename*=UTF-8''${name}`)
    .header('X-Frame-Options', 'SAMEORIGIN')
    .header('Cross-Origin-Resource-Policy', 'same-origin')
  // A PDF is not a document the browser runs, and its viewer refuses a sandbox.
  if (kind === 'pdf')
    return reply.header('Content-Security-Policy', "frame-ancestors 'self'").type('application/pdf').send(bytes)
  return reply
    .header('Content-Security-Policy', `sandbox ${pageSandbox}; frame-ancestors 'self'`)
    .type('text/html; charset=utf-8')
    .send(framedPage(bytes))
}
