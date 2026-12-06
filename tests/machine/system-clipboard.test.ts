// The target clipboard is lazy: listing formats must not count as reading pixels.
import assert from 'node:assert/strict'
import { spawn, execFileSync } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { createInterface } from 'node:readline'
import { fileURLToPath } from 'node:url'
import test from 'node:test'

const source = (path: string) => fileURLToPath(new URL('../../' + path, import.meta.url))
const pixels = readFileSync(source('public/favicon-32x32.png'))

test(
  'AppKit offers actual PNG bytes and acknowledges a read on a private pasteboard',
  { skip: process.platform !== 'darwin', timeout: 15000 },
  async t => {
    const board = 'outpost.test.' + randomUUID()
    const handle = `ObjC.import('AppKit');const board=$.NSPasteboard.pasteboardWithName('${board}');`
    const query = (expression: string) =>
      execFileSync('/usr/bin/osascript', ['-l', 'JavaScript', '-e', handle + expression], { encoding: 'utf8' }).trim()
    t.after(() => {
      query('board.releaseGlobally')
    })
    const child = spawn('/usr/bin/osascript', ['-l', 'JavaScript', source('machine/clipboard-macos.jxa'), board])
    t.after(() => child.kill())
    const exit = new Promise(resolve => child.once('close', resolve))
    const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]()
    child.stdin.end(pixels)
    assert.equal((await lines.next()).value, 'offered')
    assert.match(query('ObjC.deepUnwrap(board.types).join(",")'), /public.png/)
    assert.equal(child.exitCode, null)
    const data = query("ObjC.unwrap(board.dataForType('public.png').base64EncodedStringWithOptions(0))")
    assert.deepEqual(Buffer.from(data, 'base64'), pixels)
    assert.equal((await lines.next()).value, 'read')
    assert.equal(await exit, 0)
  },
)

// Windows has one clipboard per interactive desktop. Opt in on a disposable
// Windows desktop or CI runner to avoid overwriting a developer's clipboard.
test(
  'a Windows application consumes the bitmap offered by the target helper',
  {
    skip: process.platform !== 'win32' || process.env.OUTPOST_TEST_SYSTEM_CLIPBOARD !== '1',
    timeout: 25000,
  },
  async t => {
    const ps = ['-NoProfile', '-NonInteractive', '-STA']
    const program = readFileSync(source('machine/clipboard-windows.ps1'), 'utf8')
    const owner = spawn('powershell.exe', [
      ...ps,
      '-EncodedCommand',
      Buffer.from(program, 'utf16le').toString('base64'),
    ])
    t.after(() => owner.kill())
    const exit = new Promise(resolve => owner.once('close', resolve))
    const lines = createInterface({ input: owner.stdout })[Symbol.asyncIterator]()
    owner.stdin.end(pixels)
    assert.equal((await lines.next()).value, 'offered')
    assert.equal(
      execFileSync(
        'powershell.exe',
        [
          ...ps,
          '-Command',
          "$image=Get-Clipboard -Format Image; [Console]::Write($image.Width.ToString() + 'x' + $image.Height)",
        ],
        { encoding: 'utf8' },
      ),
      '32x32',
    )
    assert.equal((await lines.next()).value, 'read')
    assert.equal(await exit, 0)
  },
)
