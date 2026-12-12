import Type, { type Static } from 'typebox'
import { Value } from 'typebox/value'
import previews from '../shared-data/filePreviews.json' with { type: 'json' }
import { imageMediaTypes, maxImageBytes } from './images'

/** Session files are immutable snapshots, owned by one managed session: files
 * its agent published, files sent to it in a message, and files uploaded to it
 * from a terminal. */
export const maxSessionFileBytes = 256 * 1024 * 1024
export const sessionFileSizeError = `Files must be at most ${maxSessionFileBytes / 1024 / 1024} MiB.`
/** A file uploaded from a terminal is written to disk as it arrives, so it may be larger. */
export const maxUploadBytes = 512 * 1024 * 1024
export const maxSessionFiles = 100
const sessionFileSources = ['published', 'received', 'uploaded'] as const
export const fileIdPattern = /^[a-f0-9]{32}$/
export const sessionFileSchema = Type.Object(
  {
    id: Type.String({ pattern: fileIdPattern.source }),
    name: Type.String({ minLength: 1, maxLength: 240, pattern: '^(?!\\.{1,2}$)[^\\u0000-\\u001f\\u007f/\\\\]+$' }),
    createdAt: Type.String(),
    size: Type.Integer({ minimum: 0, maximum: Number.MAX_SAFE_INTEGER }),
    mediaType: Type.Enum(['application/octet-stream', ...imageMediaTypes]),
    source: Type.Enum(sessionFileSources),
  },
  { additionalProperties: false },
)
export type SessionFile = Static<typeof sessionFileSchema>

export const sessionFileId = (id: unknown): id is string => typeof id === 'string' && fileIdPattern.test(id)
/** The stored media type, by signature:
 * only passive raster formats are previewed; everything else is bytes. */
export function sniffMediaType(prefix: Uint8Array) {
  const starts = (...bytes: number[]) => bytes.every((byte, index) => prefix[index] === byte)
  const ascii = (from: number, text: string) => [...text].every((c, i) => prefix[from + i] === c.charCodeAt(0))
  if (starts(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a)) return 'image/png'
  if (starts(0xff, 0xd8, 0xff)) return 'image/jpeg'
  if (ascii(0, 'GIF87a') || ascii(0, 'GIF89a')) return 'image/gif'
  if (ascii(0, 'RIFF') && ascii(8, 'WEBP')) return 'image/webp'
  return 'application/octet-stream'
}
export const previewImage = (file: SessionFile) =>
  file.size <= maxImageBytes && (imageMediaTypes as readonly string[]).includes(file.mediaType)

/** How the file viewer shows a file: a raster image by its stored type, a document
 * by its name. The stored type stays the bytes' own; previews never change it. */
export type PreviewKind = 'image' | 'markdown' | 'text' | 'pdf' | 'html'
const extensions = previews.extensions as Record<string, Exclude<PreviewKind, 'image'>>
export function previewKind(file: Pick<SessionFile, 'name' | 'mediaType'>): PreviewKind | null {
  if ((imageMediaTypes as readonly string[]).includes(file.mediaType)) return 'image'
  const extension = /\.([^.]+)$/.exec(file.name)?.[1]?.toLowerCase()
  return extension && Object.hasOwn(extensions, extension) ? extensions[extension] : null
}
/** Text is laid out in the viewer; pages render in the system's web view. */
export function previewLimit(kind: PreviewKind) {
  if (kind === 'image') return maxImageBytes
  return kind === 'markdown' || kind === 'text' ? previews.maxTextBytes : previews.maxPageBytes
}

/** A filename the target store accepts: no directories or control characters. */
export const sessionFileName = (name: unknown): name is string =>
  typeof name === 'string' &&
  name !== '' &&
  name !== '.' &&
  name !== '..' &&
  new TextEncoder().encode(name).length <= 240 &&
  ![...name].some(c => c.charCodeAt(0) < 32 || c.charCodeAt(0) === 127 || c === '/' || c === '\\')

export function parseSessionFile(value: unknown): SessionFile {
  if (
    !Value.Check(sessionFileSchema, value) ||
    !sessionFileName(value.name) ||
    !Number.isFinite(Date.parse(value.createdAt))
  )
    throw new Error('Invalid session file metadata.')
  return value
}
