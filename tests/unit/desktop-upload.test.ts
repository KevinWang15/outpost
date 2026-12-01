import assert from 'node:assert/strict'
import { mkdtempSync, rmSync, writeFileSync, mkdirSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test, { type TestContext } from 'node:test'
import { uploadFiles, type UploadProgress } from '../../desktop/src/pane-upload'
import type { TerminalSocket } from '../../shared/terminal/socket'

function scratch(t: TestContext) {
  const dir = mkdtempSync(join(tmpdir(), 'outpost-upload-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const file = (name: string, size: number) => {
    const path = join(dir, name)
    writeFileSync(path, Buffer.alloc(size, 1))
    return path
  }
  return { dir, file }
}

/** A terminal socket that stores uploads as the machine would, failing on request. */
function machine(failOn?: string) {
  const calls: string[] = []
  const socket = {
    async uploadFile(name: string, file: Blob, _signal: AbortSignal, progress?: (sent: number) => void) {
      calls.push(`upload ${name} ${file.size}`)
      if (name === failOn) throw new Error('Session file storage is full.')
      progress?.(file.size)
      return {
        file: { id: name.replace(/\W/g, '').padEnd(32, '0').slice(0, 32) },
        path: `/home/me/.outpost/files/s/${name}`,
      }
    },
    async paste(text: string) {
      calls.push(`paste ${text}`)
    },
    async removeFile(id: string) {
      calls.push(`remove ${id}`)
    },
  }
  return { socket: socket as unknown as TerminalSocket, calls }
}

test('dropped files upload one after another, then all their machine paths paste at once', async t => {
  const { file } = scratch(t)
  const paths = [file('notes.txt', 5), file('My Report.pdf', 3000)]
  const { socket, calls } = machine()
  const progress: UploadProgress[] = []
  await uploadFiles(socket, paths, new AbortController().signal, report => progress.push(report))
  assert.deepEqual(calls, [
    'upload notes.txt 5',
    'upload My Report.pdf 3000',
    "paste /home/me/.outpost/files/s/notes.txt '/home/me/.outpost/files/s/My Report.pdf' ",
  ])
  assert.deepEqual(progress[0], { name: 'notes.txt', index: 0, count: 2, sent: 0, total: 3005 })
  assert.deepEqual(progress.at(-1), { name: 'My Report.pdf', index: 1, count: 2, sent: 3005, total: 3005 })
})

test('a batch that fails part way removes the files it already stored and pastes nothing', async t => {
  const { file } = scratch(t)
  const paths = [file('first.txt', 1), file('second.txt', 1)]
  const { socket, calls } = machine('second.txt')
  await assert.rejects(
    uploadFiles(socket, paths, new AbortController().signal, () => {}),
    /storage is full/,
  )
  assert.deepEqual(calls, ['upload first.txt 1', 'upload second.txt 1', `remove ${'firsttxt'.padEnd(32, '0')}`])
})

test('folders and names the machine cannot store are refused before anything is sent', async t => {
  const { dir, file } = scratch(t)
  mkdirSync(join(dir, 'photos'))
  const { socket, calls } = machine()
  await assert.rejects(
    uploadFiles(socket, [file('ok.txt', 1), join(dir, 'photos')], new AbortController().signal, () => {}),
    /photos is a folder/,
  )
  await assert.rejects(
    uploadFiles(socket, [file('bad\u0007name.txt', 1)], new AbortController().signal, () => {}),
    /cannot store a file named/,
  )
  assert.deepEqual(calls, [])
})
