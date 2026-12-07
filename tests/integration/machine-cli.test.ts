import assert from 'node:assert/strict'
import { execFileSync, spawnSync } from 'node:child_process'
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readlinkSync,
  realpathSync,
  rmSync,
  symlinkSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test, { type TestContext } from 'node:test'
import { terminalBinary } from './helpers'

function installer(t: TestContext) {
  const home = realpathSync(mkdtempSync(join(tmpdir(), 'outpost-cli-')))
  t.after(() => rmSync(home, { recursive: true, force: true }))
  const bin = join(home, '.outpost', 'bin')
  mkdirSync(bin, { recursive: true })
  const env = { ...process.env, HOME: home, PATH: '/usr/bin:/bin' }
  const service = join(bin, 'outpost-terminal')
  const run = (...args: string[]) => execFileSync(service, args, { env, encoding: 'utf8' })
  const install = () => {
    const stage = mkdtempSync(join(bin, '.setup.'))
    const exe = join(stage, 'machine')
    copyFileSync(terminalBinary, exe)
    const result = spawnSync(exe, ['enroll', '--install', 'ssh', 'run/node-' + 'a'.repeat(32) + '.sock'], {
      env,
      encoding: 'utf8',
    })
    assert.equal(result.status, 0, result.stderr)
    return result
  }
  return { home, env, wrapper: join(bin, 'outpost'), run, install }
}

test(
  'machine setup exposes the CLI in the user bin across updates and unenrollment',
  { skip: process.platform === 'win32' },
  t => {
    const { home, wrapper, install, run } = installer(t)
    const link = join(home, '.local', 'bin', 'outpost')
    const profile = join(home, '.zshrc')
    writeFileSync(profile, '# my shell settings\n')
    assert.match(install().stdout, /export PATH=/)
    assert.equal(readlinkSync(link), wrapper)
    assert.match(
      execFileSync(link, ['new', '--help'], { env: { ...process.env, HOME: home }, encoding: 'utf8' }),
      /Usage: outpost new/,
    )
    assert.equal(install().stderr, '')
    run('unenroll')
    assert.equal(readlinkSync(link), wrapper)
    run('uninstall')
    assert.equal(existsSync(link), false)
    assert.throws(() => readlinkSync(link), { code: 'ENOENT' })
    assert.equal(readFileSync(profile, 'utf8'), '# my shell settings\n')
  },
)

test(
  'machine setup preserves CLI conflicts and enrolls when the user bin is unavailable',
  { skip: process.platform === 'win32' },
  t => {
    const { home, env, wrapper, install, run } = installer(t)
    const bin = join(home, 'bin')
    const link = join(bin, 'outpost')
    env.PATH = bin + ':' + env.PATH
    install()
    assert.equal(readlinkSync(link), wrapper)
    unlinkSync(link)
    symlinkSync('my-other-cli', link)
    assert.match(install().stderr, /Keeping existing/)
    assert.equal(readlinkSync(link), 'my-other-cli')
    run('uninstall')
    assert.equal(readlinkSync(link), 'my-other-cli')

    env.PATH = '/usr/bin:/bin'
    writeFileSync(join(home, '.local'), 'occupied')
    assert.match(install().stderr, /Could not link the Outpost CLI/)
    assert.match(run('status'), /SSH/i)
    assert.equal(readFileSync(join(home, '.local'), 'utf8'), 'occupied')
  },
)
