import { createHash } from 'node:crypto'
import { maxImageBytes, type ImageMediaType } from '../shared/images'
import { imageBox, imageHeader, placementSequence, type InlinePlacement } from '../shared/inlineImages'
import { terminalFileChunk } from '../shared/terminalFiles'

interface Stored {
  mime: ImageMediaType
  bytes: Buffer
  used: number
}

/** Retained image bytes across all images a session's screens still show. */
const budget = 96 * 1024 * 1024

/** The images one terminal session placed, by ID, for viewers to fetch. */
export class InlineImageStore {
  private images = new Map<string, Stored>()
  private bytes = 0
  private clock = 0

  constructor(private shown: () => Set<string>) {}

  add(bytes: Buffer, mime: ImageMediaType) {
    const id = createHash('sha256').update(bytes).digest('hex').slice(0, 32)
    const known = this.images.get(id)
    if (known) {
      known.used = ++this.clock
      return id
    }
    this.images.set(id, { mime, bytes, used: ++this.clock })
    this.bytes += bytes.length
    if (this.bytes > budget) this.trim(id)
    return id
  }

  /** Drop images no screen shows any more, then the least recently placed ones. */
  private trim(keep: string) {
    const shown = this.shown()
    const order = [...this.images].sort(
      ([a, x], [b, y]) => Number(shown.has(a)) - Number(shown.has(b)) || x.used - y.used,
    )
    for (const [id, image] of order) {
      if (this.bytes <= budget) break
      if (id === keep) continue
      this.images.delete(id)
      this.bytes -= image.bytes.length
    }
  }

  /** One chunk of an image, at a chunk-aligned offset. */
  read(id: string, offset: number) {
    const image = this.images.get(id)
    if (
      !image ||
      !Number.isSafeInteger(offset) ||
      offset < 0 ||
      offset >= image.bytes.length ||
      offset % terminalFileChunk
    )
      return null
    return {
      mime: image.mime,
      size: image.bytes.length,
      chunk: image.bytes.subarray(offset, offset + terminalFileChunk),
    }
  }
}

const imagePrefix = '\x1b]1337;File='

/** Turns each complete `OSC 1337 ; File=…` in the PTY's output into a placement
 * the machine's grid and the viewers apply alike. Other files and images Outpost
 * cannot show are removed, as iTerm2 ignores what it cannot display. */
export class InlineImageRewriter {
  /** The end of the output already passed on: a large image arrives over many
   * reads, after the cursor movement that preceded it was sent. */
  private tail = ''

  constructor(private store: InlineImageStore) {}

  rewrite(text: string, screen: { cols: number; rows: number }): string {
    if (!text.includes(imagePrefix)) {
      this.tail = (this.tail + text).slice(-32)
      return text
    }
    let out = ''
    let from = 0
    for (let start = text.indexOf(imagePrefix); start >= 0; start = text.indexOf(imagePrefix, from)) {
      const body = start + imagePrefix.length
      const bel = text.indexOf('\x07', body)
      const st = text.indexOf('\x1b\\', body)
      const end = bel >= 0 && (st < 0 || bel < st) ? bel : st
      if (end < 0) break
      const before = text.slice(from, start)
      out += before
      const preceding = from === 0 ? (this.tail + before).slice(-32) : before
      from = end + (end === bel ? 1 : 2)
      const placement = inlineImage(text.slice(body, end), preceding, screen, this.store)
      if (placement) out += placementSequence(placement)
      this.tail = ''
    }
    out += text.slice(from)
    this.tail = (this.tail + text.slice(from)).slice(-32)
    return out
  }
}

function inlineImage(
  body: string,
  before: string,
  screen: { cols: number; rows: number },
  store: InlineImageStore,
): InlinePlacement | null {
  const colon = body.indexOf(':')
  if (colon < 0 || colon > 2048) return null
  const options: Record<string, string> = {}
  for (const field of body.slice(0, colon).split(';')) {
    const equals = field.indexOf('=')
    if (equals > 0) options[field.slice(0, equals)] = field.slice(equals + 1)
  }
  if (options.inline !== '1') return null
  const data = body.slice(colon + 1)
  if (data.length > Math.ceil(maxImageBytes / 3) * 4 + 4 || !/^[A-Za-z0-9+/=\s]*$/.test(data.slice(0, 64))) return null
  const bytes = Buffer.from(data, 'base64')
  const header = imageHeader(bytes)
  if (!header || bytes.length > maxImageBytes) return null
  const box = imageBox(options, header, screen)
  if (!box) return null
  // A TUI draws an image into rows it reserved, moving up to their first row just
  // before it. When the height was left to the terminal, take the rows it reserved
  // so its layout and the image agree, within a row of the image's own height.
  const up = before.lastIndexOf('\x1b[')
  const count = up >= 0 && before.endsWith('A') ? before.slice(up + 2, -1) : null
  if (count !== null && /^\d*$/.test(count) && (options.height === undefined || options.height === 'auto')) {
    const reserved = Number(count || 1) + 1
    if (Math.abs(reserved - box.rows) <= 1 && reserved <= screen.rows) box.rows = reserved
  }
  return { id: store.add(bytes, header.mime), ...box }
}
