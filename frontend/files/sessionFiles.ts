import { SessionFileCache } from '../../shared/sessionFileCache'
import { previewKind, previewLimit, type SessionFile } from '../../shared/sessionFiles'

interface SessionFileSource {
  readFile(file: SessionFile, signal: AbortSignal): Promise<Blob>
  listFiles(signal: AbortSignal): Promise<SessionFile[]>
  removeFile(id: string, signal: AbortSignal): Promise<void>
  /** Let the browser stream downloads to disk outside the preview cache. */
  downloadUrl(file: SessionFile): string | Promise<string>
  /** A short-lived URL a preview frame loads an HTML or PDF file from. */
  viewFile(file: SessionFile): Promise<string>
}

export function fileSize(bytes: number) {
  if (bytes < 1024) return `${bytes} B`
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`
  return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`
}

export class SessionFiles {
  private originals: SessionFileCache
  readonly thumbnails: SessionFileCache
  readonly list: (signal: AbortSignal) => Promise<SessionFile[]>
  readonly remove: (id: string, signal: AbortSignal) => Promise<void>
  readonly view: (file: SessionFile) => Promise<string>

  constructor(private readonly source: SessionFileSource) {
    this.originals = new SessionFileCache(source.readFile)
    this.list = source.listFiles
    this.view = file => source.viewFile(file)
    this.remove = async (id, signal) => {
      await source.removeFile(id, signal)
      this.originals.remove(id)
      this.thumbnails.remove(id)
    }
    this.thumbnails = new SessionFileCache(
      async (file, signal) => {
        const blob = await this.read(file)
        signal.throwIfAborted()
        const bitmap = await createImageBitmap(blob)
        try {
          const scale = Math.min(1, 88 / Math.max(bitmap.width, bitmap.height))
          const canvas = document.createElement('canvas')
          canvas.width = Math.max(1, Math.round(bitmap.width * scale))
          canvas.height = Math.max(1, Math.round(bitmap.height * scale))
          const context = canvas.getContext('2d')
          if (!context) throw new Error('Image preview is unavailable.')
          context.drawImage(bitmap, 0, 0, canvas.width, canvas.height)
          return await new Promise<Blob>((resolve, reject) =>
            canvas.toBlob(
              value => (value ? resolve(value) : reject(new Error('Could not create a thumbnail.'))),
              'image/png',
            ),
          )
        } finally {
          bitmap.close()
        }
      },
      4 * 1024 * 1024,
    )
  }

  async read(file: SessionFile) {
    const kind = previewKind(file)
    if (!kind || file.size > previewLimit(kind)) throw new Error('This file cannot be previewed.')
    return this.originals.read(file)
  }

  async download(file: SessionFile) {
    const link = document.createElement('a')
    link.href = await this.source.downloadUrl(file)
    link.download = file.name
    document.body.append(link)
    link.click()
    link.remove()
  }

  retain(files: SessionFile[]) {
    this.originals.retain(files)
    this.thumbnails.retain(files)
  }

  clear() {
    this.originals.clear()
    this.thumbnails.clear()
  }
}
