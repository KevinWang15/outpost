import { windowsDriveRoot } from '../machinePath'
import { maxUploadBytes, sessionFileName } from '../sessionFiles'
import { shellWord } from '../shell'
import type { TerminalSocket } from './socket'

/** A file dropped on an Outpost session, as either app reads it. */
interface UploadSource {
  name: string
  size: number
  /** Its contents, read only when its turn comes. */
  contents(): Promise<Blob>
}

/** How far an upload is: the file being sent, and bytes of the whole batch. */
export interface UploadProgress {
  name: string
  index: number
  count: number
  sent: number
  total: number
}

/** Why a file cannot be uploaded, or null. */
export function uploadProblem(name: string, size: number) {
  if (size > maxUploadBytes) return `${name} is larger than 512 MiB.`
  if (!sessionFileName(name)) return `Outpost cannot store a file named ${name}. Rename it and try again.`
  return null
}

/** Upload files dropped on an Outpost session to its machine, one after another, then
 * paste their paths there. A batch pastes all its paths or leaves nothing behind: on
 * failure or cancel, the files it already stored are removed again. */
export async function uploadBatch(
  socket: TerminalSocket,
  files: readonly UploadSource[],
  signal: AbortSignal,
  report: (progress: UploadProgress) => void,
) {
  for (const file of files) {
    const problem = uploadProblem(file.name, file.size)
    if (problem) throw new Error(problem)
  }
  const total = files.reduce((sum, file) => sum + file.size, 0)
  const stored: string[] = []
  const remote: string[] = []
  let done = 0
  let reported = 0
  try {
    for (const [index, file] of files.entries()) {
      const progress = (sent: number) => report({ name: file.name, index, count: files.length, sent, total })
      progress(done)
      const uploaded = await socket.uploadFile(file.name, await file.contents(), signal, sent => {
        // Often enough to move a progress bar, rarely enough not to flood the view.
        if (Date.now() - reported < 200) return
        reported = Date.now()
        progress(done + sent)
      })
      stored.push(uploaded.file.id)
      remote.push(uploaded.path)
      done += file.size
      progress(done)
    }
    signal.throwIfAborted()
    await socket.paste(
      remote
        .map(path => (windowsDriveRoot.test(path) ? "'" + path.replaceAll("'", "''") + "'" : shellWord(path)))
        .join(' ') + ' ',
    )
  } catch (error) {
    for (const id of stored) await socket.removeFile(id, AbortSignal.timeout(10_000)).catch(() => {})
    throw error
  }
}
