import { windowsDriveRoot } from '../../shared/machinePath'
import { maxUploadBytes, parseSessionFile, sessionFileName, type SessionFile } from '../../shared/sessionFiles'
import { shellWord } from '../../shared/shell'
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
      const { id } = await client.api<{ id: string }>(base + '/uploads', 'POST', { name, size }, signal)
      active = `${base}/uploads/${encodeURIComponent(id)}`
      for (let offset = 0; ;) {
        const end = Math.min(size, offset + partSize)
        const reply = await put(client, `${active}?offset=${offset}`, file.slice(offset, end), signal)
        if (reply.offset !== end) throw new Error('Unexpected upload position.')
        progress(end)
        if (end === size) {
          const result = reply.stored
          if (!result?.path) throw new Error('Missing uploaded file path.')
          stored.push(parseSessionFile(result.file).id)
          remote.push(result.path)
          active = undefined
          break
        }
        offset = end
      }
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
