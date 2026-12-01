// Files uploaded from a terminal viewer: written to disk as they arrive, stored as the
// session's files, and deleted again when cancelled, abandoned or too large.
import assert from 'node:assert/strict'
import { existsSync, readdirSync, readFileSync } from 'node:fs'
import test from 'node:test'
import { terminalFileChunk } from '../../shared/terminalFiles'
import { filesDirectory, listFiles } from '../../machine/files'
import { TerminalFileRequests } from '../../machine/terminalFileRequests'
import { machine, record, register, uuid } from './fixtures'

async function setup(t: test.TestContext) {
  const home = machine(t)
  const session = record(home, 'claude', uuid)
  await register(session)
  const messages: Record<string, unknown>[] = []
  let changed = 0
  const files = new TerminalFileRequests(
    session.id,
    message => messages.push(message as Record<string, unknown>),
    () => changed++,
    () => 'path',
  )
  const result = async (id: string) => {
    for (let i = 0; i < 200; i++) {
      const found = messages.find(m => m.id === id)
      if (found) return found
      await new Promise(resolve => setTimeout(resolve, 5))
    }
    throw new Error(`No result for ${id}`)
  }
  const send = (name: string, bytes: Buffer, transfer: string, last = bytes.length) => {
    for (let offset = 0; offset === 0 || offset < last; offset += terminalFileChunk) {
      files.handle({
        type: 'file-write',
        id: `${transfer}-${offset}`,
        transfer,
        name,
        size: bytes.length,
        offset,
        chunk: bytes.subarray(offset, offset + terminalFileChunk).toString('base64'),
      })
      if (bytes.length === 0) break
    }
  }
  const partials = () => readdirSync(filesDirectory(session.id)).filter(name => name.startsWith('.storing-'))
  return { session, files, messages, result, send, partials, changed: () => changed }
}

test('an uploaded file is written as it arrives and stored with its path on the machine', async t => {
  const { session, files, messages, result, send, changed } = await setup(t)
  const bytes = Buffer.alloc(2 * terminalFileChunk + 17, 0x61)
  send('My Report.pdf', bytes, 'up-1')
  assert.ok(
    messages.every(m => m.ok === true),
    'every chunk is accepted',
  )
  files.handle({ type: 'file-commit', id: 'commit-1', transfer: 'up-1' })
  const committed = await result('commit-1')
  assert.equal(committed.ok, true)
  const file = committed.file as { id: string; name: string; size: number; source: string }
  assert.equal(file.name, 'My Report.pdf')
  assert.equal(file.size, bytes.length)
  assert.equal(file.source, 'uploaded')
  assert.ok(String(committed.path).startsWith(filesDirectory(session.id)))
  assert.ok(String(committed.path).endsWith('/My Report.pdf'))
  assert.deepEqual(readFileSync(String(committed.path)), bytes)
  assert.deepEqual(
    listFiles(session.id).map(f => f.id),
    [file.id],
  )
  assert.equal(changed(), 1, 'viewers learn about the new file')
})

test('a cancelled, interrupted or abandoned upload leaves nothing behind', async t => {
  const { session, files, result, send, partials } = await setup(t)
  const bytes = Buffer.alloc(3 * terminalFileChunk, 0x62)
  send('big.bin', bytes, 'up-2', terminalFileChunk)
  assert.equal(partials().length, 1)
  files.handle({ type: 'file-cancel', id: 'cancel-2', transfer: 'up-2' })
  assert.equal((await result('cancel-2')).ok, true)
  assert.equal(partials().length, 0)
  files.handle({ type: 'file-commit', id: 'commit-2', transfer: 'up-2' })
  assert.match(String((await result('commit-2')).message), /incomplete or expired/)

  // A viewer that disconnects mid-upload takes its partial file with it.
  send('big.bin', bytes, 'up-3', terminalFileChunk)
  assert.equal(partials().length, 1)
  files.close()
  assert.equal(partials().length, 0)
  assert.deepEqual(listFiles(session.id), [])
})

test('chunks out of order, a changed name or an oversized upload are refused', async t => {
  const { files, messages, result, partials } = await setup(t)
  const chunk = Buffer.alloc(terminalFileChunk, 0x63).toString('base64')
  const write = (id: string, fields: Record<string, unknown>) =>
    files.handle({
      type: 'file-write',
      id,
      transfer: 'up-4',
      name: 'a.bin',
      size: 3 * terminalFileChunk,
      chunk,
      ...fields,
    })
  write('w0', { offset: 0 })
  write('w2', { offset: 2 * terminalFileChunk })
  assert.match(String((await result('w2')).message), /upload changed/)
  write('w1', { offset: terminalFileChunk, name: 'b.bin' })
  assert.match(String((await result('w1')).message), /upload changed/)
  files.handle({
    type: 'file-write',
    id: 'huge',
    transfer: 'up-5',
    name: 'huge.bin',
    size: 512 * 1024 * 1024 + 1,
    offset: 0,
    chunk,
  })
  assert.match(String(messages.find(m => m.id === 'huge')?.message), /Invalid file chunk/)
  files.close()
  assert.equal(partials().length, 0)
  assert.equal(existsSync(filesDirectory('nothing')), false)
})
