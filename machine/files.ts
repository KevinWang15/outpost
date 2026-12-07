// A session's files, in both directions: files its agent published and files
// sent to it in messages. Each is `<id>/metadata.json` beside
// `<id>/content/<name>`, so the agent's own tools see the real filename.
import type * as acp from '@agentclientprotocol/sdk'
import { open } from 'node:fs/promises'
import { pathToFileURL } from 'node:url'
import { terminalFileChunk } from '../shared/terminalFiles'
import { randomUUID } from 'node:crypto'
import {
  closeSync,
  fstatSync,
  fsyncSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readdirSync,
  readFileSync,
  readSync,
  renameSync,
  rmSync,
  statSync,
  writeFileSync,
  writeSync,
} from 'node:fs'
import { basename, isAbsolute, join } from 'node:path'
import {
  maxSessionFileBytes,
  sessionFileSizeError,
  maxSessionFiles,
  maxUploadBytes,
  parseSessionFile,
  previewImage,
  sessionFileId,
  sessionFileName,
  sniffMediaType,
  type SessionFile,
} from '../shared/sessionFiles'
import { imageExtensions, maxImageBytes } from '../shared/images'
import { readRegistry, RegistryError, session as findSession } from './registry'
import { locked, statePath, syncDirectory, writeFile } from './state'

const maxTotalBytes = 2 * 1024 * 1024 * 1024

export const filesDirectory = (session: string) => statePath('files', session)
export const contentPath = (session: string, file: SessionFile) =>
  join(filesDirectory(session), file.id, 'content', file.name)

export function listFiles(session: string): SessionFile[] {
  let names: string[]
  try {
    names = readdirSync(filesDirectory(session))
  } catch {
    return []
  }
  const files: SessionFile[] = []
  for (const name of names.filter(sessionFileId))
    try {
      files.push(
        parseSessionFile(JSON.parse(readFileSync(join(filesDirectory(session), name, 'metadata.json'), 'utf8'))),
      )
    } catch {
      /* Removed concurrently; the next list reflects it. */
    }
  return files.sort((a, b) => b.createdAt.localeCompare(a.createdAt) || b.id.localeCompare(a.id))
}

/** A file being written; nothing appears until `commit`. */
export class StoredFile {
  private temporary: string
  private descriptor: number
  private size = 0
  private prefix = Buffer.alloc(0)
  constructor(
    private session: string,
    private name: string,
    private source: SessionFile['source'],
  ) {
    findSession(readRegistry(), session)
    if (!sessionFileName(name))
      throw new RegistryError(
        'Provide a filename without directories or control characters (240 UTF-8 bytes maximum).',
        400,
      )
    mkdirSync(filesDirectory(session), { recursive: true, mode: 0o700 })
    this.temporary = mkdtempSync(join(filesDirectory(session), '.storing-'))
    mkdirSync(join(this.temporary, 'content'), { mode: 0o700 })
    this.descriptor = openSync(join(this.temporary, 'content', name), 'wx', 0o600)
  }
  write(data: Buffer) {
    this.size += data.length
    if (this.source === 'uploaded' ? this.size > maxUploadBytes : this.size > maxSessionFileBytes)
      throw new RegistryError(
        this.source === 'uploaded' ? 'Uploads must be at most 512 MiB.' : sessionFileSizeError,
        413,
      )
    if (this.prefix.length < 16) this.prefix = Buffer.concat([this.prefix, data.subarray(0, 16)])
    writeSync(this.descriptor, data)
  }
  private close() {
    if (this.descriptor === -1) return
    const descriptor = this.descriptor
    this.descriptor = -1
    closeSync(descriptor)
  }
  async commit(): Promise<SessionFile> {
    try {
      fsyncSync(this.descriptor)
      this.close()
      const file: SessionFile = {
        id: randomUUID().replace(/-/g, ''),
        name: this.name,
        size: this.size,
        createdAt: new Date().toISOString(),
        mediaType: sniffMediaType(this.prefix),
        source: this.source,
      }
      writeFileSync(join(this.temporary, 'metadata.json'), JSON.stringify(file), { mode: 0o600, flag: 'wx' })
      syncDirectory(join(this.temporary, 'content'))
      syncDirectory(this.temporary)
      await locked(`files-${this.session}`, () => {
        findSession(readRegistry(), this.session)
        const files = listFiles(this.session)
        if (
          files.length >= maxSessionFiles ||
          files.reduce((sum, item) => sum + item.size, 0) + file.size > maxTotalBytes
        )
          throw new RegistryError(
            'Session file storage is full (100 files / 2 GiB). Remove files in Files before adding more.',
          )
        renameSync(this.temporary, join(filesDirectory(this.session), file.id))
        syncDirectory(filesDirectory(this.session))
      })
      return file
    } finally {
      this.abort()
    }
  }
  abort() {
    try {
      this.close()
    } finally {
      rmSync(this.temporary, { recursive: true, force: true })
    }
  }
}

/** The agent shares a file from its filesystem: a snapshot, so a source changed
 * or deleted later cannot change the stored file. */
export async function publish(session: string, path: unknown, name?: unknown) {
  if (typeof path !== 'string' || !path || path.length > 4096) throw new RegistryError('Provide a file path', 400)
  if (!isAbsolute(path)) throw new RegistryError('Use an absolute path for the file to publish', 400)
  const before = statSync(path)
  if (!before.isFile()) throw new RegistryError('Only regular files can be published', 400)
  if (before.size > maxSessionFileBytes) throw new RegistryError(sessionFileSizeError, 413)
  const stored = new StoredFile(session, typeof name === 'string' ? name : basename(path), 'published')
  try {
    const descriptor = openSync(path, 'r')
    try {
      const block = Buffer.alloc(64 * 1024)
      for (let read; (read = readSync(descriptor, block)) > 0;) stored.write(Buffer.from(block.subarray(0, read)))
      const after = fstatSync(descriptor)
      if (after.size !== before.size || after.mtimeMs !== before.mtimeMs)
        throw new RegistryError('File changed while publishing. Finish writing it and retry.')
    } finally {
      closeSync(descriptor)
    }
  } catch (error) {
    stored.abort()
    throw error
  }
  return stored.commit()
}

export function readFile(session: string, id: unknown) {
  if (!sessionFileId(id)) throw new RegistryError('Invalid session file ID.', 400)
  let file: SessionFile
  try {
    file = parseSessionFile(JSON.parse(readFileSync(join(filesDirectory(session), id, 'metadata.json'), 'utf8')))
  } catch {
    throw new RegistryError('Session file not found', 404)
  }
  const path = contentPath(session, file)
  if (statSync(path).size !== file.size) throw new RegistryError('The stored file is incomplete.', 500)
  return { file, path }
}

/** A prompt's link to one stored session file, as Chat shows it and the agent's own
 * tools read it. Throws when the file is no longer there. */
export function fileLink(session: string, id: unknown): acp.ContentBlock {
  const { file, path } = readFile(session, id)
  return {
    type: 'resource_link',
    name: file.name,
    uri: pathToFileURL(path).href,
    size: file.size,
    ...(previewImage(file) ? { mimeType: file.mediaType } : {}),
    _meta: { outpost: { file } },
  }
}

/** Read only the requested range from this session's immutable published file. */
export async function readFileChunk(session: string, fileId: string, offset: number) {
  const { file, path } = readFile(session, fileId)
  if (!Number.isSafeInteger(offset) || offset < 0 || offset > file.size)
    throw new RegistryError('Invalid session file offset.', 400)
  const handle = await open(path, 'r')
  try {
    const chunk = Buffer.alloc(Math.min(file.size - offset, terminalFileChunk))
    let filled = 0
    while (filled < chunk.length) {
      const { bytesRead } = await handle.read(chunk, filled, chunk.length - filled, offset + filled)
      if (!bytesRead) throw new RegistryError('The stored file is incomplete.', 500)
      filled += bytesRead
    }
    return chunk
  } finally {
    await handle.close()
  }
}

export function removeFile(session: string, id: unknown) {
  if (!sessionFileId(id)) throw new RegistryError('Invalid session file ID.', 400)
  return locked(`files-${session}`, () => {
    const directory = join(filesDirectory(session), id)
    // Readers never see a partly deleted file.
    const discarded = join(filesDirectory(session), `.removed-${randomUUID()}`)
    try {
      renameSync(directory, discarded)
    } catch {
      return
    }
    rmSync(discarded, { recursive: true, force: true })
  })
}

export const removeSessionFiles = (session: string) =>
  locked(`files-${session}`, () => rmSync(filesDirectory(session), { recursive: true, force: true }))

// Images pasted into a terminal: saved where the coding tool can read them by path.

let pasted = 0

/** Save a pasted image inside `directory`, keeping its newest 20 files. */
export function saveImageInDirectory(directory: string, extension: string, data: Buffer) {
  if (!Object.values(imageExtensions).includes(extension))
    throw new RegistryError('Unsupported image type. Use a PNG, JPEG, GIF, or WebP image.', 400)
  if (!data.length || data.length > maxImageBytes)
    throw new RegistryError('Images must be between 1 byte and 16 MB.', 413)
  const order = `${new Date().toISOString().replace(/[-:.]/g, '')}-${String(++pasted % 1e6).padStart(6, '0')}`
  const name = `${order}-${randomUUID().slice(0, 8)}.${extension}`
  const path = join(directory, name)
  writeFile(path, data)
  for (const stale of readdirSync(directory)
    .filter(item => !item.startsWith('.'))
    .sort()
    .slice(0, -20))
    rmSync(join(directory, stale), { force: true })
  return path
}

/** Save a pasted image, keeping each session's newest 20. Names sort by age. */
export function saveImage(session: string, extension: string, data: Buffer) {
  findSession(readRegistry(), session)
  return saveImageInDirectory(statePath('clipboard', session), extension, data)
}
