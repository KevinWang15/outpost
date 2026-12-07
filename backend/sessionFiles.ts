import {
  maxSessionFileBytes,
  maxSessionFiles,
  sessionFileSizeError,
  parseSessionFile,
  type SessionFile,
} from '../shared/sessionFiles'
import { AppError } from './errors'
import type { TargetContext } from './sessions'

/** A session's files on its machine, over the machine connection. File bytes
 * travel as streams and never enter a terminal or the model's context. */
export class SessionFileClient {
  async list({ machine }: TargetContext, id: string, signal: AbortSignal): Promise<SessionFile[]> {
    const files = await machine.call<unknown>('files.list', { session: id }, { signal })
    if (!Array.isArray(files) || files.length > maxSessionFiles) throw new AppError('Invalid session file list.', 502)
    return files.map(parseSessionFile)
  }
  async remove({ machine }: TargetContext, id: string, fileId: string) {
    await machine.call('files.remove', { session: id, file: fileId })
  }
  /** Store a file sent to the session's agent. */
  async receive({ machine }: TargetContext, id: string, name: string, data: Buffer, signal: AbortSignal) {
    if (data.length > maxSessionFileBytes) throw new AppError(sessionFileSizeError, 413)
    const stream = await machine.open('file-receive', { session: id, name, size: data.length }, signal)
    return parseSessionFile(await stream.upload(data, signal))
  }
  /** A file's bytes, refused before they arrive when it is larger than `limit`. */
  async read({ machine }: TargetContext, id: string, fileId: string, signal: AbortSignal, limit = Infinity) {
    const stream = await machine.open('file-read', { session: id, file: fileId }, signal)
    const listeners = new AbortController()
    try {
      signal.throwIfAborted()
      const file = parseSessionFile(stream.opened)
      if (file.size > limit) throw new AppError('This file is too large to preview.', 413)
      const parts: Buffer[] = []
      let size = 0
      await new Promise<void>((resolve, reject) => {
        signal.addEventListener('abort', () => reject(new AppError('The download was cancelled.', 499)), {
          signal: listeners.signal,
        })
        stream.onData(chunk => {
          size += chunk.length
          if (size > file.size) return reject(new AppError('Session file exceeds its declared size.', 502))
          parts.push(chunk)
        })
        stream.onClose(error => (error ? reject(error) : resolve()))
      })
      if (size !== file.size) throw new AppError('Session file transfer was incomplete.', 502)
      return { file, bytes: Buffer.concat(parts, size) }
    } finally {
      listeners.abort()
      stream.end()
    }
  }
}
