// Inline images: iTerm2's sequence becomes a placement the machine's grid and the
// viewers apply alike, and a restored screen still shows each image's tiles.
import assert from 'node:assert/strict'
import test from 'node:test'
import headless from '@xterm/headless'
import { imageBox, imageHeader, inlineImageOsc, parseImageCommand, parseTileUri } from '../../shared/inlineImages'
import {
  checkpoint,
  CheckpointReader,
  imageLinks,
  placeImage,
  removeImages,
  rowImageTiles,
  writeHeadless,
} from '../../shared/terminalCheckpoint'
import { InlineImageRewriter, InlineImageStore } from '../../machine/inlineImages'
import { Sequences } from '../../machine/sequences'

/** A PNG header and nothing else: enough for its type and size. */
function png(width: number, height: number) {
  const bytes = Buffer.alloc(33)
  Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]).copy(bytes)
  bytes.writeUInt32BE(13, 8)
  bytes.write('IHDR', 12, 'ascii')
  bytes.writeUInt32BE(width, 16)
  bytes.writeUInt32BE(height, 20)
  return bytes
}
const iterm = (bytes: Buffer, options = 'inline=1') => `\x1b]1337;File=${options}:${bytes.toString('base64')}\x07`
const kitty = (body: string) => `\x1b_G${body}\x1b\\`

function terminal(cols = 40, rows = 12) {
  const term = new headless.Terminal({ cols, rows, scrollback: 1000, allowProposedApi: true, logLevel: 'off' })
  term.parser.registerOscHandler(inlineImageOsc, data => {
    const command = parseImageCommand(data)
    if (command?.kind === 'place') placeImage(term, command.placement)
    if (command?.kind === 'remove') removeImages(term, command.id)
    return true
  })
  return term
}

test('image headers give the type and size of PNG, GIF, JPEG and WebP', () => {
  assert.deepEqual(imageHeader(png(640, 480)), { mime: 'image/png', width: 640, height: 480 })
  const gif = Buffer.from('GIF89a\x20\x03\x58\x02', 'latin1')
  assert.deepEqual(imageHeader(gif), { mime: 'image/gif', width: 800, height: 600 })
  // SOI, an APP0 segment, then a baseline frame of 300 wide and 200 high.
  const jpeg = Buffer.from([0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0, 0xff, 0xc0, 0, 11, 8, 0, 200, 1, 44, 3, 0, 0, 0])
  assert.deepEqual(imageHeader(jpeg), { mime: 'image/jpeg', width: 300, height: 200 })
  const webp = Buffer.alloc(30)
  webp.write('RIFF', 0, 'ascii')
  webp.write('WEBPVP8X', 8, 'ascii')
  webp.writeUIntLE(1023, 24, 3)
  webp.writeUIntLE(511, 27, 3)
  assert.deepEqual(imageHeader(webp), { mime: 'image/webp', width: 1024, height: 512 })
  assert.equal(imageHeader(Buffer.from('<svg></svg>')), null)
})

test('image boxes follow iTerm2: cells, pixels, percent or auto, keeping the shape, within the screen', () => {
  const screen = { cols: 80, rows: 24 }
  const image = { width: 900, height: 450 }
  // 40 cells of 9 px are 360 px wide; half of that is 180 px, ten 18 px rows.
  assert.deepEqual(imageBox({ width: '40' }, image, screen), { cols: 40, rows: 10 })
  assert.deepEqual(imageBox({ width: '360px' }, image, screen), { cols: 40, rows: 10 })
  assert.deepEqual(imageBox({ width: '50%' }, image, screen), { cols: 40, rows: 10 })
  assert.deepEqual(imageBox({ height: '5' }, image, screen), { cols: 20, rows: 5 })
  assert.deepEqual(imageBox({ width: '10', height: '10', preserveAspectRatio: '0' }, image, screen), {
    cols: 10,
    rows: 10,
  })
  // Native size, then scaled down to the screen.
  assert.deepEqual(imageBox({}, { width: 90, height: 36 }, screen), { cols: 10, rows: 2 })
  assert.deepEqual(imageBox({}, { width: 7200, height: 360 }, screen), { cols: 80, rows: 2 })
  assert.equal(imageBox({ width: 'wide' }, image, screen), null)
})

test('the machine replaces an image with a placement, keeps its bytes once, and drops what it cannot show', () => {
  const store = new InlineImageStore(() => new Set())
  const rewriter = new InlineImageRewriter(store)
  const image = png(900, 450)
  const screen = { cols: 80, rows: 24 }
  const out = rewriter.rewrite(`before${iterm(image, 'inline=1;width=40')}after`, screen)
  const match = new RegExp(`^before\\x1b\\]${inlineImageOsc};([0-9a-f]{32});40;10\\x07after$`).exec(out)
  assert.ok(match, JSON.stringify(out))
  const id = match[1]
  assert.deepEqual(store.read(id, 0), { mime: 'image/png', size: image.length, chunk: image })
  // A redraw sends the same image again: same ID.
  assert.ok(rewriter.rewrite(iterm(image, 'inline=1;width=40'), screen).includes(id))
  // A download, an unknown format and a broken sequence leave nothing behind.
  assert.equal(rewriter.rewrite(`a${iterm(image, 'inline=0')}b`, screen), 'ab')
  assert.equal(rewriter.rewrite(`a${iterm(Buffer.from('not an image'))}b`, screen), 'ab')
  assert.equal(rewriter.rewrite('a\x1b]1337;File=inline=1\x07b', screen), 'ab')
  assert.equal(store.read(id, 1), null)
})

test('an image drawn into rows a TUI reserved takes those rows, even when the move arrived earlier', () => {
  const store = new InlineImageStore(() => new Set())
  const screen = { cols: 80, rows: 24 }
  // Pi's layout: the image's own height is 10 rows, but it reserved 11.
  const tall = png(900, 450)
  assert.ok(
    new InlineImageRewriter(store)
      .rewrite(`\x1b[10A${iterm(tall, 'inline=1;width=40')}`, screen)
      .endsWith(';40;11\x07'),
  )
  const split = new InlineImageRewriter(store)
  split.rewrite('\r\n\x1b[2K\x1b[10A', screen)
  assert.ok(split.rewrite(iterm(tall, 'inline=1;width=40'), screen).endsWith(';40;11\x07'))
  // A move unrelated to the image's height changes nothing.
  assert.ok(
    new InlineImageRewriter(store).rewrite(`\x1b[3A${iterm(tall, 'inline=1;width=40')}`, screen).endsWith(';40;10\x07'),
  )
  assert.ok(
    new InlineImageRewriter(store)
      .rewrite(`x\x1b[9A ${iterm(tall, 'inline=1;width=40')}`, screen)
      .endsWith(';40;10\x07'),
  )
})

test('a placement links its cells to tiles, moves the cursor to its last row, and survives a restore', () => {
  const term = terminal()
  const store = new InlineImageStore(() => new Set([...imageLinks(term).values()].map(tile => tile.id)))
  const out = new InlineImageRewriter(store).rewrite(`ab${iterm(png(90, 54), 'inline=1;width=10')}`, term)
  writeHeadless(term, out + 'X')
  // Three rows of ten cells from column 2; the cursor ended on the last row, in column 2.
  const buffer = term.buffer.active
  assert.equal(buffer.cursorY, 2)
  assert.equal(buffer.getLine(2)!.translateToString(true), '  X')
  const runs = (target: headless.Terminal, row: number) =>
    rowImageTiles(target, row, imageLinks(target)).map(run => [run.tile.row, run.tile.left, run.start, run.end])
  assert.deepEqual(runs(term, 0), [[0, 2, 2, 12]])
  // The X overwrote one cell of the last row: that tile is gone.
  assert.deepEqual(runs(term, 2), [[2, 2, 3, 12]])
  const tiles = [...imageLinks(term).values()]
  assert.equal(tiles.length, 3)
  assert.deepEqual(parseTileUri(`outpost-image:${tiles[0].id}/0/2/10/3`), tiles[0])

  const copy = terminal()
  const reader = new CheckpointReader(copy)
  for (const part of checkpoint(term)) reader.accept(JSON.parse(JSON.stringify(part)))
  for (const row of [0, 1, 2]) assert.deepEqual(runs(copy, row), runs(term, row))
  // Erasing the screen removes the image, and the store lets its bytes go when it needs room.
  writeHeadless(term, '\x1b[2J')
  for (const row of [0, 1, 2]) assert.deepEqual(runs(term, row), [])
  term.dispose()
  copy.dispose()
})

test('a large image passes through the sequence framer intact and quickly', () => {
  const sequences = new Sequences()
  const body = 'A'.repeat(12 * 1024 * 1024)
  const started = performance.now()
  let out = ''
  for (let offset = 0; offset < body.length; offset += 65536)
    out += sequences.feed(Buffer.from((offset ? '' : '\x1b]1337;File=inline=1:') + body.slice(offset, offset + 65536)))
  out += sequences.feed(Buffer.from('\x07done'))
  assert.equal(out, `\x1b]1337;File=inline=1:${body}\x07done`)
  assert.ok(performance.now() - started < 3000)
})

test('chunked Kitty previews preserve the cursor and reconnect with the same tiles and bytes', () => {
  const term = terminal()
  const store = new InlineImageStore(() => new Set())
  const rewriter = new InlineImageRewriter(store)
  const sequences = new Sequences()
  const bytes = png(90, 54)
  const data = bytes.toString('base64')
  const tail = kitty(`m=0,q=2;${data.slice(16)}`)
  const feed = (stream: string) => writeHeadless(term, rewriter.rewrite(sequences.feed(Buffer.from(stream)), term))
  feed('\x1b[?1049h\x1b[2;5H\x1b[4mkeep\x1b[0m\x1b[2;5H')
  feed(kitty(`a=T,t=d,f=100,c=10,r=3,q=2,i=57,m=1,C=1;${data.slice(0, 16)}`) + tail.slice(0, 13))
  assert.equal(imageLinks(term).size, 0)
  feed(tail.slice(13))
  assert.deepEqual([term.buffer.active.cursorX, term.buffer.active.cursorY], [4, 1])
  const runs = (target: headless.Terminal, row: number) => rowImageTiles(target, row, imageLinks(target))
  const [{ tile }] = runs(term, 1)
  assert.equal(tile.fixed, true)
  assert.equal(runs(term, 3)[0].tile.row, 2)
  assert.deepEqual(store.read(tile.id, 0)?.chunk, bytes)

  const copy = terminal()
  const reader = new CheckpointReader(copy)
  for (const part of checkpoint(term)) reader.accept(JSON.parse(JSON.stringify(part)))
  assert.deepEqual(runs(copy, 1), runs(term, 1))
  assert.deepEqual(runs(copy, 3), runs(term, 3))

  // Kimi uses no transport field, redraws with a deletion, and can omit the semicolon.
  feed(`\x1b[7;5H${kitty(`a=T,f=100,C=1,c=10,r=3,i=58,m=0;${data}`)}`)
  assert.notEqual(runs(term, 6)[0].tile.id, tile.id)
  feed(`\x1b[10;1H${iterm(bytes, 'inline=1;width=8')}`)
  feed(kitty('a=d,d=i,i=57,q=2'))
  assert.equal(runs(term, 1).length, 0)
  assert.equal(term.buffer.active.getLine(1)!.translateToString(true), '    keep')
  assert.ok(term.buffer.active.getLine(1)!.getCell(4)!.isUnderline())
  assert.equal(runs(term, 6).length, 1)
  feed(kitty('a=d,d=a,q=2'))
  assert.equal(runs(term, 6).length, 0)
  assert.equal(runs(term, 9).length, 1)
  feed(`\x1b[12;39H${kitty('a=p,i=57,q=2,C=1')}`)
  assert.deepEqual([term.buffer.active.cursorX, term.buffer.active.cursorY], [38, 11])
  assert.deepEqual(
    runs(term, 11)
      .filter(run => run.tile.fixed)
      .map(run => [run.start, run.end]),
    [[38, 40]],
  )
  feed(kitty('a=d,d=A,q=2') + kitty('a=p,i=57,q=2,C=1'))
  assert.ok(runs(term, 11).every(run => !run.tile.fixed))
  term.dispose()
  copy.dispose()
})
