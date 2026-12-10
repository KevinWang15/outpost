import { describe, it } from 'node:test'
import assert from 'node:assert/strict'
import { AutosaveScheduler, type AutosaveTimers } from '../../shared/autosave'

function fakeTimers() {
  let now = 0
  let nextId = 1
  const queue = new Map<number, { at: number; fn: () => void }>()
  const timers: AutosaveTimers = {
    setTimeout(fn, ms) {
      const id = nextId++
      queue.set(id, { at: now + ms, fn })
      return id
    },
    clearTimeout(handle) {
      queue.delete(handle as number)
    },
  }
  function advance(ms: number) {
    const target = now + ms
    while (true) {
      let next: [number, { at: number; fn: () => void }] | null = null
      for (const entry of queue.entries()) {
        if (entry[1].at <= target && (!next || entry[1].at < next[1].at)) next = entry
      }
      if (!next) break
      queue.delete(next[0])
      now = next[1].at
      next[1].fn()
    }
    now = target
  }
  return { timers, advance }
}

function deferred() {
  let resolve!: () => void
  let reject!: (err: Error) => void
  const promise = new Promise<void>((res, rej) => {
    resolve = res
    reject = rej
  })
  return { promise, resolve, reject }
}

describe('AutosaveScheduler', () => {
  it('fires on trailing debounce after typing stops', async () => {
    const clock = fakeTimers()
    const saved: string[] = []
    const scheduler = new AutosaveScheduler<string>({
      debounceMs: 500,
      maxWaitMs: 3000,
      timers: clock.timers,
      save: async v => {
        saved.push(v)
      },
    })

    scheduler.schedule('a')
    clock.advance(300)
    scheduler.schedule('ab')
    clock.advance(300)
    assert.deepEqual(saved, [])

    clock.advance(200)
    await Promise.resolve()
    assert.deepEqual(saved, ['ab'])
  })

  it('triggers max-wait activation during continuous typing without pauses', async () => {
    const clock = fakeTimers()
    const saved: string[] = []
    const scheduler = new AutosaveScheduler<string>({
      debounceMs: 500,
      maxWaitMs: 3000,
      timers: clock.timers,
      save: async v => {
        saved.push(v)
      },
    })

    // Keystroke every 250ms for 3000ms -> trailing debounce never expires, maxWait fires at 3000ms.
    for (let i = 1; i <= 12; i++) {
      scheduler.schedule(`v${i}`)
      if (i < 12) clock.advance(250)
    }
    assert.deepEqual(saved, [])
    clock.advance(250)
    await Promise.resolve()
    assert.deepEqual(saved, ['v12'])

    // Further edits after maxWait start a fresh maxWait cycle and settle via trailing debounce.
    scheduler.schedule('v13')
    clock.advance(500)
    await Promise.resolve()
    assert.deepEqual(saved, ['v12', 'v13'])
  })

  it('serializes saves single-flight so slower earlier writes never overwrite newer edits', async () => {
    const clock = fakeTimers()
    const inFlight: { value: string; done: ReturnType<typeof deferred> }[] = []
    const states: { dirty: boolean; saving: boolean; savedOnce?: boolean }[] = []
    const scheduler = new AutosaveScheduler<string>({
      debounceMs: 500,
      maxWaitMs: 3000,
      timers: clock.timers,
      save: value => {
        const done = deferred()
        inFlight.push({ value, done })
        return done.promise
      },
      onState: state => states.push(state),
    })

    scheduler.saveNow('first')
    assert.equal(inFlight.length, 1)
    assert.equal(inFlight[0].value, 'first')

    // Edit and flush while 'first' is still in flight -> must NOT launch a concurrent second request.
    scheduler.schedule('second')
    scheduler.saveNow('third')
    assert.equal(inFlight.length, 1)

    // Completing 'first' immediately dispatches 'third' (skipping superseded 'second').
    inFlight[0].done.resolve()
    await Promise.resolve()
    await Promise.resolve()
    assert.equal(inFlight.length, 2)
    assert.equal(inFlight[1].value, 'third')

    inFlight[1].done.resolve()
    await Promise.resolve()
    await Promise.resolve()
    assert.equal(scheduler.isSaving, false)
    assert.equal(scheduler.hasPending, false)
    assert.equal(states.at(-1)?.savedOnce, true)
  })

  it('preserves dirty state on failure so retry or subsequent flush succeeds', async () => {
    const clock = fakeTimers()
    let fail = true
    const saved: string[] = []
    let lastError: unknown = null
    const scheduler = new AutosaveScheduler<string>({
      debounceMs: 500,
      maxWaitMs: 3000,
      timers: clock.timers,
      save: async value => {
        if (fail) throw new Error('network down')
        saved.push(value)
      },
      onState: state => {
        if (state.error) lastError = state.error
      },
    })

    scheduler.saveNow('draft')
    await Promise.resolve()
    await Promise.resolve()
    assert.equal(scheduler.hasPending, true)
    assert.ok(lastError instanceof Error)

    fail = false
    scheduler.flush()
    await Promise.resolve()
    await Promise.resolve()
    assert.deepEqual(saved, ['draft'])
    assert.equal(scheduler.hasPending, false)
  })
})
