import { windowsDriveRoot } from '../../shared/machinePath'
import { maxUploadBytes, parseSessionFile, sessionFileName, type SessionFile } from '../../shared/sessionFiles'
import { shellWord } from '../../shared/shell'
import type { TerminalSocket } from '../../shared/terminal/socket'
import { ApiError, type WorkspaceClient } from '../api'

export interface UploadProgress {
  name: string
  index: number
  count: number
  sent: number
  total: number
}

export function uploadProblem(name: string, size: number) {
  if (size > maxUploadBytes) return `${name} is larger than 512 MiB.`
  if (!sessionFileName(name)) return `Outpost cannot store a file named ${name}. Rename it and try again.`
  return null
}

// The browser streams each Blob without converting the bytes to base64.
// Only this bounded part needs to be retried if a connection disappears.
const partSize = 4 * 1024 * 1024
interface Receipt {
  offset: number
  stored?: { file: SessionFile; path: string }
}

async function put(client: WorkspaceClient, url: string, part: Blob, signal: AbortSignal) {
  // Only PUTs to an existing upload are idempotent. Never replay a paste.
  for (let attempt = 0; ; attempt++) {
    signal.throwIfAborted()
    try {
      return await client.api<Receipt>(url, 'PUT', part, signal)
    } catch (error) {
      signal.throwIfAborted()
      const transient = error instanceof ApiError ? [502, 503, 504].includes(error.status) : error instanceof TypeError
      if (!transient || attempt >= 7) throw error
      const delay = AbortSignal.timeout(Math.min(1000 * 2 ** attempt, 15000))
      await new Promise<void>(resolve => {
        AbortSignal.any([signal, delay]).addEventListener('abort', () => resolve(), { once: true })
      })
    }
  }
}

/** Store the entire batch before handing paths to the original terminal. */
export async function uploadBatch(
  client: WorkspaceClient,
  socket: TerminalSocket,
  session: { id: string; sessionId: string },
  files: File[],
  signal: AbortSignal,
  report: (progress: UploadProgress) => void,
) {
  for (const file of files) {
    const problem = uploadProblem(file.name, file.size)
    if (problem) throw new Error(problem)
  }
  const base = `/targets/${encodeURIComponent(session.id)}/sessions/${encodeURIComponent(session.sessionId)}`
  const total = files.reduce((sum, file) => sum + file.size, 0)
  const stored: string[] = []
  const remote: string[] = []
  let active: string | undefined
  let done = 0
  try {
    for (const [index, file] of files.entries()) {
      const { name, size } = file
      const progress = (sent: number) => report({ name, index, count: files.length, sent: done + sent, total })
      progress(0)
      const start = await client.api<{ id: string } | { transport: 'terminal' }>(
        base + '/uploads',
        'POST',
        { name, size },
        signal,
      )
      let result: Receipt['stored']
      if ('id' in start) {
        active = `${base}/uploads/${encodeURIComponent(start.id)}`
        result = await stream(client, active, file, signal, progress)
      } else if (start.transport === 'terminal') {
        result = await socket.uploadFile(file, signal, progress)
      }
      if (!result?.path) throw new Error('Missing uploaded file path.')
      stored.push(parseSessionFile(result.file).id)
      remote.push(result.path)
      active = undefined
      done += size
    }
    signal.throwIfAborted()
    return (
      remote
        .map(path => (windowsDriveRoot.test(path) ? "'" + path.replaceAll("'", "''") + "'" : shellWord(path)))
        .join(' ') + ' '
    )
  } catch (error) {
    const remove = (url: string) => client.api(url, 'DELETE', undefined, AbortSignal.timeout(10000)).catch(() => {})
    if (active) await remove(active)
    for (const id of stored) await remove(`${base}/files/${id}`)
    throw error
  }
}

async function stream(
  client: WorkspaceClient,
  url: string,
  file: File,
  signal: AbortSignal,
  progress: (sent: number) => void,
) {
  for (let offset = 0; ;) {
    const end = Math.min(file.size, offset + partSize)
    const reply = await put(client, `${url}?offset=${offset}`, file.slice(offset, end), signal)
    if (reply.offset !== end) throw new Error('Unexpected upload position.')
    progress(end)
    if (end === file.size) return reply.stored
    offset = end
  }
}
