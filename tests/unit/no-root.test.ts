// Outpost never needs or uses administrator rights on a machine (CONTRIBUTING.md).
import assert from 'node:assert/strict'
import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import test from 'node:test'

function rustSources(directory: string): string[] {
  return readdirSync(directory, { withFileTypes: true }).flatMap(entry =>
    entry.isDirectory()
      ? entry.name === 'target'
        ? []
        : rustSources(join(directory, entry.name))
      : entry.name.endsWith('.rs')
        ? [join(directory, entry.name)]
        : [],
  )
}

function stripComments(source: string): string {
  return source.replace(/\/\*[\s\S]*?\*\//g, '').replace(/^\s*\/\/.*$/gm, '')
}

// Privilege escalation, system package managers, and system-wide service managers.
const privilegedCommand =
  /\b(sudo|doas|pkexec|su\s+-|apt-get|apt\s+install|apk\s+add|dnf|yum|pacman|zypper|rc-update|rc-service|update-rc\.d|chown)\b/

test('Rust machine service, installer templates, and All-in-One launcher run no privileged command', () => {
  const files = [
    ...rustSources('crates/outpost-machine/src'),
    ...rustSources('crates/outpost-server/src'),
    ...rustSources('desktop/all-in-one'),
  ]
  assert.ok(files.length > 0, 'expected Rust source files to audit')

  for (const file of files) {
    const code = stripComments(readFileSync(file, 'utf8'))
    for (const program of ['sudo', 'doas', 'pkexec', 'su', 'chown', 'rc-update', 'rc-service'])
      assert.doesNotMatch(code, new RegExp(`["']${program}["']`), `${file} invokes ${program}`)
    assert.doesNotMatch(code, /\/var\/lib\/|\/etc\/(systemd|init\.d|cron|sudoers)/, `${file} writes a system path`)
  }
})

test('server installer and software inspection templates stay within the execution account', () => {
  const templateFiles = [
    'crates/outpost-server/src/installations.rs',
    'crates/outpost-server/src/software.rs',
    'crates/outpost-server/src/transport.rs',
    'crates/outpost-machine/src/software.rs',
    'crates/outpost-machine/src/boot_start.rs',
  ]
  for (const file of templateFiles) {
    const code = stripComments(readFileSync(file, 'utf8'))
    assert.doesNotMatch(code, privilegedCommand, `${file} contains a privileged command`)
    assert.doesNotMatch(code, /systemctl\s+(?!--user\b|{})/, `${file} runs system-wide systemctl`)
    assert.doesNotMatch(code, /loginctl\s+enable-linger\s+[^\s`"]+/, `${file} enables linger for another account`)
  }
})
