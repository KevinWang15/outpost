// The Kimi ACP transport's replay cleanup.
import assert from 'node:assert/strict'
import test from 'node:test'
import { withoutReminders } from '../../machine/agents/kimi'

test('a replayed Kimi prompt loses the reminders Kimi joined to it', () => {
  const reminder = '<system-reminder>\nToday is 2026-11-29. DO NOT mention this.\n</system-reminder>'
  assert.equal(withoutReminders('Hello Kimi' + reminder), 'Hello Kimi')
  assert.equal(withoutReminders(reminder + '\n\nFix the build\n' + reminder), 'Fix the build')
  assert.equal(withoutReminders(reminder), null, 'a reminder alone is not a prompt')
  assert.equal(withoutReminders('  keep my spacing  '), '  keep my spacing  ', 'other prompts are unchanged')
})
