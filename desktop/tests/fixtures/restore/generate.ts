// Restore fixtures for the Rust port of Outpost Desktop's screen restore.
//
// Each fixture is a machine's checkpoint of a sample terminal, taken with the real
// shared/terminalCheckpoint writer, and the pane events the former Node helper's
// NativeRendering made of it. The Rust conformance test (service::panes::conformance)
// restores the same checkpoint and checks that both make the same native screen.
//
// Regenerate from desktop/: npx tsx tests/fixtures/restore/generate.ts
import { writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
import { fileURLToPath } from 'node:url'
import { inlineImageOsc, parsePlacement } from '../../../../shared/inlineImages'
import { checkpoint, headlessColors, placeImage, writeHeadless } from '../../../../shared/terminalCheckpoint'
import { scrollbackLines, type Scrollback } from '../../../../shared/terminalService'
import { NativeRendering } from './reference'

const require = createRequire(import.meta.url)
const { Terminal } = require('@xterm/headless') as typeof import('@xterm/headless')
const { Unicode11Addon } = require('@xterm/addon-unicode11') as typeof import('@xterm/addon-unicode11')

interface Sample {
  cols: number
  rows: number
  /** What the viewer asks the machine to keep, as `?scrollback=`. */
  scrollback?: Scrollback
  output: string[]
}

const esc = '\x1b'
const link = (uri: string, text: string, id?: string) =>
  `${esc}]8;${id ? `id=${id}` : ''};${uri}${esc}\\${text}${esc}]8;;${esc}\\`

const samples: Record<string, Sample> = {
  empty: { cols: 20, rows: 5, output: [] },
  attributes: {
    cols: 60,
    rows: 10,
    output: [
      `${esc}[1mbold${esc}[0m ${esc}[2mdim${esc}[22m ${esc}[3mitalic${esc}[23m ${esc}[4munder${esc}[24m `,
      `${esc}[5mblink${esc}[25m ${esc}[7minverse${esc}[27m ${esc}[8mhidden${esc}[28m ${esc}[9mstrike${esc}[29m `,
      `${esc}[53mover${esc}[55m ${esc}[1;3;4;9mall${esc}[22;23;24;29m\r\n`,
      `${esc}[4:3mcurly${esc}[4:0m ${esc}[58;5;1mcolored underline${esc}[59m ${esc}[21mdouble${esc}[24m\r\n`,
      `${esc}[4mfg underline ${esc}]8;;https://example.com/u${esc}\\then linked${esc}]8;;${esc}\\${esc}[24m\r\n`,
      `${esc}[1;31;44mcombo${esc}[0m plain ${esc}[7;32mrev${esc}[0m\r\n`,
      `${esc}[3;5H${esc}[35;1m`,
    ],
  },
  colors: {
    cols: 70,
    rows: 12,
    output: [
      `${esc}[30mk${esc}[31mr${esc}[32mg${esc}[33my${esc}[34mb${esc}[35mm${esc}[36mc${esc}[37mw`,
      `${esc}[90mK${esc}[91mR${esc}[92mG${esc}[93mY${esc}[94mB${esc}[95mM${esc}[96mC${esc}[97mW${esc}[39m\r\n`,
      `${esc}[40m0${esc}[41m1${esc}[42m2${esc}[43m3${esc}[44m4${esc}[45m5${esc}[46m6${esc}[47m7`,
      `${esc}[100m8${esc}[101m9${esc}[102mA${esc}[103mB${esc}[104mC${esc}[105mD${esc}[106mE${esc}[107mF${esc}[49m\r\n`,
      `${esc}[38;5;16m16 ${esc}[38;5;208m208 ${esc}[38;5;255m255 ${esc}[48;5;17m bg17 ${esc}[48;5;232m bg232 ${esc}[0m\r\n`,
      `${esc}[38;2;10;20;30mrgb ${esc}[48;2;200;100;50mrgb bg${esc}[38;2;0;0;0m black on rgb${esc}[0m\r\n`,
      `${esc}[41m    ${esc}[0m  gap  ${esc}[42m  ${esc}[0m\r\n`,
      `${esc}[44mblue to the end${esc}[K${esc}[0m\r\n`,
      `${esc}[43m${esc}[2K${esc}[0m\r\n`,
      `left${esc}[10Cright ${esc}[45m${esc}[5X${esc}[0m after\r\n`,
      `${esc}[48;5;99m`,
    ],
  },
  wide: {
    cols: 24,
    rows: 10,
    output: [
      'wide 界 chars 中文字\r\n',
      'emoji 🙂 and é combining\r\n',
      'flags 🇺🇸 zwj 👩‍💻 end\r\n',
      'x'.repeat(23) + '界' + 'tail\r\n',
      'y'.repeat(22) + '中文\r\n',
      `${esc}[41m界${esc}[0m${esc}[42m中${esc}[0m\r\n`,
      '全角'.repeat(8),
    ],
  },
  wraps: {
    cols: 20,
    rows: 14,
    output: [
      'a'.repeat(45) + '\r\n',
      'b'.repeat(20),
      '\r\n' + `${esc}[44m` + 'd'.repeat(25) + `${esc}[0m\r\n`,
      'e'.repeat(15) + `${esc}[20G` + 'fg\r\n',
      `${esc}[43m` + 'h'.repeat(20) + `${esc}[0m` + 'i'.repeat(3) + '\r\n',
      'j'.repeat(20) + 'k\r\n',
      'l'.repeat(21) + `${esc}[A${esc}[15G${esc}[K${esc}[B\r\n`,
      'm'.repeat(19) + '界\r\n',
      'n'.repeat(20),
    ],
  },
  pending: {
    cols: 10,
    rows: 4,
    output: ['0123456789'],
  },
  scrollback: {
    cols: 30,
    rows: 6,
    scrollback: 40,
    output: [
      'dropped first line\r\n',
      ...Array.from({ length: 80 }, (_, i) => `${esc}[3${i % 8}mline ${i}${esc}[0m ` + '.'.repeat(i % 25) + '\r\n'),
      'last ' + 'z'.repeat(40),
    ],
  },
  defaultScrollback: {
    cols: 16,
    rows: 4,
    output: [...Array.from({ length: 30 }, (_, i) => `row ${i}\r\n`), `${esc}[44mblue${esc}[K`],
  },
  alternate: {
    cols: 40,
    rows: 12,
    output: [
      ...Array.from({ length: 20 }, (_, i) => `normal ${i}\r\n`),
      `${esc}[32msaved green${esc}[0m`,
      `${esc}[?1049h`,
      `${esc}[2J${esc}[H${esc}[1;44m alt title ${esc}[0m\r\n`,
      'alt body line\r\n',
      `${esc}[3g${esc}[1;5H${esc}H${esc}[1;13H${esc}H${esc}[1;31H${esc}H`,
      `${esc}[3;10r`,
      `${esc}[10;20H${esc}[33;4m${esc}7`,
      `${esc}[?1h${esc}[?2004h${esc}[?1002h${esc}[?1006h${esc}[4h${esc}[?25l${esc}[?66h${esc}[?1004h${esc}[?7l`,
      `${esc}[0m${esc}[6;4Hcursor here${esc}[38;2;1;2;3m`,
    ],
  },
  alternateCursor: {
    cols: 20,
    rows: 6,
    output: ['before\r\nmore', `${esc}[?1049h`, 'x'.repeat(20)],
  },
  origin: {
    cols: 30,
    rows: 10,
    output: ['header\r\n', `${esc}[3;8r${esc}[?6h${esc}[2;4Hinside${esc}[?1000h`],
  },
  links: {
    cols: 30,
    rows: 8,
    scrollback: 20,
    output: [
      link('https://example.com/scrolled', 'scrolled link') + '\r\n',
      ...Array.from({ length: 6 }, (_, i) => `filler ${i}\r\n`),
      'see ' + link('https://example.com/a', 'here') + ' and ' + link('https://example.com/b', 'there', 'b') + '\r\n',
      link('https://example.com/wrapped', 'a link that wraps across two rows') + '\r\n',
      link('https://example.com/' + 'x'.repeat(9000), 'too long') + '\r\n',
      `${esc}]8;;https://example.com/open${esc}\\still open`,
    ],
  },
  alternateLinks: {
    cols: 30,
    rows: 6,
    output: [
      'normal ' + link('https://example.com/normal', 'link') + '\r\n',
      `${esc}[?1049h${esc}[?1006h`,
      link('https://example.com/test', 'alt screen'),
    ],
  },
  palette: {
    cols: 20,
    rows: 4,
    output: [
      `${esc}]4;1;rgb:ff/00/00${esc}\\${esc}]4;200;rgb:12/34/56${esc}\\`,
      `${esc}]10;rgb:aa/bb/cc${esc}\\${esc}]11;rgb:01/02/03${esc}\\${esc}]12;rgb:fe/dc/ba${esc}\\`,
      `${esc}[31mred${esc}[0m`,
    ],
  },
  image: {
    cols: 20,
    rows: 8,
    output: ['before\r\n', `${esc}]${inlineImageOsc};${'a'.repeat(32)};6;3\x07`, '\r\nafter'],
  },
}

const directory = fileURLToPath(new URL('.', import.meta.url))
for (const [name, sample] of Object.entries(samples)) {
  const terminal = new Terminal({
    allowProposedApi: true,
    cols: sample.cols,
    rows: sample.rows,
    scrollback: scrollbackLines(sample.scrollback),
    logLevel: 'off',
  })
  terminal.loadAddon(new Unicode11Addon())
  terminal.unicode.activeVersion = '11'
  headlessColors(terminal, () => {})
  terminal.parser.registerOscHandler(inlineImageOsc, data => {
    const placement = parsePlacement(data)
    if (placement) placeImage(terminal, placement)
    return true
  })
  for (const text of sample.output) writeHeadless(terminal, text)
  // The parts as they cross the wire.
  const parts = [...checkpoint(terminal, scrollbackLines(sample.scrollback))].map(part =>
    JSON.parse(JSON.stringify(part)),
  )
  terminal.dispose()
  const events: object[] = []
  let seq = 0
  const rendering = new NativeRendering(
    1,
    (event, payload) => events.push({ event, ...payload }),
    () => ++seq,
    reason => {
      throw new Error(`${name}: ${reason}`)
    },
  )
  rendering.begin(sample.scrollback)
  for (const part of parts) rendering.restore({ type: 'restore', checkpoint: part }, () => {})
  rendering.flush(() => {})
  const fixture = { scrollback: sample.scrollback ?? null, parts, events }
  writeFileSync(`${directory}${name}.json`, JSON.stringify(fixture, null, 1) + '\n')
}
