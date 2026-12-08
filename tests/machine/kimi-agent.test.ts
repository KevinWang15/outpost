// The Kimi ACP transport's replay cleanup and cross-platform plugin manifest generation.
import assert from 'node:assert/strict'
import { mkdtempSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { withoutReminders } from '../../machine/agents/kimi'
import { hookCommand, pluginMcpCommand } from '../../machine/harnesses/harness'
import { kimiPluginManifest } from '../../machine/harnesses/kimi'

test('a replayed Kimi prompt loses the reminders Kimi joined to it', () => {
  const reminder = '<system-reminder>\nToday is 2026-11-29. DO NOT mention this.\n</system-reminder>'
  assert.equal(withoutReminders('Hello Kimi' + reminder), 'Hello Kimi')
  assert.equal(withoutReminders(reminder + '\n\nFix the build\n' + reminder), 'Fix the build')
  assert.equal(withoutReminders(reminder), null, 'a reminder alone is not a prompt')
  assert.equal(withoutReminders('  keep my spacing  '), '  keep my spacing  ', 'other prompts are unchanged')
})

test('kimiPluginManifest materializes plugin-local ./ MCP launchers on both POSIX and Windows', () => {
  const dir = mkdtempSync(join(tmpdir(), 'outpost-kimi-plugin-'))
  try {
    // POSIX: plugin-local exec wrapper (no env indirection) and single-quoted hooks.
    const posixRoot = join(dir, 'posix')
    const linuxManifest = kimiPluginManifest(
      posixRoot,
      { name: 'outpost', command: '/home/user/.outpost/bin/outpost-terminal', args: ['mcp'], env: {} },
      ['/home/user/.outpost/bin/outpost-terminal', 'hook'],
      'linux',
    )
    assert.deepEqual(linuxManifest.mcpServers.outpost, { command: './outpost-mcp' })
    assert.equal(
      readFileSync(join(posixRoot, 'outpost-mcp'), 'utf8'),
      `#!/bin/sh\nexec '/home/user/.outpost/bin/outpost-terminal' 'mcp' "$@"\n`,
    )
    assert.equal(statSync(join(posixRoot, 'outpost-mcp')).mode & 0o777, 0o700)
    assert.equal(linuxManifest.hooks[0].command, "'/home/user/.outpost/bin/outpost-terminal' 'hook'")

    // Windows same-volume .exe: hard-linked directly into pluginRoot (no cmd.exe wrapper).
    const winRoot = join(dir, 'win')
    const bin1 = join(dir, 'outpost-terminal-3.0.15.exe')
    writeFileSync(bin1, 'MZ-fake-pe-v1')
    const winManifest1 = kimiPluginManifest(
      winRoot,
      { name: 'outpost', command: bin1, args: ['mcp'], env: {} },
      [bin1, 'hook'],
      'win32',
    )
    const cmd1 = winManifest1.mcpServers.outpost.command
    assert.match(cmd1, /^\.\/outpost-mcp-[0-9a-f]{8}\.exe$/)
    assert.deepEqual(winManifest1.mcpServers.outpost.args, ['mcp'])
    const linked1 = join(winRoot, cmd1.slice(2))
    assert.equal(statSync(linked1, { bigint: true }).ino, statSync(bin1, { bigint: true }).ino)
    assert.equal(winManifest1.hooks[0].command, `"${bin1}" hook`)

    // Upgrading to a new binary creates a new hashed hard link and prunes the old one.
    const bin2 = join(dir, 'outpost-terminal-3.0.16.exe')
    writeFileSync(bin2, 'MZ-fake-pe-v2')
    const winManifest2 = kimiPluginManifest(
      winRoot,
      { name: 'outpost', command: bin2, args: ['mcp'], env: {} },
      [bin2, 'hook'],
      'win32',
    )
    const cmd2 = winManifest2.mcpServers.outpost.command
    assert.notEqual(cmd2, cmd1)
    assert.deepEqual(
      readdirSync(winRoot).filter(name => name.endsWith('.exe')),
      [cmd2.slice(2)],
    )

    // Windows non-.exe command (e.g. bare PATH tool like npx): falls back to plugin-local .cmd shim.
    const shim = pluginMcpCommand(winRoot, 'server-1', { command: 'npx', args: ['-y', 'demo'] }, 'win32')
    assert.deepEqual(shim, { command: './server-1.cmd', args: ['-y', 'demo'] })
    assert.equal(readFileSync(join(winRoot, 'server-1.cmd'), 'utf8'), '@echo off\r\nnpx %*\r\n')

    assert.equal(
      hookCommand(['C:\\Program Files\\Outpost\\app.exe', 'hook'], 'win32'),
      '"C:\\Program Files\\Outpost\\app.exe" hook',
    )
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})
