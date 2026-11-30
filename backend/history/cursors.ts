import { createHmac, randomBytes, timingSafeEqual } from 'node:crypto'
import type { DatabaseSync } from 'node:sqlite'

/** A signature of 9 bytes (72 bits): far beyond guessing, and short to copy. */
const tagBytes = 9

/**
 * History cursors, short enough for a model to copy back exactly: the message's ID
 * and a truncated HMAC, `271901.atrPmlTEMAF8Y`. Message IDs are never reused, so an
 * ID whose message was replaced is simply gone. Each index database has its own
 * random key bound into the signature, so a cursor from an index that was removed
 * and rebuilt, whose IDs start again, is refused rather than read as another message.
 */
export class HistoryCursors {
  private readonly index: string

  constructor(
    private readonly secret: string,
    db: DatabaseSync,
  ) {
    db.prepare("INSERT OR IGNORE INTO settings VALUES('cursor_key',?)").run(randomBytes(16).toString('hex'))
    this.index = String(db.prepare("SELECT value FROM settings WHERE key='cursor_key'").get()!.value)
  }

  private tag(id: number) {
    return createHmac('sha256', this.secret)
      .update(`history-cursor:${this.index}:${id}`)
      .digest()
      .subarray(0, tagBytes)
      .toString('base64url')
  }

  seal(id: number) {
    return `${id}.${this.tag(id)}`
  }

  /** The message ID of a cursor this index signed, or null. */
  open(cursor: unknown): number | null {
    if (typeof cursor !== 'string') return null
    const match = /^([1-9]\d{0,14})\.([A-Za-z0-9_-]{12})$/.exec(cursor.trim())
    if (!match) return null
    const id = Number(match[1])
    if (!Number.isSafeInteger(id)) return null
    const expected = Buffer.from(this.tag(id)),
      provided = Buffer.from(match[2])
    return timingSafeEqual(expected, provided) ? id : null
  }
}
