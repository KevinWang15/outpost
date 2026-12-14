import { Terminal } from '@xterm/xterm'
import { Unicode11Addon } from '@xterm/addon-unicode11'
import '@xterm/xterm/css/xterm.css'
import { terminalTheme } from '../../shared/terminalTheme'
import { TerminalRenderer } from '../terminal/rendering'

const originalSize = 14
const largestSize = 18

// Replay never installs input, clipboard, file or navigation hooks.
export function replayScreen(host: HTMLElement, failed: (reason: string) => void, actualSize: boolean) {
  const term = new Terminal({
    theme: terminalTheme,
    allowProposedApi: true,
    disableStdin: true,
    scrollback: 10000,
    fontSize: originalSize,
    fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, "Liberation Mono", monospace',
    linkHandler: { activate: () => {} },
  })
  term.loadAddon(new Unicode11Addon())
  term.unicode.activeVersion = '11'
  term.open(host)
  term.parser.registerOscHandler(52, () => true)

  // Only recorded geometry may resize the grid. Fit the text instead, using
  // xterm's actual dimensions so cell selection stays aligned with the screen.
  const grid = term.element!
  function fit() {
    grid.style.zoom = ''
    if (actualSize) {
      term.options.fontSize = originalSize
      return
    }
    const width = host.offsetWidth
    const height = host.offsetHeight
    if (!width || !height || !grid.offsetWidth || !grid.offsetHeight) return
    const fits = () => grid.offsetWidth <= width && grid.offsetHeight <= height
    const scale = Math.min(width / grid.offsetWidth, height / grid.offsetHeight)
    let size = Math.max(1, Math.min(largestSize, Math.floor(term.options.fontSize! * scale)))
    term.options.fontSize = size
    // Rounding per cell can shift the best fit by a pixel or two.
    while (size < largestSize && fits()) term.options.fontSize = ++size
    while (size > 1 && !fits()) term.options.fontSize = --size
    // Even a one-pixel font can exceed a very short viewport on a 200-row recording.
    if (!fits()) grid.style.zoom = String(Math.min(width / grid.offsetWidth, height / grid.offsetHeight))
  }
  const observer = new ResizeObserver(fit)
  observer.observe(host)
  term.onResize(fit)

  const renderer = new TerminalRenderer(term, failed)
  renderer.begin()
  return {
    term,
    renderer,
    setActualSize(enabled: boolean) {
      actualSize = enabled
      fit()
    },
    dispose() {
      observer.disconnect()
      renderer.dispose()
      term.dispose()
    },
  }
}
