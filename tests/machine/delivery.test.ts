// The rules for typing messages into a terminal session, with a fake clock and agent.
import assert from 'node:assert/strict'
import test, { type TestContext } from 'node:test'
import type { ActivityState } from '../../shared/activity'
import type { SessionFile } from '../../shared/sessionFiles'
import { readFileSync } from 'node:fs'
import { activity, type Answer } from '../../machine/activity'
import { Deliveries, typingPause } from '../../machine/delivery'
import { removeFile, StoredFile } from '../../machine/files'
import { machine, record, register, uuid } from './fixtures'

function setup(t: TestContext, mode: 'auto' | 'manual' = 'auto') {
  const home = machine(t)
  const id = '11111111-1111-4111-8111-111111111111'
  const world = {
    now: 100_000,
    state: 'idle' as ActivityState,
    mode,
    typed: [] as string[],
    counts: [] as number[],
    // The transcript: its length, and the answer recorded after a mark.
    offset: 0,
    answers: new Map<number, Answer>(),
    timers: [] as (() => void)[],
  }
  const make = () =>
    new Deliveries(id, {
      mode: () => world.mode,
      activity: () => activity(world.state),
      type: text => world.typed.push(text),
      mark: () => ({ conversation: 'c', offset: world.offset }),
      answer: mark => world.answers.get(mark?.offset ?? -1) ?? { ended: true, reply: 'The reply' },
      changed: waiting => world.counts.push(waiting),
      now: () => world.now,
      later: callback => world.timers.push(callback),
    })
  return { world, make, deliveries: make(), home, id }
}

test('the native prompt carries readable session-local paths, and a resend reuses the receipt', async t => {
  const { home, id, deliveries, world } = setup(t)
  await register(record(home, 'claude', uuid, { id }))
  const upload = new StoredFile(id, 'incoming brief.txt', 'received')
  upload.write(Buffer.from('Read this'))
  const file = await upload.commit()
  const queued = deliveries.add('review', 'Summarize', [file.id])
  assert.equal(queued.state, 'typed')
  const [prompt, path] = world.typed[0].split('\n')
  assert.equal(prompt, 'Summarize')
  assert.equal(readFileSync(path, 'utf8'), 'Read this')
  await removeFile(id, file.id)
  assert.equal(deliveries.add('review', 'Summarize', [file.id]).state, 'typed')
  assert.equal(world.typed.length, 1)
})

test('an idle agent gets the message; its turn ending returns the reply', async t => {
  const { world, deliveries } = setup(t)
  world.state = 'working'
  assert.equal(deliveries.add('a', 'First').state, 'waiting', 'a working agent is not interrupted')
  world.state = 'idle'
  deliveries.tick()
  assert.deepEqual(world.typed, ['First'])
  deliveries.tick()
  assert.equal(deliveries.status(['a'])[0].state, 'typed', 'an unread earlier reply does not end it')
  world.state = 'working'
  deliveries.tick()
  world.state = 'finished'
  deliveries.tick()
  assert.deepEqual(
    deliveries.status(['a']).map(item => [item.state, item.reply]),
    [['done', 'The reply']],
  )
  assert.equal(deliveries.add('a', 'First').state, 'done', 'the same key is not typed again')
  assert.deepEqual(world.typed, ['First'])
})

test('a reply waits for the transcript to record the turn the message started', async t => {
  const { world, deliveries } = setup(t)
  world.offset = 400
  world.answers.set(400, { ended: false, reply: null })
  deliveries.add('a', 'Check the build')
  world.state = 'working'
  deliveries.tick()
  // The tool reports the turn finished before its transcript holds the answer.
  world.state = 'finished'
  deliveries.tick()
  assert.equal(deliveries.status(['a'])[0].state, 'typed')
  assert.equal(world.timers.length, 1, 'it reads the transcript again shortly')
  // Your keystroke acknowledges the reply; the turn still finished.
  world.state = 'idle'
  world.answers.set(400, { ended: true, reply: 'The build passes' })
  world.timers.shift()!()
  assert.deepEqual(
    deliveries.status(['a']).map(item => [item.state, item.reply]),
    [['done', 'The build passes']],
  )

  // A transcript that never records the end fails the message ten seconds on.
  world.offset = 900
  world.answers.set(900, { ended: false, reply: 'Partial' })
  deliveries.add('b', 'Check again')
  world.state = 'working'
  deliveries.tick()
  world.state = 'finished'
  deliveries.tick()
  world.now += 9_999
  world.timers.shift()!()
  assert.equal(deliveries.status(['b'])[0].state, 'typed')
  world.now += 1
  world.timers.shift()!()
  assert.deepEqual(
    deliveries.status(['b']).map(item => [item.state, item.reply, item.error]),
    [['failed', null, "The turn finished, but the coding tool's transcript does not record a reply."]],
  )
})

test('one message at a time; an interrupted or failed turn fails its message', async t => {
  const { world, deliveries } = setup(t)
  // The transcript records no answer to the first message.
  world.answers.set(0, { ended: false, reply: null })
  deliveries.add('a', 'First')
  deliveries.add('b', 'Second')
  assert.deepEqual(world.typed, ['First'])
  world.state = 'working'
  deliveries.tick()
  world.state = 'idle'
  deliveries.tick()
  assert.equal(deliveries.status(['a'])[0].state, 'typed', 'its transcript may still record the answer')
  world.now += 2000
  world.timers.shift()!()
  assert.equal(deliveries.status(['a'])[0].error, 'The turn was interrupted.')
  // The next one goes in once the agent is idle again.
  assert.deepEqual(world.typed, ['First', 'Second'])
  world.state = 'working'
  deliveries.tick()
  world.state = 'error'
  deliveries.tick()
  assert.equal(deliveries.status(['b'])[0].state, 'failed')
})

test('a tool that reports idle when its turn ends (Nex) gets the answer its transcript records', async t => {
  const { world, deliveries } = setup(t)
  deliveries.add('a', 'First')
  world.state = 'working'
  deliveries.tick()
  world.state = 'idle'
  deliveries.tick()
  assert.deepEqual(
    deliveries.status(['a']).map(item => [item.state, item.reply]),
    [['done', 'The reply']],
  )
})

test('published files belong to their running turn and its durable receipt', t => {
  const { world, deliveries, make } = setup(t, 'manual')
  const file = (name: string): SessionFile => ({
    id: crypto.randomUUID().replaceAll('-', ''),
    name,
    source: 'published',
    size: 1,
    createdAt: new Date(world.now).toISOString(),
    mediaType: 'application/octet-stream',
  })
  const earlier = file('keyboard.txt')
  deliveries.add('a', 'First')
  deliveries.add('b', 'Second')
  world.state = 'working'
  deliveries.published(earlier)
  assert.deepEqual(
    deliveries.status(['a', 'b']).map(d => d.files),
    [[], []],
  )
  world.now++
  world.state = 'idle'
  deliveries.deliverNow()
  world.state = 'working'
  const report = file('report.txt')
  deliveries.published(earlier) // A delayed notification for an earlier turn.
  deliveries.published(report)
  deliveries.published(report)
  world.state = 'finished'
  deliveries.tick()
  deliveries.published(file('after.txt'))
  const reopened = make()
  assert.deepEqual(
    reopened.status(['a', 'b']).map(d => d.files),
    [[report], []],
  )
  world.now++
  reopened.deliverNow()
  world.state = 'working'
  reopened.published(report)
  const next = file('next.txt')
  reopened.published(next)
  assert.deepEqual(
    reopened.status(['a', 'b']).map(d => d.files),
    [[report], [next]],
  )
})

test('a message the agent never starts on gives up; an exit fails what is in progress', async t => {
  const { world, deliveries } = setup(t)
  deliveries.add('a', 'Lost in a menu')
  world.now += 61_000
  deliveries.tick()
  assert.match(deliveries.status(['a'])[0].error ?? '', /did not start/)
  world.answers.set(world.offset, { ended: false, reply: null })
  deliveries.add('b', 'Interrupted by exit')
  deliveries.exited()
  assert.match(deliveries.status(['b'])[0].error ?? '', /exited/)
  // A message whose transcript records its answer is answered, even if the tool exits
  // before the turn's end is reported.
  world.offset = 300
  world.answers.set(300, { ended: true, reply: 'Answered' })
  deliveries.add('c', 'Answered before exit')
  world.state = 'working'
  deliveries.tick()
  deliveries.exited()
  assert.deepEqual(
    deliveries.status(['c']).map(item => [item.state, item.reply]),
    [['done', 'Answered']],
  )
})

test('typing, an unfinished line and a draft hold messages; Deliver now does not wait for them', async t => {
  const { world, deliveries } = setup(t)
  deliveries.input('\x1b[A') // An arrow key opens no line.
  world.now += typingPause
  deliveries.input('\x1b[I')
  deliveries.add('a', 'Held')
  assert.deepEqual(world.typed, [], 'just typed')
  world.now += typingPause
  deliveries.tick()
  assert.deepEqual(world.typed, ['Held'])
  world.state = 'working'
  deliveries.tick()
  world.state = 'finished'
  deliveries.tick()

  deliveries.input('half a line')
  world.now += typingPause * 10
  deliveries.add('b', 'After the line')
  assert.equal(world.typed.length, 1, 'an unfinished line holds it')
  deliveries.input('\x03') // Ctrl+C clears the line.
  world.now += typingPause
  deliveries.tick()
  assert.equal(world.typed.at(-1), 'After the line')
  world.state = 'working'
  deliveries.tick()
  world.state = 'idle'
  deliveries.tick()

  deliveries.draft('viewer', true)
  world.now += typingPause
  deliveries.add('c', 'After the draft')
  assert.equal(world.typed.at(-1), 'After the line', 'a draft holds it')
  deliveries.deliverNow()
  assert.equal(world.typed.at(-1), 'After the draft', 'Deliver now does not wait for the draft')
})

test('manual mode holds messages until Deliver now; the queue survives a restart', async t => {
  const { world, deliveries, make } = setup(t, 'manual')
  deliveries.add('a', 'One')
  deliveries.add('b', 'Two')
  assert.deepEqual(world.typed, [])
  assert.equal(world.counts.at(-1), 2)
  const restarted = make()
  assert.equal(restarted.count, 2)
  restarted.deliverNow()
  assert.deepEqual(world.typed, ['One'], 'one at a time, the oldest first')
  assert.equal(restarted.count, 1)
})
