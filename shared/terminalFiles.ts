import { imageProblem, maxImageBytes } from './images'
import { inlineImageId } from './inlineImages'
import { maxSessionFileBytes, sessionFileId, type SessionFile } from './sessionFiles'

// Small chunks leave room for terminal output and bound memory use on the server and machine.
export const terminalFileChunk = 64 * 1024

export interface FileRead {
  type: 'file-read'
  id: string
  file: string
  offset: number
}

export function validFileRead(value: unknown): value is FileRead {
  if (!value || typeof value !== 'object') return false
  const request = value as FileRead
  return (
    request.type === 'file-read' &&
    typeof request.id === 'string' &&
    sessionFileId(request.file) &&
    Number.isSafeInteger(request.offset) &&
    request.offset >= 0 &&
    request.offset <= maxSessionFileBytes &&
    request.offset % terminalFileChunk === 0
  )
}

/** A chunk of an image the terminal shows inline (see shared/inlineImages.ts). */
export interface InlineImageRead {
  type: 'image-read'
  id: string
  image: string
  offset: number
}

export function validInlineImageRead(value: unknown): value is InlineImageRead {
  if (!value || typeof value !== 'object') return false
  const request = value as InlineImageRead
  return (
    request.type === 'image-read' &&
    typeof request.id === 'string' &&
    inlineImageId(request.image) &&
    Number.isSafeInteger(request.offset) &&
    request.offset >= 0 &&
    request.offset < maxImageBytes &&
    request.offset % terminalFileChunk === 0
  )
}

export type TerminalFileReader = (
  file: SessionFile,
  signal: AbortSignal,
  progress?: (received: number) => void,
) => Promise<Blob>

export type ImagePasteMode = 'attachment' | 'path'
export interface ImagePaste {
  type: 'image-paste'
  id: string
  transfer: string
  mode: ImagePasteMode
}

const transferId = (id: unknown) => typeof id === 'string' && /^[a-zA-Z0-9_-]{1,80}$/.test(id)

export function validImagePaste(request: ImagePaste) {
  return transferId(request.transfer) && (request.mode === 'attachment' || request.mode === 'path')
}

export interface ImageWrite {
  type: 'image-write'
  id: string
  transfer: string
  mime: string
  size: number
  offset: number
  chunk: string
}

export function validImageWrite(value: unknown): value is ImageWrite {
  if (!value || typeof value !== 'object') return false
  const request = value as ImageWrite
  const bytes = Math.min(terminalFileChunk, request.size - request.offset)
  return (
    request.type === 'image-write' &&
    typeof request.id === 'string' &&
    transferId(request.transfer) &&
    !imageProblem({ type: request.mime, size: request.size }) &&
    Number.isSafeInteger(request.offset) &&
    request.offset >= 0 &&
    request.offset % terminalFileChunk === 0 &&
    bytes > 0 &&
    typeof request.chunk === 'string' &&
    request.chunk.length === 4 * Math.ceil(bytes / 3)
  )
}
