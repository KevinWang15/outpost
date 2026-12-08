import type { Checkpoint } from '../types/generated/Checkpoint'

const maxCheckpointChunkBytes = 64 * 1024

export interface XtermWriteTarget {
  rows: number
  reset(): void
  resize(cols: number, rows: number): void
  write(data: string, callback?: () => void): void
  refresh?(start: number, end: number): void
}

function validSize(cols: number, rows: number): boolean {
  return Number.isInteger(cols) && Number.isInteger(rows) && cols >= 2 && cols <= 400 && rows >= 2 && rows <= 200
}

function writeAsync(terminal: XtermWriteTarget, data: string): Promise<void> {
  if (!data) return Promise.resolve()
  return new Promise<void>(resolve => terminal.write(data, resolve))
}

/** Clean Checkpoint v1 receiver for xterm.js: restores normal scrollback, active & alternate
 * screens, OSC 8 hyperlinks / inline-image tiles, modes, cursor, and palette purely via
 * standard `xterm.write()` with zero xterm 6.0 packed-cell decoding. */
export class CheckpointV1Reader {
  private active = false

  constructor(private terminal: XtermWriteTarget) {}

  get restoring(): boolean {
    return this.active
  }

  reset() {
    this.active = false
  }

  async accept(part: Checkpoint): Promise<boolean> {
    if (part.phase === 'begin') {
      if (this.active) throw new Error('Unexpected terminal checkpoint begin')
      if (part.version !== 1 || !validSize(part.cols, part.rows))
        throw new Error('Unsupported terminal checkpoint')
      this.terminal.reset()
      this.terminal.resize(part.cols, part.rows)
      this.active = true
      return false
    }
    if (!this.active) throw new Error('Missing terminal checkpoint header')
    if (part.phase === 'data') {
      if (part.data.length > maxCheckpointChunkBytes) throw new Error('Checkpoint chunk exceeds limit')
      await writeAsync(this.terminal, part.data)
      return false
    }
    if (part.phase === 'end') {
      if (part.footer.length > maxCheckpointChunkBytes) throw new Error('Checkpoint footer exceeds limit')
      await writeAsync(this.terminal, part.footer)
      this.terminal.refresh?.(0, this.terminal.rows - 1)
      this.active = false
      return true
    }
    throw new Error('Invalid terminal checkpoint phase')
  }
}
