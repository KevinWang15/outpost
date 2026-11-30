// Outpost tool replies give times in the machine's time zone, which an agent
// passes on to the user, with the offset so they still name the same instant.
import assert from 'node:assert/strict'
import test from 'node:test'
import { localDayBound, localHistoryDates, localInstant, withLocalTimes } from '../../machine/localTimes'

test('an instant becomes wall-clock time in a zone, with its offset', () => {
  assert.equal(localInstant('2026-11-30T05:04:05.123Z', 'Asia/Shanghai'), '2026-11-30T13:04:05+08:00')
  assert.equal(localInstant('2026-11-30T20:30:00Z', 'Asia/Shanghai'), '2026-12-01T04:30:00+08:00')
  assert.equal(localInstant('2026-07-01T12:00:00Z', 'Europe/Berlin'), '2026-07-01T14:00:00+02:00')
  assert.equal(localInstant('2026-11-30T05:04:05Z', 'UTC'), '2026-11-30T05:04:05+00:00')
  assert.equal(localInstant('2026-01-08T12:00:00Z', 'America/St_Johns'), '2026-01-08T08:30:00-03:30')
  for (const value of ['2026-11-30T05:04:05.123Z', '2026-07-01T23:59:59Z'])
    // The same instant, to the second.
    assert.equal(Date.parse(localInstant(value, 'Pacific/Chatham')), Math.floor(Date.parse(value) / 1000) * 1000)
})

test('replies convert their time fields and leave what agents and conversations wrote', () => {
  const reply = {
    now: '2026-11-30T05:00:00.000Z',
    schedules: [
      {
        name: 'Standup',
        when: 'once, at 2026-12-01T01:00:00.000Z',
        next: '2026-12-01T01:00:00.000Z',
        message: 'Due 2026-12-01T01:00:00Z',
      },
    ],
    results: [
      { cursor: '271901.GKjsHOElPQ1Q', timestamp: '2026-11-30T02:46:07.282Z', text: 'logged at 2026-11-30T02:46:07Z' },
    ],
    turns: [{ startedAt: '2026-11-30T04:00:00Z', endedAt: null }],
  }
  assert.deepEqual(withLocalTimes(reply, 'Asia/Shanghai'), {
    timeZone: 'Asia/Shanghai',
    now: '2026-11-30T13:00:00+08:00',
    schedules: [
      {
        name: 'Standup',
        when: 'once, at 2026-12-01T09:00:00+08:00',
        next: '2026-12-01T09:00:00+08:00',
        message: 'Due 2026-12-01T01:00:00Z',
      },
    ],
    results: [
      { cursor: '271901.GKjsHOElPQ1Q', timestamp: '2026-11-30T10:46:07+08:00', text: 'logged at 2026-11-30T02:46:07Z' },
    ],
    turns: [{ startedAt: '2026-11-30T12:00:00+08:00', endedAt: null }],
  })
  assert.equal(withLocalTimes('plain text', 'UTC'), 'plain text')
})

test('a history date filter of one day means that day on the machine’s clock', () => {
  assert.equal(localDayBound('2026-11-30', 'Asia/Shanghai', false), '2026-11-29T16:00:00.000Z')
  assert.equal(localDayBound('2026-11-30', 'Asia/Shanghai', true), '2026-11-30T15:59:59.999Z')
  // Berlin changes to summer time on 2026-03-29: that day is 23 hours long.
  assert.equal(localDayBound('2026-03-29', 'Europe/Berlin', false), '2026-03-28T23:00:00.000Z')
  assert.equal(localDayBound('2026-03-29', 'Europe/Berlin', true), '2026-03-29T21:59:59.999Z')
  assert.deepEqual(localHistoryDates({ query: 'x', after: '2026-11-30', before: '2026-11-30T12:00:00+08:00' }, 'UTC'), {
    query: 'x',
    after: '2026-11-30T00:00:00.000Z',
    before: '2026-11-30T12:00:00+08:00',
  })
})
