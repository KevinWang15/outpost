import { terminalFileChunk, validFileWrite } from '../shared/terminalFiles'
import { contentPath, StoredFile } from './files'

/** Files one terminal viewer uploads to its session, written to disk as the chunks
 * arrive, one file at a time. A partial upload is deleted when it is cancelled, when
 * it goes quiet for a minute, when another starts, or when the viewer disconnects. */
export class TerminalUploads {
  private upload?: {
    transfer: string
    name: string
    size: number
    offset: number
    stored: StoredFile
    timer: NodeJS.Timeout
  }

  constructor(private session: string) {}

  close() {
    this.discard()
  }

  private discard() {
    const upload = this.upload
    if (!upload) return
    this.upload = undefined
    clearTimeout(upload.timer)
    upload.stored.abort()
  }

  write(request: unknown) {
    if (!validFileWrite(request)) throw new Error('Invalid file chunk.')
    const chunk = Buffer.from(request.chunk, 'base64')
    if (chunk.length !== Math.min(terminalFileChunk, request.size - request.offset)) {
      this.discard()
      throw new Error('Incomplete file chunk.')
    }
    if (request.offset === 0) {
      this.discard()
      this.upload = {
        transfer: request.transfer,
        name: request.name,
        size: request.size,
        offset: 0,
        stored: new StoredFile(this.session, request.name, 'uploaded'),
        timer: setTimeout(() => this.discard(), 60_000).unref(),
      }
    }
    const upload = this.upload
    if (
      !upload ||
      upload.transfer !== request.transfer ||
      upload.name !== request.name ||
      upload.size !== request.size ||
      upload.offset !== request.offset
    )
      throw new Error('The upload changed. Upload the file again.')
    try {
      upload.stored.write(chunk)
    } catch (error) {
      this.discard()
      throw error
    }
    upload.offset += chunk.length
    upload.timer.refresh()
  }

  /** Store the finished file; answers with it and its path on this machine. */
  async commit(transfer: string) {
    const upload = this.upload
    if (!upload || upload.transfer !== transfer || upload.offset !== upload.size)
      throw new Error('This upload is incomplete or expired. Upload the file again.')
    this.upload = undefined
    clearTimeout(upload.timer)
    const file = await upload.stored.commit()
    return { file, path: contentPath(this.session, file) }
  }

  cancel(transfer: string) {
    if (this.upload?.transfer === transfer) this.discard()
  }
}
