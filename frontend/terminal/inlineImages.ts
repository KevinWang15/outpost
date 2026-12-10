import type { Terminal } from '@xterm/xterm'
import { fitImage, inlineImageOsc, parseImageCommand } from '../../shared/inlineImages'
import { imageLinks, placeImage, removeImages, terminalCellSize, viewportImageRuns } from './xtermHelpers'
import type { ViewedImage } from '../files/ImageViewer'

const maxAutoRetries = 3
const imageUnavailable = 'This image is no longer available.'
const retryDelay = (failedAttempts: number) => 1000 * 2 ** Math.min(4, Math.max(0, failedAttempts - 1))

class DecodeError extends Error {}

type Loaded =
  | { state: 'loading'; abort: AbortController; attempts: number }
  | { state: 'ready'; bitmap: ImageBitmap; blob: Blob }
  | { state: 'retry'; attempts: number; waiting: boolean; timer?: number }
  | { state: 'failed'; permanent: boolean }

/** Show the images a session's program placed (OSC 7502, see shared/inlineImages.ts)
 * on a layer above the text. Each frame draws the tiles that cells on screen
 * still carry, so scrolling, overwriting and restored screens need nothing else.
 * Clicking an image opens it with `open`. */
export function attachInlineImages(
  terminal: Terminal,
  read: (id: string, signal: AbortSignal) => Promise<Blob>,
  open: (image: ViewedImage) => void,
) {
  const screen = terminal.element!.querySelector<HTMLElement>('.xterm-screen')!
  const canvas = document.createElement('canvas')
  canvas.className = 'terminal-inline-images'
  canvas.setAttribute('aria-hidden', 'true')
  screen.appendChild(canvas)
  const context = canvas.getContext('2d')!
  const images = new Map<string, Loaded>()
  let frame = 0
  let shown = false

  const load = (id: string, attempts = 0) => {
    const abort = new AbortController()
    const entry: Loaded = { state: 'loading', abort, attempts }
    images.set(id, entry)
    void read(id, abort.signal)
      .then(async blob => {
        try {
          return { blob, bitmap: await createImageBitmap(blob) }
        } catch {
          throw new DecodeError('Could not decode the image.')
        }
      })
      .then(
        ({ blob, bitmap }) => {
          if (images.get(id) !== entry) return bitmap.close()
          images.set(id, { state: 'ready', bitmap, blob })
          schedule()
        },
        error => {
          if (images.get(id) !== entry || abort.signal.aborted) return
          const permanent =
            error instanceof DecodeError || (error instanceof Error && error.message === imageUnavailable)
          if (!permanent && attempts < maxAutoRetries) {
            const next = attempts + 1
            const retryEntry: Loaded = { state: 'retry', attempts: next, waiting: true }
            retryEntry.timer = window.setTimeout(() => {
              if (images.get(id) !== retryEntry) return
              retryEntry.waiting = false
              retryEntry.timer = undefined
              schedule()
            }, retryDelay(next))
            images.set(id, retryEntry)
          } else {
            images.set(id, { state: 'failed', permanent })
          }
          schedule()
        },
      )
  }

  const draw = () => {
    frame = 0
    const links = imageLinks(terminal)
    const cell = terminalCellSize(terminal)
    if (!links.size || !cell) {
      if (shown) context.clearRect(0, 0, canvas.width, canvas.height)
      shown = false
      for (const [id, image] of images) forget(id, image)
      return
    }
    const scale = window.devicePixelRatio || 1
    const width = Math.round(screen.clientWidth * scale),
      height = Math.round(screen.clientHeight * scale)
    if (canvas.width !== width || canvas.height !== height) [canvas.width, canvas.height] = [width, height]
    context.setTransform(scale, 0, 0, scale, 0, 0)
    context.clearRect(0, 0, screen.clientWidth, screen.clientHeight)
    shown = true
    const used = new Set<string>()
    for (const tile of links.values()) used.add(tile.id)
    for (const [id, image] of images) if (!used.has(id)) forget(id, image)
    let loads = [...images.values()].filter(image => image.state === 'loading').length
    for (const { row, tile, start, end } of viewportImageRuns(terminal, links)) {
      const image = images.get(tile.id)
      if (!image || (image.state === 'retry' && !image.waiting)) {
        if (loads < 2) {
          loads++
          load(tile.id, image?.state === 'retry' ? image.attempts : 0)
        }
        continue
      }
      if (image.state !== 'ready') continue
      const { bitmap } = image
      const anchorY = (row - tile.row) * cell.height
      context.save()
      context.beginPath()
      if (tile.crop && tile.crop.h > 0 && tile.crop.y < bitmap.height) {
        const srcY = tile.crop.y
        const srcH = Math.min(tile.crop.h, bitmap.height - srcY)
        const fit = fitImage(
          { width: bitmap.width, height: srcH },
          { width: tile.cols * cell.width, height: tile.rows * cell.height },
        )
        const scale = fit.height / srcH
        const fullHeight = bitmap.height * scale
        const rowTop = row * cell.height
        const clipTop = Math.max(rowTop, anchorY)
        const clipBottom = Math.min(rowTop + cell.height, anchorY + fit.height)
        if (clipBottom <= clipTop) {
          context.restore()
          continue
        }
        context.rect(start * cell.width, clipTop, (end - start) * cell.width, clipBottom - clipTop)
        context.clip()
        context.drawImage(bitmap, tile.left * cell.width, anchorY - srcY * scale, fit.width, fullHeight)
      } else {
        const fit = fitImage(bitmap, { width: tile.cols * cell.width, height: tile.rows * cell.height })
        context.rect(start * cell.width, row * cell.height, (end - start) * cell.width, cell.height)
        context.clip()
        context.drawImage(bitmap, tile.left * cell.width, anchorY, fit.width, fit.height)
      }
      context.restore()
    }
  }
  const forget = (id: string, image: Loaded) => {
    if (image.state === 'loading') image.abort.abort()
    if (image.state === 'retry' && image.timer !== undefined) window.clearTimeout(image.timer)
    if (image.state === 'ready') image.bitmap.close()
    images.delete(id)
  }
  const schedule = () => {
    frame ||= requestAnimationFrame(draw)
  }

  const osc = terminal.parser.registerOscHandler(inlineImageOsc, data => {
    const command = parseImageCommand(data)
    if (command?.kind === 'place') placeImage(terminal, command.placement)
    if (command?.kind === 'remove') removeImages(terminal, command.remove)
    schedule()
    return true
  })
  const events = [terminal.onRender(schedule), terminal.onResize(schedule), terminal.onScroll(schedule)]

  /** The loaded image under a pointer, if any. */
  const imageAt = (event: MouseEvent) => {
    const cell = terminalCellSize(terminal)
    if (!cell || !shown) return null
    const bounds = screen.getBoundingClientRect()
    const col = Math.floor((event.clientX - bounds.left) / cell.width)
    const row = Math.floor((event.clientY - bounds.top) / cell.height)
    if (row < 0 || row >= terminal.rows || col < 0 || col >= terminal.cols) return null
    const run = viewportImageRuns(terminal, imageLinks(terminal)).find(
      item => item.row === row && item.start <= col && col < item.end,
    )
    const image = run && images.get(run.tile.id)
    return image?.state === 'ready' ? image : null
  }
  // A plain click opens the image; a drag still selects text, and Shift or Alt
  // clicks keep forcing a selection.
  const plain = (event: MouseEvent) =>
    event.button === 0 && !event.shiftKey && !event.altKey && !event.metaKey && !event.ctrlKey
  let pointing = false
  const hover = (event: MouseEvent) => {
    const over = event.buttons === 0 && imageAt(event) !== null
    if (over === pointing) return
    pointing = over
    screen.style.cursor = over ? 'zoom-in' : ''
  }
  let pressed: { x: number; y: number } | null = null
  const down = (event: MouseEvent) => {
    pressed = plain(event) ? { x: event.clientX, y: event.clientY } : null
  }
  const click = (event: MouseEvent) => {
    const start = pressed
    pressed = null
    if (!start || !plain(event) || Math.hypot(event.clientX - start.x, event.clientY - start.y) > 4) return
    if (terminal.hasSelection()) return
    const image = imageAt(event)
    if (!image) return
    event.preventDefault()
    open({ blob: image.blob, width: image.bitmap.width, height: image.bitmap.height })
  }
  screen.addEventListener('mousemove', hover)
  screen.addEventListener('mousedown', down, true)
  screen.addEventListener('click', click)
  return {
    /** Try images that failed transiently or were interrupted again, e.g. after reconnecting. */
    retry() {
      for (const [id, image] of [...images]) {
        if (image.state === 'ready' || (image.state === 'failed' && image.permanent)) continue
        forget(id, image)
      }
      schedule()
    },
    dispose() {
      screen.removeEventListener('mousemove', hover)
      screen.removeEventListener('mousedown', down, true)
      screen.removeEventListener('click', click)
      screen.style.cursor = ''
      osc.dispose()
      for (const event of events) event.dispose()
      cancelAnimationFrame(frame)
      for (const [id, image] of images) forget(id, image)
      canvas.remove()
    },
  }
}
