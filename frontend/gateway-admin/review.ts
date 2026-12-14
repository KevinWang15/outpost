import { replayScreen } from './replayScreen'
import type { ScreenUpdate } from '../../shared/terminal/rendering'
import './review.css'

interface Frame {
  seq: number
  atUs: number
  bytes: number
  kind: 'output' | 'screen' | 'input'
  data: string | ScreenUpdate | { type: 'ready' } | null
}
interface Page {
  frames: Frame[]
  frameCount: number
  displayBytes: number
  lastSeq: number
  lastUs: number
  durationUs: number | null
  reason: string | null
  more: boolean
}
type Read = (after: number, overview: boolean) => Promise<Page>

function field<T extends HTMLElement = HTMLElement>(id: string) {
  return document.getElementById('review-' + id) as T
}

function clock(us: number, tenths = false) {
  const seconds = Math.floor(us / 1e6)
  const parts = [Math.floor(seconds / 60) % 60, seconds % 60]
  if (seconds >= 3600) parts.unshift(Math.floor(seconds / 3600))
  return parts.map(t => String(t).padStart(2, '0')).join(':') + (tenths ? '.' + Math.floor((us % 1e6) / 1e5) : '')
}

function bytes(n: number) {
  if (n < 1024) return n + ' B'
  if (n < 1048576) return (n / 1024).toFixed(1) + ' KiB'
  return (n / 1048576).toFixed(1) + ' MiB'
}

// The overview has a fixed number of buckets and never holds terminal data.
// The last sequence freezes the recording at open, including an unfinished one.
async function overview(read: Read, signal: AbortSignal) {
  let page = await read(0, true)
  const { lastSeq, reason, frameCount, displayBytes } = page
  if (lastSeq !== frameCount)
    throw new Error('Incomplete recording. The stored frame count does not match the journal.')
  const duration = Math.max(1, page.durationUs ?? page.lastUs)
  const bins = Array.from({ length: Math.min(192, Math.max(1, Math.ceil(duration / 100000))) }, () => ({
    input: 0,
    output: 0,
  }))
  let seq = 0,
    display = 0,
    input = 0,
    output = 0
  for (;;) {
    signal.throwIfAborted()
    for (const frame of page.frames) {
      if (frame.seq > lastSeq) break
      if (frame.seq !== ++seq) throw new Error('Recording is missing a frame.')
      if (frame.kind !== 'input') display += frame.bytes
      const bin = bins[Math.min(bins.length - 1, Math.floor((frame.atUs / duration) * bins.length))]
      if (frame.kind === 'output') {
        bin.output += frame.bytes
        output += frame.bytes
      }
      if (frame.kind === 'input') {
        bin.input += frame.bytes
        input += frame.bytes
      }
    }
    if (seq === lastSeq) break
    if (!page.more || !page.frames.length) throw new Error('Recording was interrupted while reading.')
    page = await read(seq, true)
  }
  if (display !== displayBytes)
    throw new Error('Incomplete recording. The stored display size does not match the journal.')
  return { lastSeq, reason, duration, bins, input, output }
}

function timeline({ bins, duration }: Awaited<ReturnType<typeof overview>>, signal: AbortSignal) {
  const canvas = field<HTMLCanvasElement>('plot')
  const ctx = canvas.getContext('2d')!
  const peak = Math.max(1, ...bins.map(bin => bin.output))
  function paint() {
    const ratio = devicePixelRatio || 1
    const w = (canvas.width = canvas.clientWidth * ratio)
    const h = (canvas.height = canvas.clientHeight * ratio)
    const step = w / bins.length
    ctx.fillStyle = '#2b3c55'
    for (let n = 1; n < 8; n++) ctx.fillRect(Math.round((w * n) / 8), 0, 1, h)
    bins.forEach((b, i) => {
      const x = i * step
      const width = Math.max(1, step - ratio)
      ctx.fillStyle = b.output ? '#53dacf' : '#3a4a63'
      const height = b.output ? Math.max(3 * ratio, ((h - 12 * ratio) * b.output) / peak) : ratio
      ctx.fillRect(x, h - height - 9 * ratio, width, height)
      ctx.fillStyle = '#f9bb66'
      if (b.input) ctx.fillRect(x, h - 6 * ratio, width, 5 * ratio)
    })
  }
  const observer = new ResizeObserver(paint)
  observer.observe(canvas)
  signal.addEventListener('abort', () => observer.disconnect(), { once: true })
  const track = field('track'),
    tip = field('tip')
  tip.hidden = true
  track.addEventListener(
    'pointermove',
    event => {
      const fraction = Math.max(
        0,
        Math.min(1, (event.clientX - track.getBoundingClientRect().left) / track.clientWidth),
      )
      const b = bins[Math.min(bins.length - 1, Math.floor(fraction * bins.length))]
      tip.textContent = clock(fraction * duration, true) + ' · ' + bytes(b.output) + ' out · ' + bytes(b.input) + ' in'
      tip.hidden = false
      tip.style.left =
        Math.max(0, Math.min(track.clientWidth - tip.offsetWidth, fraction * track.clientWidth - tip.offsetWidth / 2)) +
        'px'
    },
    { signal },
  )
  track.addEventListener(
    'pointerleave',
    () => {
      tip.hidden = true
    },
    { signal },
  )
  const ms = duration / bins.length / 1000
  field('scale').textContent =
    'Peak ' + bytes(peak) + ' / ' + (ms < 1000 ? Math.round(ms) + ' ms' : (ms / 1000).toFixed(1) + ' s')
  const ticks = field('ticks')
  ticks.replaceChildren()
  for (let n = 0; n <= 4; n++) {
    const label = document.createElement('span')
    label.textContent = clock((duration * n) / 4, duration < 10e6)
    ticks.append(label)
  }
}

export async function openReview(
  signal: AbortSignal,
  read: Read,
  target?: { seq: number; endByte: number; opening: boolean },
) {
  const dialog = document.querySelector<HTMLDialogElement>('#review')!
  const note = field('message'),
    host = field('screen')
  const seek = field<HTMLInputElement>('seek'),
    speed = field<HTMLSelectElement>('speed')
  const play = field<HTMLButtonElement>('play')
  const info = await overview(read, signal)
  signal.throwIfAborted()
  const { lastSeq, reason, duration } = info
  if (!lastSeq) throw new Error('No display frames were committed for this attachment.')
  field('state').textContent = reason ?? 'No end record · live or interrupted'
  field('state').classList.toggle('incomplete', !reason)
  field('summary').textContent =
    lastSeq.toLocaleString() +
    ' events · ' +
    bytes(info.output) +
    ' output · ' +
    bytes(info.input) +
    ' input (timing and size only)'
  seek.max = String(duration)
  speed.selectedIndex = 1
  let clockAt = 0,
    anchor = 0,
    playing = false,
    raf = 0
  let desired: number | undefined = 0,
    drawing = false,
    failed = false
  let seq = 0,
    lastTime = 0,
    ready = false
  let pending: Frame[] = []
  let remainder: Uint8Array | ScreenUpdate | undefined
  let screen: ReturnType<typeof replayScreen> | undefined
  let rendered: (() => void) | undefined
  const size = field<HTMLButtonElement>('size')
  let actualSize = false

  function showSize() {
    size.textContent = actualSize ? 'Fit' : '1:1'
    size.title = actualSize ? 'Fit to window' : 'Show at actual size'
    size.setAttribute('aria-label', size.title)
  }
  showSize()
  size.hidden = false
  size.addEventListener(
    'click',
    () => {
      actualSize = !actualSize
      screen?.setActualSize(actualSize)
      showSize()
    },
    { signal },
  )

  function paused() {
    playing = false
    cancelAnimationFrame(raf)
    play.setAttribute('aria-label', 'Play')
    field('icon').setAttribute('d', 'M7 4 20 12 7 20Z')
  }
  function error(text: string) {
    paused()
    failed = true
    rendered?.()
    if (!signal.aborted) {
      note.hidden = false
      note.textContent = text
    }
  }
  signal.addEventListener(
    'abort',
    () => {
      paused()
      rendered?.()
      screen?.dispose()
      host.replaceChildren()
      pending = []
    },
    { once: true },
  )
  function position(at: number) {
    clockAt = at
    seek.value = String(at)
    seek.setAttribute('aria-valuetext', clock(at, true))
    field('time').textContent = clock(at, true) + ' / ' + clock(duration, true)
    field('head').style.left = (at / duration) * 100 + '%'
  }
  function reset() {
    screen?.dispose()
    host.replaceChildren()
    screen = replayScreen(host, error, actualSize)
    seq = lastTime = 0
    remainder = undefined
    pending = []
    ready = false
  }
  // Apply a bounded page in order. A reverse seek reconstructs the VT state
  // from the recorded checkpoint, including partial ANSI and UTF-8 sequences.
  async function render(at: number, initial: boolean) {
    if (!screen || at < lastTime) reset()
    const { term, renderer } = screen!
    if (remainder) {
      const rest = remainder
      remainder = undefined
      await new Promise<void>(resolve => {
        rendered = resolve
        if (rest instanceof Uint8Array) renderer.output(rest, resolve)
        else renderer.restore(rest, resolve)
      })
    }
    const reached = () => (target ? seq >= target.seq : ready)
    while (seq < lastSeq && !failed && !signal.aborted) {
      if (!pending.length) {
        pending = (await read(seq, false)).frames
        if (signal.aborted) return
        if (!pending.length) throw new Error('Missing recording data.')
      }
      let count = 0
      const done = new Promise<void>(resolve => {
        rendered = resolve
      })
      let writes = 0
      for (const frame of pending) {
        if (seq >= lastSeq || (initial ? reached() : frame.atUs > at)) break
        if (frame.seq !== seq + 1 || frame.atUs < lastTime) throw new Error('Invalid recording order.')
        seq++
        count++
        lastTime = frame.atUs
        if (frame.kind === 'input') continue
        writes++
        const applied = () => {
          if (--writes === 0) rendered?.()
        }
        if (frame.kind === 'output' && typeof frame.data === 'string') {
          const bytes = Uint8Array.from(atob(frame.data), char => char.charCodeAt(0))
          if (initial && target && seq === target.seq) {
            if (target.endByte > bytes.length) throw new Error('Missing match.')
            // A later redraw in this same frame could erase the match.
            if (target.endByte < bytes.length) remainder = bytes.subarray(target.endByte)
            renderer.output(bytes.subarray(0, target.endByte), applied)
          } else renderer.output(bytes, applied)
        } else if (frame.kind === 'screen' && frame.data && typeof frame.data !== 'string') {
          if (frame.data.type === 'ready') {
            ready = true
            renderer.flush(applied)
          } else if (
            initial &&
            target &&
            seq === target.seq &&
            frame.data.type === 'restore' &&
            frame.data.checkpoint.phase === 'data'
          ) {
            // The opening scrollback is itself a stream. Pause mid-restore
            // before later rows (or the alternate buffer) hide the match.
            const part = frame.data.checkpoint
            const bytes = new TextEncoder().encode(part.data)
            if (target.endByte > bytes.length) throw new Error('Missing match.')
            const piece = (chunk: Uint8Array): ScreenUpdate => ({
              type: 'restore',
              checkpoint: { ...part, data: new TextDecoder().decode(chunk) },
            })
            if (target.endByte < bytes.length) remainder = piece(bytes.subarray(target.endByte))
            renderer.restore(piece(bytes.subarray(0, target.endByte)), applied)
          } else renderer.restore(frame.data, applied)
        } else throw new Error('Invalid recording data.')
      }
      pending = pending.slice(count)
      if (writes) await done
      if (signal.aborted || failed) return
      if (pending.length || !count || (initial && reached()) || (desired != null && desired < at)) break
    }
    if (signal.aborted || failed) return
    const visible = ready || !!(initial && target?.opening && reached())
    note.hidden = visible
    if (!visible)
      note.textContent = seq === lastSeq ? 'No complete screen was recorded.' : 'Waiting for the first screen…'
    field('grid').textContent = visible ? term.cols + ' × ' + term.rows : ''
    position(initial ? lastTime : at)
  }
  async function draw(initial = false) {
    if (drawing || signal.aborted || failed) return
    drawing = true
    try {
      while (desired != null && !failed && !signal.aborted) {
        const at = desired
        desired = undefined
        await render(at, initial)
        initial = false
      }
    } catch {
      error('Playback stopped. A recording page is missing or unreadable.')
    } finally {
      drawing = false
    }
  }
  function move(at: number) {
    desired = Math.max(0, Math.min(duration, at))
    void draw()
  }
  function tick(now: number) {
    if (!playing || signal.aborted) return
    const elapsed = Math.max(0, now - anchor)
    anchor = now
    if (!drawing) {
      if (clockAt >= duration) {
        paused()
        return
      }
      move(clockAt + elapsed * 1000 * parseFloat(speed.value))
    }
    raf = requestAnimationFrame(tick)
  }
  function toggle() {
    if (failed) return
    if (playing) {
      paused()
      return
    }
    if (clockAt >= duration) move(0)
    playing = true
    play.setAttribute('aria-label', 'Pause')
    field('icon').setAttribute('d', 'M5 4h5v16H5zM14 4h5v16h-5z')
    anchor = performance.now()
    raf = requestAnimationFrame(tick)
  }
  function jump(at: number) {
    paused()
    move(at)
  }
  timeline(info, signal)
  paused()
  position(0)
  field('bottom').hidden = false
  seek.addEventListener('input', () => jump(Number(seek.value)), { signal })
  play.addEventListener('click', toggle, { signal })
  field('back').addEventListener('click', () => jump(clockAt - 5e6), { signal })
  field('forward').addEventListener('click', () => jump(clockAt + 5e6), { signal })
  dialog.addEventListener(
    'keydown',
    e => {
      if (e.target === speed || e.metaKey || e.ctrlKey || e.altKey) return
      switch (e.key) {
        case ' ':
          toggle()
          break
        case 'ArrowLeft':
          jump(clockAt - 5e6)
          break
        case 'ArrowRight':
          jump(clockAt + 5e6)
          break
        case 'Home':
          jump(0)
          break
        case 'End':
          jump(duration)
          break
        default:
          return
      }
      e.preventDefault()
    },
    { signal },
  )
  await draw(true)
}
