import { openAsBlob } from 'node:fs'
import { stat } from 'node:fs/promises'
import { basename } from 'node:path'
import { maxUploadBytes, sessionFileName } from '../../shared/sessionFiles'
import { shellWord } from '../../shared/shell'
import type { TerminalSocket } from '../../shared/terminal/socket'

/** How far an upload is: the file being sent, and bytes of the whole batch. */
export interface UploadProgress {
  name: string
  index: number
  count: number
  sent: number
  total: number
}

/** Upload files dropped on an Outpost session to its machine, one after another, then
 * paste their paths there. A batch pastes all its paths or leaves nothing behind: on
 * failure or cancel, the files it already stored are removed again. */
export async function uploadFiles(
  socket: TerminalSocket,
  paths: readonly string[],
  signal: AbortSignal,
  report: (progress: UploadProgress) => void,
) {
  const files: { path: string; name: string; size: number }[] = []
  for (const path of paths) {
    const name = basename(path)
    const info = await stat(path)
    if (!info.isFile()) throw new Error(`${name} is a folder. Only files can be uploaded.`)
    if (info.size > maxUploadBytes) throw new Error(`${name} is larger than 512 MiB.`)
    if (!sessionFileName(name)) throw new Error(`Outpost cannot store a file named ${name}. Rename it and try again.`)
    files.push({ path, name, size: info.size })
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
      const uploaded = await socket.uploadFile(file.name, await openAsBlob(file.path), signal, sent => {
        // Often enough to move a progress bar, rarely enough not to flood the app.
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
    await socket.paste(remote.map(shellWord).join(' ') + ' ')
  } catch (error) {
    for (const id of stored) await socket.removeFile(id, AbortSignal.timeout(10_000)).catch(() => {})
    throw error
  }
}
