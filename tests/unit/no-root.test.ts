// Outpost never needs or uses administrator rights on a machine (CONTRIBUTING.md).
import assert from 'node:assert/strict'
import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import test from 'node:test'
import { machineInstaller, sshServiceInstaller, sshToolInstaller } from '../../backend/machineInstaller'
import { softwareIds } from '../../shared/schemas'
import { loginShell } from '../../shared/node/loginShell'
import { inspectionScript } from '../../shared/node/softwareInspection'
import { toolInstaller } from '../../shared/node/toolInstaller'

// Privilege escalation, package managers and system service managers.
const privileged =
  /\b(sudo|doas|pkexec|su\s+-|apt-get|apt\s+install|apk\s+add|dnf|yum|pacman|zypper|rc-update|rc-service|update-rc\.d|chown)\b|systemctl\s+(?!--user)|loginctl\s+enable-linger\s+\S/

test('every script Outpost runs on a machine stays within the execution account', () => {
  const scripts: [string, string][] = [
    ['outbound setup', machineInstaller()],
    ['SSH setup', sshServiceInstaller('run/node-0123456789abcdef0123456789abcdef.sock', 'a'.repeat(64))],
    ['offline tool package', sshToolInstaller('a'.repeat(64))],
    ['software inspection', inspectionScript(softwareIds, 'marker')],
    ['login shell', loginShell('interactive') + loginShell('noninteractive')],
    ...softwareIds
      .filter(id => id !== 'outpost-terminal')
      .map(id => [`${id} installer`, toolInstaller(id)] as [string, string]),
  ]
  for (const [name, script] of scripts) assert.doesNotMatch(script, privileged, name)
})

test('the machine service runs no privileged command', () => {
  const sources = (directory: string): string[] =>
    readdirSync(directory, { withFileTypes: true }).flatMap(entry =>
      entry.isDirectory()
        ? entry.name === 'vendor'
          ? []
          : sources(join(directory, entry.name))
        : entry.name.endsWith('.ts')
          ? [join(directory, entry.name)]
          : [],
    )
  for (const file of [...sources('machine'), ...sources('shared/node')]) {
    // Strip comments: explaining what Outpost does not do is fine.
    const code = readFileSync(file, 'utf8')
      .replace(/\/\*[\s\S]*?\*\//g, '')
      .replace(/^\s*\/\/.*$/gm, '')
    for (const program of ['sudo', 'doas', 'pkexec', 'su', 'chown', 'rc-update', 'rc-service'])
      assert.doesNotMatch(code, new RegExp(`['"\`]${program}['"\`]`), `${file} runs ${program}`)
    assert.doesNotMatch(code, /\/var\/lib\/|\/etc\/(systemd|init\.d|cron|sudoers)/, `${file} writes a system path`)
  }
})
