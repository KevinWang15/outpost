// Compile this fixture with the pinned Bun runtime and run it on a disposable
// desktop. The same image frames and paste handler serve production terminals.
import { spawn } from 'bun'
import assert from 'node:assert/strict'
import { Buffer } from 'node:buffer'
import console from 'node:console'
import process from 'node:process'
import { createHash, randomUUID } from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'
import { systemClipboard } from '../../machine/systemClipboard'
import { configureClipboard, openTerminalClipboard } from '../../machine/terminalClipboard'
import { pasteTerminalImage, TerminalFileRequests } from '../../machine/terminalFileRequests'
import { state } from '../../machine/state'
import { windowsShell } from '../../machine/windows'
import { terminalFileChunk } from '../../shared/terminalFiles'
import small from '../../public/favicon-32x32.png' with { type: 'file' }
import large from '../../public/outpost-256.png' with { type: 'file' }

const digest = pixels => createHash('sha256').update(pixels).digest('hex')
function readClipboard() {
  if (process.platform === 'linux') return execFileSync('xclip', ['-o', '-selection', 'clipboard', '-t', 'image/png'])
  if (process.platform === 'darwin') {
    const js = `ObjC.import('AppKit'); ObjC.unwrap($.NSPasteboard.pasteboardWithName('${process.env.OUTPOST_QA_BOARD}').dataForType('public.png').base64EncodedStringWithOptions(0))`
    return Buffer.from(
      execFileSync('/usr/bin/osascript', ['-l', 'JavaScript', '-e', js], { encoding: 'utf8' }).trim(),
      'base64',
    )
  }
  const script =
    "Add-Type -AssemblyName System.Windows.Forms; $data=[Windows.Forms.Clipboard]::GetData('PNG'); [Console]::Write([Convert]::ToBase64String($data.ToArray()))"
  return Buffer.from(
    execFileSync(windowsShell(), ['-NoProfile', '-NonInteractive', '-STA', '-Command', script], {
      encoding: 'utf8',
    }).trim(),
    'base64',
  )
}

async function run() {
  if (process.argv[2] === 'reader') {
    process.stdin.setRawMode(true)
    let reads = 0
    process.stdin.on('data', chunk => {
      for (const byte of chunk) {
        if (byte === 0x16 && ++reads <= 2) console.log('PIXELS-' + digest(readClipboard()))
        console.log('INPUT-' + byte)
      }
    })
    console.log('READY')
    return
  }
  if (process.platform === 'win32' && process.env.OUTPOST_TEST_SYSTEM_CLIPBOARD !== '1')
    throw Error('Run this test on a disposable Windows desktop with OUTPOST_TEST_SYSTEM_CLIPBOARD=1.')
  const directory = mkdtempSync(join(tmpdir(), 'outpost-clipboard-'))
  state.directory = directory
  const board = 'outpost.test.' + randomUUID()
  const env = { ...process.env, OUTPOST_QA_BOARD: board }
  const clipboard = process.platform === 'darwin' ? systemClipboard(undefined, board) : await openTerminalClipboard(env)
  assert.ok(clipboard, 'The machine clipboard must be available for this test.')
  configureClipboard(env, clipboard)
  let output = ''
  const proc = spawn([process.execPath, 'reader'], {
    cwd: directory,
    env,
    terminal: {
      cols: 120,
      rows: 30,
      data(_, bytes) {
        output += Buffer.from(bytes).toString()
      },
    },
  })
  const messages = new Map()
  let pathPastes = 0
  const files = new TerminalFileRequests(
    randomUUID(),
    msg => {
      const result = msg
      messages.set(String(result.id), result)
    },
    () => {},
    (image, mode, signal) =>
      pasteTerminalImage(image, mode, signal, {
        exited: () => proc.exitCode !== null,
        held: () => false,
        clipboard,
        sendKey: () => proc.terminal.write('\x16'),
        pastePath: () => {
          pathPastes++
        },
      }),
  )
  const until = async (check, label) => {
    const deadline = Date.now() + 35000
    while (!check()) {
      if (Date.now() > deadline) throw Error('Timed out waiting for ' + label + ' ' + output.slice(-240))
      await delay(10)
    }
  }
  try {
    await until(() => output.includes('READY'), 'harness')
    for (const [index, file] of [small, large, small].entries()) {
      const data = readFileSync(file)
      assert.ok(data.length > 0)
      const transfer = randomUUID()
      for (let offset = 0; offset < data.length; offset += terminalFileChunk) {
        const id = randomUUID()
        files.handle({
          type: 'image-write',
          id,
          transfer,
          size: data.length,
          offset,
          mime: 'image/png',
          chunk: data.subarray(offset, offset + terminalFileChunk).toString('base64'),
        })
        assert.equal(messages.get(id)?.ok, true)
      }
      const id = randomUUID()
      files.handle({ type: 'image-paste', id, transfer, mode: 'attachment' })
      await until(() => messages.has(id), 'paste receipt')
      const reply = messages.get(id)
      if (index < 2) {
        assert.equal(reply.ok, true, String(reply.message))
        await until(() => output.includes('PIXELS-' + digest(data)), 'exact clipboard pixels')
      } else {
        assert.equal(reply.ok, false)
        assert.match(String(reply.message), /did not read/)
      }
    }
    assert.equal(pathPastes, 0)
    assert.deepEqual(
      [...output.matchAll(/INPUT-(\d+)/g)].map(m => Number(m[1])),
      [22, 22, 22],
    )
    console.log(
      process.platform +
        ': two distinct PNGs verified byte-for-byte, three Ctrl+V events, unread paste failed, zero paths',
    )
  } finally {
    files.close()
    clipboard.close()
    proc.kill()
    await proc.exited
    proc.terminal?.close()
    if (process.platform === 'darwin')
      execFileSync('/usr/bin/osascript', [
        '-l',
        'JavaScript',
        '-e',
        `ObjC.import('AppKit');$.NSPasteboard.pasteboardWithName('${board}').releaseGlobally`,
      ])
    rmSync(directory, { recursive: true, force: true })
  }
}
await run()
