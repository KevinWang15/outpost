import { imageProblem, maxImageBytes } from './images'
import { inlineImageId } from './inlineImages'
import { maxUploadBytes, sessionFileId, sessionFileName, type SessionFile } from './sessionFiles'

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
    request.offset <= maxUploadBytes &&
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
/** How the machine actually delivered a pasted image under the hood. */
export type ImagePasteDelivery = 'clipboard' | 'inline' | 'path'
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

/** A chunk of a file uploaded to the session, written to the machine's disk in order. */
export interface FileWrite {
  type: 'file-write'
  id: string
  transfer: string
  name: string
  size: number
  offset: number
  chunk: string
}

export function validFileWrite(value: unknown): value is FileWrite {
  if (!value || typeof value !== 'object') return false
  const request = value as FileWrite
  const bytes = Math.min(terminalFileChunk, request.size - request.offset)
  return (
    request.type === 'file-write' &&
    typeof request.id === 'string' &&
    transferId(request.transfer) &&
    sessionFileName(request.name) &&
    Number.isSafeInteger(request.size) &&
    request.size >= 0 &&
    request.size <= maxUploadBytes &&
    Number.isSafeInteger(request.offset) &&
    request.offset >= 0 &&
    request.offset % terminalFileChunk === 0 &&
    // An empty file is one empty chunk.
    (request.size === 0 ? request.offset === 0 : bytes > 0) &&
    typeof request.chunk === 'string' &&
    request.chunk.length === 4 * Math.ceil(Math.max(bytes, 0) / 3)
  )
}

/** Finish an upload: the machine stores the file and answers with it and its path. */
export interface FileCommit {
  type: 'file-commit'
  id: string
  transfer: string
}
/** Stop an upload; the machine deletes what arrived. */
export interface FileCancel {
  type: 'file-cancel'
  id: string
  transfer: string
}

export function validFileEnd(value: unknown): value is FileCommit | FileCancel {
  if (!value || typeof value !== 'object') return false
  const request = value as FileCommit | FileCancel
  return (
    (request.type === 'file-commit' || request.type === 'file-cancel') &&
    typeof request.id === 'string' &&
    transferId(request.transfer)
  )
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
