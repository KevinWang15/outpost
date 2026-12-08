// The Kimi ACP transport's replay cleanup.
import assert from 'node:assert/strict'
import test from 'node:test'
import { withoutReminders } from '../../machine/agents/kimi'
import { hookCommand } from '../../machine/harnesses/harness'
import { kimiPluginManifest } from '../../machine/harnesses/kimi'

test('a replayed Kimi prompt loses the reminders Kimi joined to it', () => {
  const reminder = '<system-reminder>\nToday is 2026-11-29. DO NOT mention this.\n</system-reminder>'
  assert.equal(withoutReminders('Hello Kimi' + reminder), 'Hello Kimi')
  assert.equal(withoutReminders(reminder + '\n\nFix the build\n' + reminder), 'Fix the build')
  assert.equal(withoutReminders(reminder), null, 'a reminder alone is not a prompt')
  assert.equal(withoutReminders('  keep my spacing  '), '  keep my spacing  ', 'other prompts are unchanged')
})

test('kimiPluginManifest uses cmd /d /c and double-quoted hooks on Windows, env and single-quoted hooks on POSIX', () => {
  const winManifest = kimiPluginManifest(
    {
      name: 'outpost',
      command: 'C:\\Users\\ke-wang\\.outpost\\bin\\outpost-terminal-3.0.15.exe',
      args: ['mcp'],
      env: {},
    },
    ['C:\\Users\\ke-wang\\.outpost\\bin\\outpost-terminal-3.0.15.exe', 'hook'],
    'win32',
  )
  assert.deepEqual(winManifest.mcpServers.outpost, {
    command: 'cmd',
    args: ['/d', '/c', 'C:\\Users\\ke-wang\\.outpost\\bin\\outpost-terminal-3.0.15.exe', 'mcp'],
  })
  assert.equal(winManifest.hooks[0].command, '"C:\\Users\\ke-wang\\.outpost\\bin\\outpost-terminal-3.0.15.exe" hook')

  const linuxManifest = kimiPluginManifest(
    { name: 'outpost', command: '/home/user/.outpost/bin/outpost-terminal', args: ['mcp'], env: {} },
    ['/home/user/.outpost/bin/outpost-terminal', 'hook'],
    'linux',
  )
  assert.deepEqual(linuxManifest.mcpServers.outpost, {
    command: 'env',
    args: ['/home/user/.outpost/bin/outpost-terminal', 'mcp'],
  })
  assert.equal(linuxManifest.hooks[0].command, "'/home/user/.outpost/bin/outpost-terminal' 'hook'")
  assert.equal(
    hookCommand(['C:\\Program Files\\Outpost\\app.exe', 'hook'], 'win32'),
    '"C:\\Program Files\\Outpost\\app.exe" hook',
  )
})
