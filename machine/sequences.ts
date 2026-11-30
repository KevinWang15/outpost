import { StringDecoder } from 'node:string_decoder'

/** Room for an inline image (16 MB, base64) in one control string. */
const maxControlString = 24 * 1024 * 1024

/** Only commit complete UTF-8/VT sequences. A checkpoint can then never split
 * a parser command. This frames sequences; xterm alone interprets them. */
export class Sequences {
  private decoder = new StringDecoder('utf8')
  private pending = ''
  private state: 'text' | 'escape' | 'csi' | 'string' | 'string-escape' = 'text'
  private osc = false

  feed(bytes: Buffer): string {
    const text = this.decoder.write(bytes)
    let complete = ''
    let index = 0
    while (index < text.length) {
      if (this.state === 'string') {
        // The body of a control string: take everything up to a character that can end it.
        let end = index
        while (end < text.length) {
          const code = text.charCodeAt(end)
          if (code === 0x1b || code === 0x9c || code === 0x18 || code === 0x1a || (this.osc && code === 0x07)) break
          end++
        }
        const room = maxControlString - this.pending.length
        if (end - index > room) {
          // Cancel at the limit; what follows is ordinary output again.
          index += Math.max(0, room)
          this.cancel()
          continue
        }
        this.pending += text.slice(index, end)
        index = end
        if (index === text.length) break
      }
      const point = text.codePointAt(index)!
      const char = String.fromCodePoint(point)
      index += char.length
      this.pending += char
      const code = char.charCodeAt(0)
      // ESC ends OSC/DCS even when the following escape is not ST. Parse that
      // escape normally; otherwise a new CSI could strand the visible output.
      if (this.state === 'string-escape') this.state = 'escape'
      if (char === '\x18' || char === '\x1a') this.state = 'text'
      else if (this.state === 'string') {
        if (char === '\x1b') this.state = 'string-escape'
        else if (char === '\x9c' || (this.osc && char === '\x07')) this.state = 'text'
      } else if (char === '\x1b') this.state = 'escape'
      else if (this.state === 'escape') {
        if (char === '[') this.state = 'csi'
        else if (']PX^_'.includes(char)) {
          this.osc = char === ']'
          this.state = 'string'
        } else if (code >= 0x30 && code <= 0x7e) this.state = 'text'
      } else if (this.state === 'csi') {
        if (code >= 0x40 && code <= 0x7e) this.state = 'text'
      } else if (char === '\x9b') this.state = 'csi'
      else if ('\x90\x98\x9d\x9e\x9f'.includes(char)) {
        this.osc = char === '\x9d'
        this.state = 'string'
      }
      if (this.pending.length > maxControlString) this.cancel()
      if (this.state === 'text') {
        complete += this.pending
        this.pending = ''
      }
    }
    return complete
  }

  /** Match a terminal's bounded parser: cancel an oversized, unterminated
   * control string without retaining an unbounded output journal. */
  private cancel() {
    this.pending = '\x18'
    this.state = 'text'
  }
}
