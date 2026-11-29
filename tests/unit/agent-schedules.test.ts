import assert from 'node:assert/strict'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test, { type TestContext } from 'node:test'
import { ChatHub } from '../../backend/chat/hub'
import { LocalDeployment } from '../../backend/deployment'
import { Machines } from '../../backend/machines'
import { targetResolver } from '../../backend/services'
import { SessionFileClient } from '../../backend/sessionFiles'
import { chatLimits, type ChatServerMessage, type Schedule } from '../../shared/chatApi'
import { FakeSessions } from './fakes'

/** A hub with one terminal session, checking schedules every 50 ms. */
async function harness(t: TestContext) {
  const directory = await mkdtemp(join(tmpdir(), 'outpost-agent-schedules-'))
  const deployment = await LocalDeployment.open(directory)
  const machines = new Machines('agent-schedules')
  const resolve = targetResolver(deployment, machines, false)
  const owner = deployment.owner()
  const sessions = new FakeSessions()
  const target = await deployment
    .workspace()
    .add({ id: 'machine', kind: 'outbound', name: 'Workstation', createdAt: new Date().toISOString() })
  const context = await resolve(owner, target.id)
  const coder = await sessions.create(context, { name: 'Coder', rootDir: '/work', tool: 'codex' })
  coder.driver = 'terminal'
  const hub = new ChatHub({
    deployment,
    resolve,
    files: new SessionFileClient(),
    terminals: sessions,
    terminalPollMs: 20,
    scheduleTickMs: 50,
    connect() {
      throw new Error('Unexpected chat connection')
    },
    create: (context, input) => sessions.create(context, input),
    list: async context => (await sessions.list(context)).sessions,
  })
  t.after(async () => {
    hub.close()
    machines.close()
    await rm(directory, { recursive: true, force: true })
  })
  const events: ChatServerMessage[] = []
  await hub.attach({ owner, send: event => void events.push(structuredClone(event)) })
  await hub.refreshFor(owner)
  await hub.start()
  const ref = { targetId: target.id, sessionId: coder.id }
  const call = (tool: string, args: Record<string, unknown> = {}) =>
    hub.agent(owner, ref, tool, args) as Promise<Record<string, unknown>>
  const list = async () => (await call('list_schedules')).schedules as Record<string, unknown>[]
  return { hub, owner, sessions, ref, call, list, events }
}

test('a session’s agent schedules its own messages, within limits, and the user keeps theirs', async t => {
  const { hub, owner, ref, call, list, events } = await harness(t)

  const later = await call('schedule_task', { name: 'Check CI', message: 'See whether CI passed.', delay_minutes: 20 })
  assert.equal(later.scheduled, true)
  assert.equal(later.setUpBy, 'this session')
  assert.ok(Math.abs(Date.parse(later.next as string) - (Date.now() + 20 * 60_000)) < 5000)
  const shown = events.flatMap(event => (event.type === 'schedule' ? [event.schedule] : []))
  assert.deepEqual(
    shown.map(schedule => [schedule.name, schedule.createdBy, schedule.when.kind]),
    [['Check CI', 'session', 'once']],
  )

  await assert.rejects(call('schedule_task', { name: 'Nothing', message: 'Do it' }), /exactly one of/)
  await assert.rejects(
    call('schedule_task', { name: 'Both', message: 'Do it', delay_minutes: 5, cron: '0 9 * * *' }),
    /exactly one of/,
  )
  await assert.rejects(
    call('schedule_task', { name: 'Poll', message: 'Check', cron: '*/5 * * * *', time_zone: 'UTC' }),
    /at most every 10 minutes/,
  )
  await assert.rejects(
    call('schedule_task', { name: 'Past', message: 'Check', at: '2020-01-01T09:00:00Z' }),
    /in the future/,
  )
  await assert.rejects(
    call('schedule_task', { name: 'Later', message: 'Check', at: '2026-12-01T09:00' }),
    /with its offset/,
  )
  await assert.rejects(call('schedule_task', { name: 'Never', message: 'Check', delay_minutes: 1e12 }), /within a year/)
  const daily = await call('schedule_task', {
    name: 'Review',
    message: 'Review yesterday’s changes.',
    cron: '0 9 * * 1-5',
    time_zone: 'Europe/Berlin',
  })
  assert.equal(daily.when, '0 9 * * 1-5 in Europe/Berlin')

  await hub.saveSchedule(owner, {
    ...ref,
    name: 'Nightly',
    prompt: 'Run the whole suite.',
    when: { kind: 'repeat', cron: '0 2 * * *', timeZone: 'UTC' },
    enabled: true,
  })
  assert.deepEqual(
    (await list()).map(schedule => [schedule.name, schedule.setUpBy]),
    [
      ['Check CI', 'this session'],
      ['Review', 'this session'],
      ['Nightly', 'the user'],
    ],
  )
  await assert.rejects(call('cancel_schedule', { schedule: 'Nightly' }), /The user set up Nightly/)
  assert.deepEqual(await call('cancel_schedule', { schedule: 'check ci' }), {
    cancelled: true,
    id: later.id,
    name: 'Check CI',
  })
  assert.ok(events.some(event => event.type === 'schedule-removed' && event.scheduleId === later.id))

  for (let index = 1; index < chatLimits.sessionSchedules; index++)
    await call('schedule_task', { name: `Follow-up ${index}`, message: 'Look again.', delay_minutes: 60 + index })
  await assert.rejects(
    call('schedule_task', { name: 'One more', message: 'Look again.', delay_minutes: 90 }),
    /already set up 10 schedules/,
  )
  assert.equal((await list()).length, chatLimits.sessionSchedules + 1)
})

test('a one-time schedule runs once when due: removed after it runs, kept turned off if it fails', async t => {
  const { hub, owner, sessions, ref, list, events } = await harness(t)
  const at = () => new Date(Date.now() + 1500).toISOString()
  const save = (name: string) =>
    hub.saveSchedule(owner, { ...ref, name, prompt: `${name} now.`, when: { kind: 'once', at: at() }, enabled: true })
  const typed = async (name: string) => {
    await t.waitFor(() => assert.ok(sessions.delivered.some(item => item.text.includes(`${name} now.`))), {
      timeout: 5000,
    })
    return sessions.delivered.find(item => item.text.includes(`${name} now.`))!.key
  }

  const done = await save('Check')
  sessions.outcomes.set(await typed('Check'), { state: 'done', reply: 'CI passed.' })
  await t.waitFor(
    () => assert.ok(events.some(event => event.type === 'schedule-removed' && event.scheduleId === done.id)),
    { timeout: 5000 },
  )
  assert.equal(sessions.delivered.filter(item => item.text.includes('Check now.')).length, 1)

  const failing = await save('Deploy')
  sessions.outcomes.set(await typed('Deploy'), { state: 'failed', error: 'The agent exited.' })
  const failed = await t.waitFor(
    () => {
      const found = (events as ChatServerMessage[])
        .flatMap(event => (event.type === 'schedule' && event.schedule.id === failing.id ? [event.schedule] : []))
        .at(-1) as Schedule | undefined
      assert.equal(found?.lastRun?.ok, false)
      return found!
    },
    { timeout: 5000 },
  )
  assert.equal(failed.enabled, false)
  assert.equal(failed.lastRun?.message, 'The agent exited.')
  assert.deepEqual(
    (await list()).map(schedule => [schedule.name, schedule.enabled, schedule.next]),
    [['Deploy', false, null]],
  )
  // Turned back on, it needs a new time.
  await assert.rejects(hub.saveSchedule(owner, { ...failed, enabled: true }), /in the future/)
})
