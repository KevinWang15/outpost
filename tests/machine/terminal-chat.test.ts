// Chat's view of a session its terminal runs: how a prompt's files show.
import assert from 'node:assert/strict'
import test from 'node:test'
import { pathToFileURL } from 'node:url'
import { linkedFile } from '../../shared/chatHost'
import { contentPath, removeFile, StoredFile } from '../../machine/files'
import { promptBlocks } from '../../machine/terminalChat'
import { machine, record, register, uuid } from './fixtures'

test("a prompt's references to the session's stored files show as those files", async t => {
  const home = machine(t)
  const session = '11111111-1111-4111-8111-111111111111'
  await register(record(home, 'claude', uuid, { id: session }))
  const store = async (name: string) => {
    const upload = new StoredFile(session, name, 'received')
    upload.write(Buffer.from('content'))
    return upload.commit()
  }
  const image = await store('image.png')
  const notes = await store('notes.txt')
  const shown = (text: string) =>
    promptBlocks(session, text).map(block =>
      block.type === 'text' ? block.text : `[file ${linkedFile(block)?.name ?? '?'}]`,
    )
  // As an ACP adapter writes an attachment into the prompt.
  assert.deepEqual(shown(`What is in it?\n[@image.png](${pathToFileURL(contentPath(session, image)).href})`), [
    'What is in it?',
    '[file image.png]',
  ])
  // As a delivered message lists its files, one path per line.
  assert.deepEqual(shown(`Summarize these\n${contentPath(session, image)}\n${contentPath(session, notes)}`), [
    'Summarize these',
    '[file image.png]',
    '[file notes.txt]',
  ])
  // Anything else stays text: a path outside the store, or a file removed since.
  await removeFile(session, notes.id)
  assert.deepEqual(shown(`/etc/hosts\n${contentPath(session, notes)}`), [`/etc/hosts\n${contentPath(session, notes)}`])
  assert.deepEqual(shown('Plain question'), ['Plain question'])
})
