/**
 * Trailing-debounce + max-wait + single-flight autosave scheduler.
 *
 * Guarantees:
 * - Trailing activation: saves `debounceMs` after the last edit.
 * - Max-wait activation: even under continuous typing, saves at most `maxWaitMs`
 *   after the first unsaved edit.
 * - Single-flight serialization: at most one `save()` call runs at a time, so
 *   earlier requests can never finish late and overwrite newer edits.
 * - Immediate `flush()`: cancels timers and saves now (or queues one immediate
 *   follow-up save as soon as the current in-flight save settles).
 */
export interface AutosaveTimers {
  setTimeout(fn: () => void, ms: number): unknown
  clearTimeout(handle: unknown): void
}

const defaultTimers: AutosaveTimers = {
  setTimeout: (fn, ms) => globalThis.setTimeout(fn, ms),
  clearTimeout: handle => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>),
}

export class AutosaveScheduler<T> {
  private debounceTimer: unknown = null
  private maxWaitTimer: unknown = null
  private dirty = false
  private inFlight = false
  private flushAfterInFlight = false
  private disposed = false
  private latest: T | undefined

  constructor(
    private readonly options: {
      debounceMs: number
      maxWaitMs: number
      save: (value: T) => Promise<void>
      onState?: (state: { dirty: boolean; saving: boolean; savedOnce?: boolean; error?: unknown }) => void
      timers?: AutosaveTimers
    },
  ) {}

  private get timers() {
    return this.options.timers ?? defaultTimers
  }

  get hasPending() {
    return this.dirty
  }

  get isSaving() {
    return this.inFlight
  }

  get currentValue(): T | undefined {
    return this.latest
  }

  private clearTimers() {
    if (this.debounceTimer !== null) {
      this.timers.clearTimeout(this.debounceTimer)
      this.debounceTimer = null
    }
    if (this.maxWaitTimer !== null) {
      this.timers.clearTimeout(this.maxWaitTimer)
      this.maxWaitTimer = null
    }
  }

  /** Record a new edited value and schedule trailing-debounce + max-wait save. */
  schedule(value: T) {
    if (this.disposed) return
    this.latest = value
    this.dirty = true
    this.options.onState?.({ dirty: true, saving: this.inFlight })

    if (this.debounceTimer !== null) {
      this.timers.clearTimeout(this.debounceTimer)
    }
    this.debounceTimer = this.timers.setTimeout(() => {
      this.debounceTimer = null
      this.flush()
    }, this.options.debounceMs)

    if (this.maxWaitTimer === null) {
      this.maxWaitTimer = this.timers.setTimeout(() => {
        this.maxWaitTimer = null
        this.flush()
      }, this.options.maxWaitMs)
    }
  }

  /** Record a new value and flush immediately (single-flight safe). */
  saveNow(value: T) {
    if (this.disposed) return
    this.latest = value
    this.dirty = true
    this.flush()
  }

  /** Flush any dirty value immediately, or right after an in-flight save settles. */
  flush() {
    if (this.disposed) return
    this.clearTimers()
    if (!this.dirty || this.latest === undefined) return
    if (this.inFlight) {
      this.flushAfterInFlight = true
      this.options.onState?.({ dirty: true, saving: true })
      return
    }
    this.startSave(this.latest)
  }

  /** Cancel pending timers and detach state notifications without discarding an in-flight save. */
  dispose() {
    this.disposed = true
    this.clearTimers()
  }

  private startSave(payload: T) {
    this.dirty = false
    this.inFlight = true
    this.flushAfterInFlight = false
    this.options.onState?.({ dirty: false, saving: true })

    void this.options.save(payload).then(
      () => {
        this.inFlight = false
        if (this.disposed) return
        if (this.dirty && this.flushAfterInFlight) {
          this.flush()
          return
        }
        this.options.onState?.({ dirty: this.dirty, saving: false, savedOnce: !this.dirty })
      },
      error => {
        this.inFlight = false
        if (this.disposed) return
        this.dirty = true
        this.flushAfterInFlight = false
        this.options.onState?.({ dirty: true, saving: false, error })
      },
    )
  }
}
