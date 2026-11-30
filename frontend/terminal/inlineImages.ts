import type { Terminal } from '@xterm/xterm'
import { fitImage, inlineImageOsc, parsePlacement } from '../../shared/inlineImages'
import { imageLinks, placeImage, rowImageTiles, terminalCellSize } from '../../shared/terminalCheckpoint'

type Loaded =
  { state: 'loading'; abort: AbortController } | { state: 'ready'; bitmap: ImageBitmap } | { state: 'failed' }

/** Show the images a session's program placed (OSC 7502, see shared/inlineImages.ts)
 * on a layer above the text. Each frame draws the tiles that cells on screen
 * still carry, so scrolling, overwriting and restored screens need nothing else. */
export function attachInlineImages(terminal: Terminal, read: (id: string, signal: AbortSignal) => Promise<Blob>) {
  const screen = terminal.element!.querySelector<HTMLElement>('.xterm-screen')!
  const canvas = document.createElement('canvas')
  canvas.className = 'terminal-inline-images'
  canvas.setAttribute('aria-hidden', 'true')
  screen.appendChild(canvas)
  const context = canvas.getContext('2d')!
  const images = new Map<string, Loaded>()
  let frame = 0
  let shown = false

  const load = (id: string) => {
    const abort = new AbortController()
    images.set(id, { state: 'loading', abort })
    void read(id, abort.signal)
      .then(blob => createImageBitmap(blob))
      .then(
        bitmap => {
          if (images.get(id)?.state !== 'loading') return bitmap.close()
          images.set(id, { state: 'ready', bitmap })
          schedule()
        },
        () => {
          if (images.get(id)?.state === 'loading') images.set(id, { state: 'failed' })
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
    for (let row = 0; row < terminal.rows; row++) {
      for (const { tile, start, end } of rowImageTiles(terminal, row, links)) {
        const image = images.get(tile.id)
        if (!image) {
          if (loads < 2) {
            loads++
            load(tile.id)
          }
          continue
        }
        if (image.state !== 'ready') continue
        const { bitmap } = image
        const fit = fitImage(bitmap, { width: tile.cols * cell.width, height: tile.rows * cell.height })
        context.save()
        context.beginPath()
        context.rect(start * cell.width, row * cell.height, (end - start) * cell.width, cell.height)
        context.clip()
        context.drawImage(bitmap, tile.left * cell.width, (row - tile.row) * cell.height, fit.width, fit.height)
        context.restore()
      }
    }
  }
  const forget = (id: string, image: Loaded) => {
    if (image.state === 'loading') image.abort.abort()
    if (image.state === 'ready') image.bitmap.close()
    images.delete(id)
  }
  const schedule = () => {
    frame ||= requestAnimationFrame(draw)
  }

  const osc = terminal.parser.registerOscHandler(inlineImageOsc, data => {
    const placement = parsePlacement(data)
    if (placement) placeImage(terminal, placement)
    schedule()
    return true
  })
  const events = [terminal.onRender(schedule), terminal.onResize(schedule), terminal.onScroll(schedule)]
  return {
    /** Try images that failed to load again, e.g. after reconnecting. */
    retry() {
      for (const [id, image] of images) if (image.state === 'failed') images.delete(id)
      schedule()
    },
    dispose() {
      osc.dispose()
      for (const event of events) event.dispose()
      cancelAnimationFrame(frame)
      for (const [id, image] of images) forget(id, image)
      canvas.remove()
    },
  }
}
