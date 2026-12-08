import type { Terminal } from '@xterm/xterm'
import { parseTileUri, tileUri, type ImageTile, type InlinePlacement } from '../../shared/inlineImages'

interface XtermExtendedAttr {
  _ext: number
  ext: number
  urlId: number
  clone(): XtermExtendedAttr
}

interface XtermAttributes {
  fg: number
  bg: number
  extended: XtermExtendedAttr
}

interface XtermLine {
  _data: Uint32Array
  _extendedAttrs: Record<number, XtermExtendedAttr>
  isWrapped: boolean
}

interface XtermLines {
  length: number
  get(index: number): XtermLine
  set(index: number, value: XtermLine | undefined): void
  push(line: XtermLine): void
}

interface XtermMarker {
  onDispose(listener: () => void): void
}

interface XtermBuffer {
  x: number
  y: number
  ybase: number
  ydisp: number
  lines: XtermLines
  getBlankLine(attr: XtermAttributes, wrapped?: boolean): XtermLine
  addMarker(offset: number): XtermMarker
  clearAllMarkers(): void
}

interface XtermLink {
  id: number
  key?: string
  data: { id?: string; uri: string }
  lines: XtermMarker[]
}

interface XtermCore {
  _bufferService: {
    buffers: { normal: XtermBuffer; alt: XtermBuffer; active: XtermBuffer }
    isUserScrolling: boolean
    _onScroll: { fire(ydisp: number): void }
  }
  _inputHandler: {
    _curAttrData: XtermAttributes
    _dirtyRowTracker: { markDirty(row: number): void }
    lineFeed(): void
  }
  coreService: {
    triggerDataEvent(data: string, user?: boolean): void
  }
  _oscLinkService: {
    _dataByLinkId: Map<number, XtermLink>
    _entriesWithId: Map<string, XtermLink>
    registerLink(data: { id?: string; uri: string }): number
    addLineToLink(linkId: number, y: number): void
    _removeMarkerFromLink(link: XtermLink, marker: XtermMarker): void
  }
  _charSizeService?: { measure(): void }
  _renderService?: { dimensions: { css: { cell: { width: number; height: number } } } }
}

/** Minimal browser-only xterm 6.0 helper surface (no checkpoint serialization or bit-packing). */
function core(terminal: Terminal): XtermCore {
  const value = (terminal as Terminal & { _core?: XtermCore })._core
  if (
    !value?._bufferService?.buffers?.normal?.lines ||
    !value._bufferService.buffers.alt?.lines ||
    !value._inputHandler?._curAttrData?.extended ||
    !value.coreService ||
    !(value._oscLinkService?._dataByLinkId instanceof Map)
  )
    throw new Error('Unsupported xterm browser engine')
  return value
}

const hasExtended = 0x10000000

/** Suppress browser xterm automatic replies to terminal queries (DA, DSR, OSC color queries).
 * The Rust machine daemon (`HeadlessTerm`) is the sole authority for terminal query replies;
 * user input, mouse events, and focus in/out reports still originate in the browser. */
export function remoteTerminalReplies(terminal: Terminal) {
  const service = core(terminal).coreService
  const original = service.triggerDataEvent
  service.triggerDataEvent = function (data: string, user = false) {
    if (user || data === '\x1b[I' || data === '\x1b[O') original.call(this, data, user)
  }
}

/** Re-measure cached font/cell metrics after visibility, DPI, or font loading changes. */
export function refreshTerminalMetrics(terminal: Terminal) {
  const metrics = core(terminal)._charSizeService
  if (typeof metrics?.measure !== 'function') throw new Error('Unsupported browser xterm engine')
  metrics.measure()
}

/** Measured cell size in CSS pixels, once available. */
export function terminalCellSize(terminal: Terminal) {
  const cell = core(terminal)._renderService?.dimensions.css.cell
  return cell && cell.width > 0 && cell.height > 0 ? { width: cell.width, height: cell.height } : null
}

/** Clear active screen & scrollback while preserving the cursor row on line 0. */
export function clearTerminal(terminal: Terminal) {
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
  for (let row = 1; row < buffer.lines.length; row++) buffer.lines.set(row, undefined)
  buffer.lines.length = 1
  buffer.y = buffer.ybase = buffer.ydisp = 0
  const extended = c._inputHandler._curAttrData.extended.clone()
  extended.ext = 0
  extended.urlId = 0
  for (let row = 1; row < terminal.rows; row++)
    buffer.lines.push(buffer.getBlankLine({ fg: 0, bg: 0, extended }, false))
  for (const entry of entries) {
    links._dataByLinkId.set(entry.id, entry)
    if (entry.key) links._entriesWithId.set(entry.key, entry)
    const marker = buffer.addMarker(0)
    entry.lines.push(marker)
    marker.onDispose(() => links._removeMarkerFromLink(entry, marker))
  }
  c._bufferService.isUserScrolling = false
  c._bufferService._onScroll.fire(0)
  terminal.refresh(0, terminal.rows - 1)
}

/** Apply an OSC 7502 inline image placement on the active grid. */
export function placeImage(terminal: Terminal, placement: InlinePlacement) {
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
    const uri = tileUri(tile)
    const id = `outpost-image-${placement.id}-${row}-${left}${placement.fixed ? '-fixed' : ''}`
    const link = c._oscLinkService.registerLink({ id, uri })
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

/** Remove fixed (Kitty) preview tiles from the active screen, preserving underlying text & styling. */
export function removeImages(terminal: Terminal, id?: string) {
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

/** Image tiles by link ID for every `outpost-image:` hyperlink currently active in xterm. */
export function imageLinks(terminal: Terminal) {
  const tiles = new Map<number, ImageTile>()
  for (const [id, entry] of core(terminal)._oscLinkService._dataByLinkId) {
    const tile = entry.data.uri.startsWith('outpost-image:') ? parseTileUri(entry.data.uri) : null
    if (tile) tiles.set(id, tile)
  }
  return tiles
}

/** Adjacent runs of image tiles on a single viewport row. */
export function rowImageTiles(terminal: Terminal, row: number, links: Map<number, ImageTile>) {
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
