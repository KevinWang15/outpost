// Inline images in Outpost terminals.
//
// The machine turns each image into a placement, `OSC 7502 ; ID ; COLUMNS ; ROWS`,
// with a size in cells it decides once. The machine's own grid and every viewer
// apply the same placement: the image's cells carry an `outpost-image:` link
// that names the tile they show. iTerm2 placements move the cursor. Kitty previews
// leave the cursor in place and can be removed by ID. Viewers fetch the bytes by ID, so a restored screen
// shows its images again, and redraws that resend an image cost nothing more.
import type { ImageMediaType } from './images'

export const inlineImageOsc = 7502
/** Cell size (in pixels) assumed when sizing images, and reported to programs that ask. */
export const referenceCell = { width: 9, height: 18 } as const

export interface InlineImageCrop {
  y: number
  h: number
}

export interface InlinePlacement {
  id: string
  cols: number
  rows: number
  fixed?: true
  crop?: InlineImageCrop
}

export type InlineImageRemove = { scope: 'visible' } | { scope: 'id'; id: string }

export type InlineImageCommand =
  { kind: 'place'; placement: InlinePlacement } | { kind: 'remove'; remove: InlineImageRemove }

export const inlineImageId = (id: unknown): id is string => typeof id === 'string' && /^[0-9a-f]{32}$/.test(id)

function parseCrop(yText: string | undefined, hText: string | undefined): InlineImageCrop | null {
  if (!/^\d{1,7}$/.test(yText ?? '') || !/^\d{1,7}$/.test(hText ?? '')) return null
  const y = Number(yText),
    h = Number(hText)
  if (!Number.isSafeInteger(y) || !Number.isSafeInteger(h) || h < 1) return null
  return { y, h }
}

export function parsePlacement(data: string): InlinePlacement | null {
  const parts = data.split(';')
  const [id, cols, rows, mode, yPart, hPart] = parts
  const columns = Number(cols),
    lines = Number(rows)
  if (!inlineImageId(id) || !/^\d{1,3}$/.test(cols ?? '') || !/^\d{1,3}$/.test(rows ?? '') || columns < 1 || lines < 1)
    return null
  if (parts.length === 3) return { id, cols: columns, rows: lines }
  if (parts.length === 4 && mode === 'fixed') return { id, cols: columns, rows: lines, fixed: true }
  if (parts.length === 6 && mode === 'fixed' && yPart?.startsWith('y=') && hPart?.startsWith('h=')) {
    const crop = parseCrop(yPart.slice(2), hPart.slice(2))
    return crop ? { id, cols: columns, rows: lines, fixed: true, crop } : null
  }
  return null
}

export function parseImageCommand(data: string): InlineImageCommand | null {
  if (data === 'remove') return { kind: 'remove', remove: { scope: 'visible' } }
  if (data.startsWith('remove;')) {
    const id = data.slice('remove;'.length)
    return inlineImageId(id) ? { kind: 'remove', remove: { scope: 'id', id } } : null
  }
  const placement = parsePlacement(data)
  return placement ? { kind: 'place', placement } : null
}

export const placementSequence = ({ id, cols, rows, fixed, crop }: InlinePlacement) =>
  fixed && crop
    ? `\x1b]${inlineImageOsc};${id};${cols};${rows};fixed;y=${crop.y};h=${crop.h}\x07`
    : `\x1b]${inlineImageOsc};${id};${cols};${rows}${fixed ? ';fixed' : ''}\x07`

export const removeImageSequence = (remove: InlineImageRemove = { scope: 'visible' }) =>
  remove.scope === 'id' ? `\x1b]${inlineImageOsc};remove;${remove.id}\x07` : `\x1b]${inlineImageOsc};remove\x07`

/** One row of a placed image, as the link its cells carry. */
export interface ImageTile {
  id: string
  /** The image row these cells show. */
  row: number
  /** The column of the image's left edge. */
  left: number
  cols: number
  rows: number
  fixed?: true
  crop?: InlineImageCrop
}

export const tileUri = (tile: ImageTile) =>
  tile.fixed && tile.crop
    ? `outpost-image:${tile.id}/${tile.row}/${tile.left}/${tile.cols}/${tile.rows}/fixed/${tile.crop.y}/${tile.crop.h}`
    : `outpost-image:${tile.id}/${tile.row}/${tile.left}/${tile.cols}/${tile.rows}${tile.fixed ? '/fixed' : ''}`

export function parseTileUri(uri: string): ImageTile | null {
  const match =
    /^outpost-image:([0-9a-f]{32})\/(\d{1,3})\/(\d{1,3})\/(\d{1,3})\/(\d{1,3})(\/fixed(?:\/(\d{1,7})\/(\d{1,7}))?)?$/.exec(
      uri,
    )
  if (!match) return null
  const [, id, row, left, cols, rows, fixedPart, yText, hText] = match
  const crop = yText !== undefined || hText !== undefined ? parseCrop(yText, hText) : null
  if ((yText !== undefined || hText !== undefined) && !crop) return null
  const tile: ImageTile = {
    id: id!,
    row: Number(row),
    left: Number(left),
    cols: Number(cols),
    rows: Number(rows),
    ...(fixedPart ? { fixed: true } : {}),
    ...(crop ? { crop } : {}),
  }
  return tile.row < tile.rows && tile.cols > 0 ? tile : null
}

/** The type and pixel size from an image's header, for PNG, JPEG, GIF and WebP. */
export function imageHeader(bytes: Uint8Array): { mime: ImageMediaType; width: number; height: number } | null {
  const at = (index: number) => bytes[index] ?? 0
  const be16 = (index: number) => (at(index) << 8) | at(index + 1)
  const le16 = (index: number) => at(index) | (at(index + 1) << 8)
  const be32 = (index: number) =>
    ((at(index) << 24) | (at(index + 1) << 16) | (at(index + 2) << 8) | at(index + 3)) >>> 0
  const ascii = (index: number, text: string) => [...text].every((c, i) => at(index + i) === c.charCodeAt(0))
  const sized = (mime: ImageMediaType, width: number, height: number) =>
    width > 0 && height > 0 ? { mime, width, height } : null
  if (bytes.length >= 24 && at(0) === 0x89 && ascii(1, 'PNG') && ascii(12, 'IHDR'))
    return sized('image/png', be32(16), be32(20))
  if (bytes.length >= 10 && (ascii(0, 'GIF87a') || ascii(0, 'GIF89a'))) return sized('image/gif', le16(6), le16(8))
  if (bytes.length >= 30 && ascii(0, 'RIFF') && ascii(8, 'WEBP')) {
    if (ascii(12, 'VP8 ')) return sized('image/webp', le16(26) & 0x3fff, le16(28) & 0x3fff)
    if (ascii(12, 'VP8L')) {
      const bits = at(21) | (at(22) << 8) | (at(23) << 16) | (at(24) << 24)
      return sized('image/webp', (bits & 0x3fff) + 1, ((bits >>> 14) & 0x3fff) + 1)
    }
    if (ascii(12, 'VP8X'))
      return sized(
        'image/webp',
        (at(24) | (at(25) << 8) | (at(26) << 16)) + 1,
        (at(27) | (at(28) << 8) | (at(29) << 16)) + 1,
      )
    return null
  }
  if (at(0) === 0xff && at(1) === 0xd8) {
    // Walk the segments to the first start-of-frame marker.
    let index = 2
    while (index + 9 < bytes.length) {
      if (at(index) !== 0xff) return null
      const marker = at(index + 1)
      if (marker === 0xff) {
        index++
        continue
      }
      if (marker >= 0xc0 && marker <= 0xcf && ![0xc4, 0xc8, 0xcc].includes(marker))
        return sized('image/jpeg', be16(index + 7), be16(index + 5))
      if (marker === 0xd8 || (marker >= 0xd0 && marker <= 0xd7)) {
        index += 2
        continue
      }
      index += 2 + be16(index + 2)
    }
  }
  return null
}

/** iTerm2's width or height argument: N cells, Npx, N% or auto. */
function length(spec: string | undefined, cells: number, cell: number): number | null | undefined {
  if (spec === undefined || spec === 'auto') return null
  const match = /^(\d{1,6})(px|%)?$/.exec(spec)
  if (!match) return undefined
  const value = Number(match[1])
  return match[2] === 'px' ? value : match[2] === '%' ? (cells * cell * value) / 100 : value * cell
}

/** The cells an image covers, as iTerm2 sizes it, bounded by the screen. */
export function imageBox(
  options: { width?: string; height?: string; preserveAspectRatio?: string },
  image: { width: number; height: number },
  screen: { cols: number; rows: number },
  cell: { width: number; height: number } = referenceCell,
): { cols: number; rows: number } | null {
  let width = length(options.width, screen.cols, cell.width)
  let height = length(options.height, screen.rows, cell.height)
  if (width === undefined || height === undefined || width === 0 || height === 0) return null
  const keep = options.preserveAspectRatio !== '0'
  if (width === null && height === null) [width, height] = [image.width, image.height]
  else if (height === null) height = keep ? (width! * image.height) / image.width : image.height
  else if (width === null) width = keep ? (height * image.width) / image.height : image.width
  else if (keep) {
    const scale = Math.min(width / image.width, height / image.height)
    ;[width, height] = [image.width * scale, image.height * scale]
  }
  let w = width!,
    h = height!
  const maxWidth = screen.cols * cell.width,
    maxHeight = screen.rows * cell.height
  if (w > maxWidth) [h, w] = [(h * maxWidth) / w, maxWidth]
  if (h > maxHeight) [w, h] = [(w * maxHeight) / h, maxHeight]
  const cells = (pixels: number, size: number, limit: number) =>
    Math.min(limit, Math.max(1, Math.ceil(pixels / size - 1e-6)))
  return { cols: cells(w, cell.width, screen.cols), rows: cells(h, cell.height, screen.rows) }
}

/** Where an image sits inside its cells: scaled to fit, keeping its shape, at the top left. */
export function fitImage(image: { width: number; height: number }, box: { width: number; height: number }) {
  const scale = Math.min(box.width / image.width, box.height / image.height)
  return { width: image.width * scale, height: image.height * scale }
}
