import { Terminal } from '@xterm/xterm'
import { Unicode11Addon } from '@xterm/addon-unicode11'
import '@xterm/xterm/css/xterm.css'
import { terminalTheme } from '../../shared/terminalTheme'
import { TerminalRenderer } from '../terminal/rendering'

// Replay never installs input, clipboard, file or navigation hooks.
export function replayScreen(host: HTMLElement, failed: (reason: string) => void) {
  const term = new Terminal({
    theme: terminalTheme,
    allowProposedApi: true,
    disableStdin: true,
    scrollback: 10000,
    fontSize: 14,
    fontFamily: 'ui-monospace, SFMono-Regular, Menlo, Consolas, "Liberation Mono", monospace',
    linkHandler: { activate: () => {} },
  })
  term.loadAddon(new Unicode11Addon())
  term.unicode.activeVersion = '11'
  term.open(host)
  term.parser.registerOscHandler(52, () => true)
  const renderer = new TerminalRenderer(term, failed)
  renderer.begin()
  return {
    term,
    renderer,
    dispose() {
      renderer.dispose()
      term.dispose()
    },
  }
}
