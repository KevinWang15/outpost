import { imageHeader, placementSequence, removeImageSequence } from '../shared/inlineImages'
import type { InlineImageStore } from './inlineImages'

const maxEncoded = 4 * 1024 * 1024
const maxPixels = 4 * 1024 * 1024
const maxImages = 64

interface Upload {
  id: string
  cols: number
  rows: number
  chunks: string[]
  size: number
}

/** Direct PNG previews emitted by Codex and Kimi. Keep protocol IDs scoped
 * to the PTY and let both viewers display the same retained image. */
export class KittyImages {
  private upload?: Upload
  private images = new Map<string, { id: string; cols: number; rows: number }>()

  constructor(private store: InlineImageStore) {}

  rewrite(body: string): string {
    if (body.length > 8192) return ''
    const split = body.indexOf(';')
    const header = split < 0 ? body : body.slice(0, split)
    const fields = new Map(header.split(',').map(pair => pair.split('=', 2) as [string, string]))
    const id = fields.get('i') ?? ''
    const action = fields.get('a')
    if (action === 'd') {
      const deletion = fields.get('d') ?? 'a'
      if (deletion === 'a' || deletion === 'A') {
        if (deletion === 'A') {
          this.images.clear()
          this.upload = undefined
        }
        return removeImageSequence()
      }
      if (deletion === 'i' || deletion === 'I') {
        const image = this.images.get(id)
        if (deletion === 'I') {
          this.images.delete(id)
          if (this.upload?.id === id) this.upload = undefined
        }
        return image ? removeImageSequence(image.id) : ''
      }
      return ''
    }
    if (action === 'p') {
      const image = this.images.get(id)
      if (!image || fields.get('C') !== '1') return ''
      const cols = cells(fields.get('c')) || image.cols
      const rows = cells(fields.get('r')) || image.rows
      return removeImageSequence(image.id) + placementSequence({ id: image.id, cols, rows, fixed: true })
    }
    if (action === 'T') {
      this.upload = undefined
      const cols = cells(fields.get('c')),
        rows = cells(fields.get('r'))
      if (
        !/^[1-9]\d{0,9}$/.test(id) ||
        !cols ||
        !rows ||
        fields.get('f') !== '100' ||
        (fields.get('t') ?? 'd') !== 'd' ||
        fields.has('o') ||
        fields.get('C') !== '1' ||
        fields.has('U')
      )
        return ''
      this.upload = { id, cols, rows, chunks: [], size: 0 }
    } else if (action !== undefined) return ''
    const upload = this.upload
    if (!upload || (id && id !== upload.id)) return ''
    const data = split < 0 ? '' : body.slice(split + 1)
    const more = fields.get('m') ?? '0'
    if (
      upload.size + data.length > maxEncoded ||
      upload.chunks.length >= 2048 ||
      (more === '1' && !data) ||
      !/^[A-Za-z0-9+/]*={0,2}$/.test(data) ||
      (more !== '0' && more !== '1')
    ) {
      this.upload = undefined
      return ''
    }
    upload.chunks.push(data)
    upload.size += data.length
    if (more === '1') return ''
    this.upload = undefined
    const bytes = Buffer.from(upload.chunks.join(''), 'base64')
    const png = imageHeader(bytes)
    if (png?.mime !== 'image/png' || png.width * png.height > maxPixels) return ''

    const image = { id: this.store.add(bytes, png.mime, upload.id), cols: upload.cols, rows: upload.rows }
    const previous = this.images.get(upload.id)
    let output = previous ? removeImageSequence(previous.id) : ''
    this.images.delete(upload.id)
    this.images.set(upload.id, image)
    if (this.images.size > maxImages) {
      const oldest = this.images.keys().next().value!
      output += removeImageSequence(this.images.get(oldest)!.id)
      this.images.delete(oldest)
    }
    return output + placementSequence({ ...image, fixed: true })
  }
}

function cells(value?: string) {
  return /^[1-9]\d{0,2}$/.test(value ?? '') ? Number(value) : 0
}
