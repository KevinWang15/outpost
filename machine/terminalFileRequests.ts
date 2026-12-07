import type { HarnessImagePaste } from '../shared/harnesses'
import { sessionFileId } from '../shared/sessionFiles'
import {
  validFileEnd,
  validFileRead,
  validImagePaste,
  validInlineImageRead,
  type ImagePaste,
  type ImagePasteDelivery,
  type ImagePasteMode,
} from '../shared/terminalFiles'
import { listFiles, readFileChunk, removeFile } from './files'
import type { InlineImageStore } from './inlineImages'
import { TerminalImages, type TerminalImage } from './terminalImages'
import { TerminalUploads } from './terminalUploads'

export interface TerminalClipboard {
  paste(image: TerminalImage, signal: AbortSignal, sendKey: () => void): Promise<boolean>
}

/** Deliver a pasted image using the harness's declared strategy:
 * - explicit `path` mode always saves the image and pastes its file path;
 * - `'clipboard'` harnesses try the session clipboard first and fall back to a
 *   saved file path when clipboard delivery is unavailable or declines;
 * - `'path'` harnesses paste the saved file path directly.
 * Operational errors (tool exited, message delivery in flight, busy clipboard,
 * or cancellation) always fail without writing into PTY input. */
export async function pasteTerminalImage(
  image: TerminalImage,
  mode: ImagePasteMode,
  signal: AbortSignal,
  options: {
    strategy?: HarnessImagePaste
    exited: () => boolean
    held: () => boolean
    clipboard: TerminalClipboard | null
    sendKey: () => void
    pastePath: (image: TerminalImage) => void
  },
): Promise<ImagePasteDelivery> {
  const strategy = options.strategy ?? 'clipboard'
  const deliverPath = (): ImagePasteDelivery => {
    signal.throwIfAborted()
    if (options.exited()) throw new Error('The coding tool exited.')
    if (options.held()) throw new Error('The agent is receiving a message. Paste again in a moment.')
    options.pastePath(image)
    return 'path'
  }
  signal.throwIfAborted()
  if (options.exited()) throw new Error('The coding tool exited.')
  if (strategy === 'none') throw new Error('This coding tool does not accept terminal image pastes.')
  if (mode === 'path' || strategy === 'path' || !options.clipboard) return deliverPath()
  const delivered = await options.clipboard.paste(image, signal, () => {
    if (options.exited()) throw new Error('The coding tool exited.')
    if (options.held()) throw new Error('The agent is receiving a message. Paste again in a moment.')
    options.sendKey()
  })
  return delivered ? 'clipboard' : deliverPath()
}

/** File and clipboard requests have the same limits on every terminal attachment. */
export class TerminalFileRequests {
  private images = new TerminalImages()
  private uploads: TerminalUploads
  private lifetime = new AbortController()
  private reads = 0
  constructor(
    private session: string,
    private send: (message: object) => void,
    private changed: () => void,
    private paste: (
      image: TerminalImage,
      mode: ImagePasteMode,
      signal: AbortSignal,
    ) => ImagePasteDelivery | void | Promise<ImagePasteDelivery | void>,
    private inline?: InlineImageStore,
  ) {
    this.uploads = new TerminalUploads(session)
  }

  close() {
    this.lifetime.abort()
    this.images.close()
    this.uploads.close()
  }

  handle(message: Record<string, unknown>) {
    const { type, id } = message
    const ok = (data?: object) => this.send({ type: 'result', id, ok: true, ...data })
    const fail = (message: string) => this.send({ type: 'result', id, ok: false, message })
    switch (type) {
      case 'image-write':
        try {
          this.images.write(message)
          ok()
        } catch (error) {
          fail((error as Error).message)
        }
        break
      case 'image-paste': {
        const request = message as unknown as ImagePaste
        if (!validImagePaste(request)) {
          fail('Invalid image paste.')
          break
        }
        void this.images
          .paste(request.transfer, image => this.paste(image, request.mode, this.lifetime.signal))
          .then(
            delivery => ok({ mode: request.mode, ...(delivery ? { delivery } : {}) }),
            error => fail((error as Error).message),
          )
        break
      }
      case 'file-write':
        try {
          this.uploads.write(message)
          ok()
        } catch (error) {
          fail((error as Error).message)
        }
        break
      case 'file-commit':
        if (!validFileEnd(message)) {
          fail('Invalid upload.')
          break
        }
        void this.uploads.commit(message.transfer).then(
          ({ file, path }) => {
            this.changed()
            ok({ file, path })
          },
          error => fail((error as Error).message),
        )
        break
      case 'file-cancel':
        if (!validFileEnd(message)) {
          fail('Invalid upload.')
          break
        }
        this.uploads.cancel(message.transfer)
        ok()
        break
      case 'file-list':
        ok({ files: listFiles(this.session) })
        break
      case 'file-remove':
        if (!sessionFileId(message.file)) throw new Error('Invalid session file ID.')
        void removeFile(this.session, message.file).then(
          () => {
            this.changed()
            ok()
          },
          () => fail('Could not remove the session file.'),
        )
        break
      case 'file-read':
        if (!validFileRead(message) || typeof id !== 'string' || id.length > 80)
          throw new Error('Invalid session file request')
        if (this.reads >= 4) {
          fail('Too many concurrent file reads.')
          break
        }
        this.reads++
        void readFileChunk(this.session, message.file, message.offset)
          .then(
            chunk => ok({ chunk: chunk.toString('base64') }),
            () => fail('Could not read the session file.'),
          )
          .finally(() => this.reads--)
        break
      case 'image-read': {
        if (!validInlineImageRead(message) || message.id.length > 80) throw new Error('Invalid inline image request')
        const part = this.inline?.read(message.image, message.offset)
        if (part) ok({ chunk: part.chunk.toString('base64'), size: part.size, mime: part.mime })
        else fail('This image is no longer available.')
        break
      }
      default:
        return false
    }
    return true
  }
}
