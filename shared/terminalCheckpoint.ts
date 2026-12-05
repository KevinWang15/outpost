import { parseTileUri, tileUri, type ImageTile, type InlinePlacement } from './inlineImages'
import { terminalService, terminalSize } from './terminalService'
import { terminalTheme } from './terminalTheme'
import type { Attributes, BufferState, CellLine, Checkpoint, CheckpointLink, CheckpointState } from './terminalState'
import type { TerminalLike, XtermAttributes, XtermBuffer, XtermCore, XtermLink } from './xtermInternals'

/** The only xterm-internal adapter in Outpost. Pinned to the 6.0 buffer layout
 * (headless 6.0.0 / our browser 6.0.1 patch). A schema bump is required when
 * upgrading that layout. We transfer cells, not replayed escape sequences:
 * restoring cannot ring bells, run clipboard commands or answer old queries.
 * Snapshot parts are bounded and share output ordering/backpressure. */
type CapturedLine = Omit<CellLine, 'cells' | 'repeat'> & { cells: Uint32Array }

function core(terminal: TerminalLike): XtermCore {
  // This is the sole unchecked engine boundary; keep all private reads typed
  // after verifying the services and methods on which checkpoint restoration relies.
  const value = (terminal as TerminalLike & { _core?: XtermCore })._core
  if (
    !value?._bufferService?.buffers?.normal?.lines ||
    !value._bufferService.buffers.alt?.lines ||
    !value._inputHandler?._curAttrData?.extended ||
    !value._inputHandler._parser ||
    typeof value._inputHandler.lineFeed !== 'function' ||
    typeof value._inputHandler._dirtyRowTracker?.markDirty !== 'function' ||
    !value.coreService ||
    !value.optionsService ||
    !value.coreMouseService ||
    typeof value._charsetService?.setgLevel !== 'function' ||
    !(value._oscLinkService?._dataByLinkId instanceof Map) ||
    !(value._oscLinkService._entriesWithId instanceof Map) ||
    typeof value._oscLinkService._removeMarkerFromLink !== 'function' ||
    typeof value._oscLinkService.registerLink !== 'function' ||
    typeof value._bufferService.buffers.normal.getBlankLine !== 'function' ||
    typeof value._bufferService.buffers.normal.clearAllMarkers !== 'function' ||
    typeof value._bufferService.buffers.normal.lines.set !== 'function' ||
    typeof value._bufferService._onScroll?.fire !== 'function' ||
    (value._themeService && typeof value._handleColorEvent !== 'function')
  )
    throw new Error('Unsupported xterm checkpoint engine')
  return value
}

const attributes = (value: XtermAttributes): Attributes => ({
  fg: value.fg,
  bg: value.bg,
  ext: value.extended._ext,
  url: value.extended.urlId,
})
function restoreAttributes(target: XtermAttributes, source: Attributes) {
  target.fg = source.fg
  target.bg = source.bg
  target.extended = target.extended.clone()
  target.extended.ext = source.ext
  target.extended.urlId = source.url
}

function encode(data: Uint32Array): string {
  const bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
  let text = ''
  for (let index = 0; index < bytes.length; index += 4096)
    text += String.fromCharCode(...bytes.subarray(index, index + 4096))
  return btoa(text)
}

const bufferState = (buffer: XtermBuffer): BufferState => ({
  x: buffer.x,
  y: buffer.y,
  ybase: buffer.ybase,
  scrollTop: buffer.scrollTop,
  scrollBottom: buffer.scrollBottom,
  tabs: buffer.tabs,
  savedX: buffer.savedX,
  savedY: buffer.savedY,
  savedCharset: buffer.savedCharset,
  savedAttributes: attributes(buffer.savedCurAttrData),
})

/** Capture owned cells and metadata atomically. Encoding and transport can then
 * yield between parts while the live PTY continues changing its own buffers. */
export function checkpoint(
  terminal: TerminalLike,
  history: number = terminalService.scrollback,
): Generator<Checkpoint> {
  const c = core(terminal),
    buffers = c._bufferService.buffers,
    input = c._inputHandler
  if (input._parser.currentState !== 0) throw new Error('Checkpoint requires a complete terminal sequence')
  const omitted = Math.max(0, buffers.normal.ybase - history)
  const normal = bufferState(buffers.normal)
  normal.ybase -= omitted
  normal.savedY = Math.max(0, normal.savedY - omitted)
  const begin: Extract<Checkpoint, { part: 'begin' }> = {
    part: 'begin',
    version: 3,
    cols: terminal.cols,
    rows: terminal.rows,
    state: structuredClone({
      active: buffers.active === buffers.alt ? 'alt' : 'normal',
      normal,
      alt: bufferState(buffers.alt),
      modes: c.coreService.modes,
      dec: c.coreService.decPrivateModes,
      cursorBlink: c.optionsService.rawOptions.cursorBlink,
      cursorHidden: c.coreService.isCursorHidden,
      cursorInitialized: c.coreService.isCursorInitialized,
      mouseProtocol: c.coreMouseService.activeProtocol,
      mouseEncoding: c.coreMouseService.activeEncoding,
      attributes: attributes(input._curAttrData),
      charsets: c._charsetService._charsets,
      glevel: c._charsetService.glevel,
      title: input._windowTitle,
      icon: input._iconName,
      titleStack: input._windowTitleStack,
      iconStack: input._iconNameStack,
      join: input._parser.precedingJoinState,

      nextLink: c._oscLinkService._nextId,
      colors: c.outpostColors ?? {},
    }),
  }
  const linkIds = new Set([begin.state.attributes.url, normal.savedAttributes.url, begin.state.alt.savedAttributes.url])
  const captured: { name: 'normal' | 'alt'; lines: (CapturedLine | undefined)[] }[] = []
  for (const name of ['normal', 'alt'] as const) {
    const buffer = buffers[name]
    const lines: CapturedLine[] = []
    for (let index = name === 'normal' ? omitted : 0; index < buffer.lines.length; index++) {
      const line = buffer.lines.get(index)
      // Only native typed-array copies belong in the atomic phase. Run-length
      // scanning/encoding happens in the yielded parts below, not on the PTY's
      // critical path. Raw cell storage is bounded by the terminal dimensions.
      const extended: CellLine['extended'] = []
      for (const [col, attr] of Object.entries(line._extendedAttrs)) {
        if (!attr || Number(col) >= terminal.cols) continue
        extended.push([Number(col), attr._ext, attr.urlId])
        if (attr.urlId) linkIds.add(attr.urlId)
      }
      lines.push({
        cells: line._data.slice(0, terminal.cols * 3),
        wrapped: line.isWrapped,
        combined: { ...line._combined },
        extended,
      })
    }
    captured.push({ name, lines })
  }
  // Capture only links referenced by this viewer's window. Keep metadata frames bounded
  // even when a long-running shell has printed thousands of distinct hyperlinks.
  const links: CheckpointLink[] = []
  for (const id of linkIds) {
    const entry = c._oscLinkService._dataByLinkId.get(id)
    if (entry) links.push([id, { ...entry.data }])
  }
  return parts()

  function* parts(): Generator<Checkpoint> {
    try {
      yield begin
      for (let i = 0; i < links.length; i += 8) yield { part: 'links', links: links.slice(i, i + 8) }
      for (const { name, lines } of captured) {
        for (let first = 0; first < lines.length; first += 8) {
          const encoded: CellLine[] = []
          for (let index = first; index < Math.min(first + 8, lines.length); index++) {
            const line = lines[index]!
            const cells = line.cells
            let columns = begin.cols
            while (columns > 1) {
              const end = (columns - 1) * 3
              if (
                cells[end] !== cells[end - 3] ||
                cells[end + 1] !== cells[end - 2] ||
                cells[end + 2] !== cells[end - 1]
              )
                break
              columns--
            }
            encoded.push({ ...line, cells: encode(cells.subarray(0, columns * 3)), repeat: begin.cols - columns })
            lines[index] = undefined // Release cells as soon as this part owns their encoding.
          }
          yield { part: 'lines', buffer: name, first, lines: encoded }
        }
      }
      yield { part: 'end' }
    } finally {
      captured.length = 0
    }
  }
}

/** xterm's flag for a cell whose extended attributes (underline style, link) apply. */
const hasExtended = 0x10000000

/** Place an inline image at the cursor, the same way in the machine's grid and in
 * each viewer: every cell it covers links to its tile, so text written over the
 * image or an erase removes that part, and its rows scroll and restore with the
 * cells. An iTerm2 image advances the cursor to its last row, in its first column. */
export function placeImage(terminal: TerminalLike, placement: InlinePlacement) {
  const c = core(terminal)
  const buffer = c._bufferService.buffers.active
  const input = c._inputHandler
  const left = Math.min(buffer.x, terminal.cols - 1)
  const cols = Math.min(placement.cols, terminal.cols - left)
  const rows = placement.fixed ? Math.min(placement.rows, terminal.rows - buffer.y) : placement.rows
  for (let row = 0; row < rows; row++) {
    const y = buffer.y + (placement.fixed ? row : 0)
    const line = buffer.lines.get(buffer.ybase + y)
    const tile: ImageTile = { ...placement, row, left }
    const link = c._oscLinkService.registerLink({
      id: tileUri(tile),
      uri: tileUri(tile),
    })
    if (y !== buffer.y) c._oscLinkService.addLineToLink(link, buffer.ybase + y)
    for (let x = left; x < left + cols; x++) {
      const extended = line._data[x * 3 + 2] & hasExtended && line._extendedAttrs[x]
      const attr = extended ? extended.clone() : input._curAttrData.extended.clone()
      if (!extended) attr.ext = 0
      attr.urlId = link
      line._extendedAttrs[x] = attr
      line._data[x * 3 + 2] |= hasExtended
    }
    input._dirtyRowTracker.markDirty(y)
    if (!placement.fixed && row + 1 < rows) input.lineFeed()
  }
  if (!placement.fixed) buffer.x = left
}

/** Remove Kitty previews from the current screen, preserving text and styling. */
export function removeImages(terminal: TerminalLike, id?: string) {
  const c = core(terminal)
  const buffer = c._bufferService.buffers.active
  const links = c._oscLinkService._dataByLinkId
  for (let row = 0; row < terminal.rows; row++) {
    const line = buffer.lines.get(buffer.ybase + row)
    for (const [key, attr] of Object.entries(line._extendedAttrs)) {
      const uri = links.get(attr?.urlId)?.data.uri
      if (!uri?.startsWith(`outpost-image:${id ? `${id}/` : ''}`) || !uri.endsWith('/fixed')) continue
      const x = Number(key)
      const replacement = attr.clone()
      replacement.urlId = 0
      if (replacement.ext) line._extendedAttrs[x] = replacement
      else {
        delete line._extendedAttrs[x]
        line._data[x * 3 + 2] &= ~hasExtended
      }
      c._inputHandler._dirtyRowTracker.markDirty(row)
    }
  }
}

/** Image tiles by link ID, for the images any cell still shows. */
export function imageLinks(terminal: TerminalLike) {
  const tiles = new Map<number, ImageTile>()
  for (const [id, entry] of core(terminal)._oscLinkService._dataByLinkId) {
    const tile = entry.data.uri.startsWith('outpost-image:') ? parseTileUri(entry.data.uri) : null
    if (tile) tiles.set(id, tile)
  }
  return tiles
}

/** The image tiles on one row of the viewport, as runs of adjacent cells. */
export function rowImageTiles(terminal: TerminalLike, row: number, links: Map<number, ImageTile>) {
  const buffer = core(terminal)._bufferService.buffers.active
  const line = buffer.lines.get(buffer.ydisp + row)
  const runs: { tile: ImageTile; start: number; end: number }[] = []
  if (!line) return runs
  for (const [key, attr] of Object.entries(line._extendedAttrs)) {
    const x = Number(key)
    if (x >= terminal.cols || !(line._data[x * 3 + 2] & hasExtended)) continue
    const tile = attr && links.get(attr.urlId)
    if (!tile || (tile.fixed && buffer.ybase !== buffer.ydisp)) continue
    const last = runs.at(-1)
    if (last && last.tile === tile && last.end === x) last.end = x + 1
    else runs.push({ tile, start: x, end: x + 1 })
  }
  return runs
}

/** The browser renderer's cell size in CSS pixels, once it has measured one. */
export function terminalCellSize(terminal: TerminalLike) {
  const cell = core(terminal)._renderService?.dimensions.css.cell
  return cell && cell.width > 0 && cell.height > 0 ? { width: cell.width, height: cell.height } : null
}

/** Clear the active screen/history while keeping the cursor line. Unlike
 * xterm.clear(), this also clears content below a cursor already on row zero.
 * Both engines use this adapter so checkpoints and live viewers agree. */
export function clearTerminal(terminal: TerminalLike) {
  const c = core(terminal)
  const buffer = c._bufferService.buffers.active
  const line = buffer.lines.get(buffer.ybase + buffer.y)
  const links = c._oscLinkService
  const retained = new Set(Object.values(line._extendedAttrs).map(attr => attr?.urlId))
  retained.add(c._inputHandler._curAttrData.extended.urlId)
  const entries = [...retained].map(id => links._dataByLinkId.get(id)).filter(entry => entry !== undefined)
  buffer.clearAllMarkers()
  line.isWrapped = false
  buffer.lines.set(0, line)
  // CircularList.length truncates logically but retains the old array slots.
  // Drop those references too so clearing actually releases discarded history.
  for (let row = 1; row < buffer.lines.length; row++) buffer.lines.set(row, undefined)
  buffer.lines.length = 1
  buffer.y = buffer.ybase = buffer.ydisp = 0
  const extended = c._inputHandler._curAttrData.extended.clone()
  extended.ext = 0
  extended.urlId = 0
  for (let row = 1; row < terminal.rows; row++)
    buffer.lines.push(buffer.getBlankLine({ fg: 0, bg: 0, extended }, false))
  // Discarded rows release their OSC 8 entries; retained links get fresh markers.
  for (const entry of entries) {
    links._dataByLinkId.set(entry.id, entry)
    if (entry.key) links._entriesWithId.set(entry.key, entry)
    const marker = buffer.addMarker(0)
    entry.lines.push(marker)
    marker.onDispose(() => links._removeMarkerFromLink(entry, marker))
  }
  c._bufferService.isUserScrolling = false
  c._bufferService._onScroll.fire(0)
  terminal.refresh?.(0, terminal.rows - 1)
}

export class CheckpointReader {
  private state: CheckpointState | null = null
  constructor(
    private terminal: TerminalLike,
    private history: number = terminalService.scrollback,
  ) {}

  accept(part: Checkpoint) {
    const terminal = this.terminal
    if (part.part === 'begin') {
      if (
        part.version !== 3 ||
        !terminalSize(part.cols, part.rows) ||
        !Number.isSafeInteger(part.state.normal.ybase) ||
        part.state.normal.ybase < 0 ||
        part.state.normal.ybase > this.history ||
        part.state.alt.ybase !== 0
      )
        throw new Error('Unsupported terminal checkpoint')
      terminal.reset()
      terminal.resize(part.cols, part.rows)
      const c = core(terminal)
      c._bufferService.buffers.normal.lines.length = 0
      c._bufferService.buffers.alt.lines.length = 0
      c._oscLinkService._dataByLinkId.clear()
      c._oscLinkService._entriesWithId.clear()
      this.state = part.state
      return
    }
    if (!this.state) throw new Error('Missing checkpoint header')
    const c = core(terminal),
      buffers = c._bufferService.buffers,
      input = c._inputHandler
    if (part.part === 'links') {
      if (part.links.length > 8) throw new Error('Invalid checkpoint links')
      const links = c._oscLinkService
      for (const [id, data] of part.links) {
        if (!Number.isSafeInteger(id) || id <= 0 || links._dataByLinkId.has(id) || typeof data.uri !== 'string')
          throw new Error('Invalid checkpoint link')
        const entry: XtermLink = {
          id,
          data,
          lines: [],
          ...(data.id !== undefined ? { key: `${data.id};;${data.uri}` } : {}),
        }
        links._dataByLinkId.set(id, entry)
        if (entry.key) links._entriesWithId.set(entry.key, entry)
      }
      return
    }
    if (part.part === 'lines') {
      if (!['normal', 'alt'].includes(part.buffer) || part.lines.length > 8) throw new Error('Invalid checkpoint lines')
      const buffer = buffers[part.buffer]
      const limit = terminal.rows + (part.buffer === 'normal' ? this.state.normal.ybase : 0)
      if (part.first !== buffer.lines.length || part.first + part.lines.length > limit)
        throw new Error('Invalid checkpoint length')
      for (const data of part.lines) {
        const bytes = Uint8Array.from(atob(data.cells), char => char.charCodeAt(0))
        const columns = bytes.length / 12
        if (
          !Number.isInteger(columns) ||
          columns < 1 ||
          columns > terminal.cols ||
          !Number.isInteger(data.repeat) ||
          data.repeat !== terminal.cols - columns
        )
          throw new Error('Invalid checkpoint cells')
        const line = buffer.getBlankLine(input._curAttrData, data.wrapped)
        const cells = new Uint32Array(bytes.buffer)
        line._data.set(cells)
        const last = (columns - 1) * 3
        for (let column = columns; column < terminal.cols; column++) {
          line._data[column * 3] = cells[last]
          line._data[column * 3 + 1] = cells[last + 1]
          line._data[column * 3 + 2] = cells[last + 2]
        }
        line._combined = { ...data.combined }
        for (const [column, ext, url] of data.extended) {
          if (!Number.isInteger(column) || column < 0 || column >= terminal.cols)
            throw new Error('Invalid cell attribute')
          const attr = input._curAttrData.extended.clone()
          attr.ext = ext
          attr.urlId = url
          line._extendedAttrs[column] = attr
        }
        buffer.lines.push(line)
      }
      return
    }
    if (part.part !== 'end') throw new Error('Invalid checkpoint part')
    const state = this.state
    if (state.active === 'alt') buffers.activateAltBuffer()
    for (const name of ['normal', 'alt'] as const) {
      const buffer = buffers[name],
        saved = state[name]
      for (const field of ['x', 'y', 'ybase', 'scrollTop', 'scrollBottom', 'savedX', 'savedY'] as const)
        buffer[field] = saved[field]
      buffer.ydisp = buffer.ybase
      buffer.tabs = { ...saved.tabs }
      buffer.savedCharset = saved.savedCharset
      restoreAttributes(buffer.savedCurAttrData, saved.savedAttributes)
    }
    c.coreService.modes = { ...state.modes }
    c.coreService.decPrivateModes = { ...state.dec }
    c.optionsService.options.cursorBlink = state.cursorBlink
    c.coreService.isCursorHidden = state.cursorHidden
    c.coreService.isCursorInitialized = state.cursorInitialized
    c.coreMouseService.activeProtocol = state.mouseProtocol
    c.coreMouseService.activeEncoding = state.mouseEncoding
    restoreAttributes(input._curAttrData, state.attributes)
    c._charsetService._charsets = [...state.charsets]
    c._charsetService.setgLevel(state.glevel)
    input._windowTitle = state.title
    input._iconName = state.icon
    input._windowTitleStack = state.titleStack
    input._iconNameStack = state.iconStack
    input._parser.precedingJoinState = state.join
    c.outpostColors = { ...state.colors }
    if (c._themeService) {
      c._themeService.restoreColor()
      for (const [index, color] of Object.entries(state.colors))
        c._handleColorEvent([{ type: 1, index: Number(index), color }])
    }
    // Preserve OSC 8 IDs and attach their lifetime to the restored buffer lines.
    const links = c._oscLinkService
    links._nextId = state.nextLink
    for (const name of ['normal', 'alt'] as const) {
      const buffer = buffers[name]
      for (let row = 0; row < buffer.lines.length; row++) {
        const ids = new Set(Object.values(buffer.lines.get(row)._extendedAttrs).map(attr => attr?.urlId))
        for (const id of ids) {
          const entry = links._dataByLinkId.get(id)
          if (!entry) continue
          const marker = buffer.addMarker(row)
          entry.lines.push(marker)
          marker.onDispose(() => links._removeMarkerFromLink(entry, marker))
        }
      }
    }
    c._bufferService._onScroll.fire(buffers.active.ydisp)
    terminal.refresh?.(0, terminal.rows - 1)
    this.state = null
  }
}

/** Only the target answers terminal queries. User input, mouse and focus events
 * still originate in the renderer. This avoids duplicate replies and allows
 * the harness to negotiate its terminal even while nobody is attached. */
export function remoteTerminalReplies(terminal: TerminalLike) {
  const service = core(terminal).coreService
  const original = service.triggerDataEvent
  service.triggerDataEvent = function (data: string, user = false) {
    if (user || data === '\x1b[I' || data === '\x1b[O') original.call(this, data, user)
  }
}

/** Headless has synchronous handlers only. Processing in the PTY callback
 * bounds the parser queue and makes checkpoints and resizes atomic. */
export function writeHeadless(terminal: TerminalLike, text: string) {
  const engine = core(terminal)
  if (typeof engine.writeSync !== 'function') throw new Error('Unsupported headless xterm engine')
  engine.writeSync(text)
}

/** The public fit addon uses cached cell metrics. Re-measure after visibility,
 * font loading or display changes without resizing/mutating either buffer. Keep
 * this browser-only private API alongside the other pinned xterm internals. */
export function refreshTerminalMetrics(terminal: TerminalLike) {
  const metrics = core(terminal)._charSizeService
  if (typeof metrics?.measure !== 'function') throw new Error('Unsupported browser xterm engine')
  metrics.measure()
}

/** Headless xterm emits color requests but has no browser theme service. Keep
 * the same palette and answer queries locally, including during disconnection. */
export function headlessColors(terminal: TerminalLike, reply: (data: string) => void) {
  const c = core(terminal)
  const names = [
    'black',
    'red',
    'green',
    'yellow',
    'blue',
    'magenta',
    'cyan',
    'white',
    'brightBlack',
    'brightRed',
    'brightGreen',
    'brightYellow',
    'brightBlue',
    'brightMagenta',
    'brightCyan',
    'brightWhite',
  ] as const
  const rgb = (hex: string) => [1, 3, 5].map(start => parseInt(hex.slice(start, start + 2), 16))
  const defaults = names.map(name => rgb(terminalTheme[name]))
  const levels = [0, 95, 135, 175, 215, 255]
  for (let index = 0; index < 216; index++)
    defaults.push([levels[Math.floor(index / 36) % 6], levels[Math.floor(index / 6) % 6], levels[index % 6]])
  for (let index = 0; index < 24; index++) defaults.push([8 + index * 10, 8 + index * 10, 8 + index * 10])
  defaults.push(rgb(terminalTheme.foreground), rgb(terminalTheme.background), rgb(terminalTheme.cursor))
  c.outpostColors = {}
  c._inputHandler.onRequestReset(() => {
    c.outpostColors = {}
  })
  return c._inputHandler.onColor(requests => {
    const colors = (c.outpostColors ??= {})
    for (const request of requests) {
      if (request.type === 1) colors[request.index] = request.color
      else if (request.type === 2) {
        if (request.index === undefined) {
          for (let index = 0; index < 256; index++) delete colors[index]
        } else delete colors[request.index]
      } else {
        const color: number[] = colors[request.index] ?? defaults[request.index]
        const identifier = request.index < 256 ? `4;${request.index}` : String(request.index - 246)
        reply(
          `\x1b]${identifier};rgb:${color.map(channel => channel.toString(16).padStart(2, '0').repeat(2)).join('/')}\x1b\\`,
        )
      }
    }
  })
}
