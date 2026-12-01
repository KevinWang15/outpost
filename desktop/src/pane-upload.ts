import { openAsBlob } from 'node:fs'
import { stat } from 'node:fs/promises'
import { basename } from 'node:path'
import type { TerminalSocket } from '../../shared/terminal/socket'
import { uploadBatch, type UploadProgress, type UploadSource } from '../../shared/terminal/uploads'

export type { UploadProgress }

/** Upload files dropped on an Outpost session in Outpost Desktop, read from this
 * computer's disk, with the same batch rules as the web terminal (`uploadBatch`). */
export async function uploadFiles(
  socket: TerminalSocket,
  paths: readonly string[],
  signal: AbortSignal,
  report: (progress: UploadProgress) => void,
) {
  const files: UploadSource[] = []
  for (const path of paths) {
    const name = basename(path)
    const info = await stat(path)
    if (!info.isFile()) throw new Error(`${name} is a folder. Only files can be uploaded.`)
    files.push({ name, size: info.size, contents: () => openAsBlob(path) })
  }
  return uploadBatch(socket, files, signal, report)
}
