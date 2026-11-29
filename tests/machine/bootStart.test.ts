// How an outbound machine starts its connection at boot, without an administrator,
// with stand-ins for systemctl, loginctl and crontab.
import assert from 'node:assert/strict'
import { chmodSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import test, { type TestContext } from 'node:test'
import { setTimeout as delay } from 'node:timers/promises'
import { bootStart, installBootStart, removeBootStart } from '../../machine/bootStart'
import { machineExecutable } from '../../machine/state'
import { machine } from './fixtures'

/** Stand-in commands on PATH: each logs its arguments; `available` lists those that exist. */
function commands(
  t: TestContext,
  home: string,
  options: { userManager: boolean; linger: 'yes' | 'no' | 'allowed'; cron: boolean },
) {
  const bin = join(home, 'stubs')
  const calls = join(home, 'calls')
  mkdirSync(bin)
  const script = (name: string, body: string) => {
    writeFileSync(join(bin, name), `#!/bin/sh\nPATH=/usr/bin:/bin\necho "${name} $*" >> '${calls}'\n${body}\n`)
    chmodSync(join(bin, name), 0o755)
  }
  script('systemctl', options.userManager ? 'exit 0' : 'exit 1')
  const linger = join(home, 'linger')
  writeFileSync(linger, options.linger === 'yes' ? 'yes' : 'no')
  script(
    'loginctl',
    `case "$1" in
  show-user) cat '${linger}' ;;
  enable-linger) ${options.linger === 'allowed' ? `echo yes > '${linger}'` : 'echo "Access denied" >&2; exit 1'} ;;
esac`,
  )
  const table = join(home, 'crontab')
  if (options.cron)
    script(
      'crontab',
      `case "$1" in
  -l) [ -f '${table}' ] && cat '${table}' || { echo "no crontab for dev" >&2; exit 1; } ;;
  -) cat > '${table}' ;;
esac`,
    )
  // The installed executable records that it was started to connect.
  mkdirSync(join(home, '.outpost', 'bin'), { recursive: true })
  writeFileSync(machineExecutable(), `#!/bin/sh\necho "$*" >> '${join(home, 'started')}'\n`)
  chmodSync(machineExecutable(), 0o755)
  const path = process.env.PATH
  const config = process.env.XDG_CONFIG_HOME
  // Only the stand-ins: the machine's own crontab or systemctl must not answer.
  process.env.PATH = bin
  delete process.env.XDG_CONFIG_HOME
  t.after(() => {
    process.env.PATH = path
    if (config !== undefined) process.env.XDG_CONFIG_HOME = config
  })
  const started = async () => {
    for (let i = 0; i < 100 && !existsSync(join(home, 'started')); i++) await delay(20)
    return existsSync(join(home, 'started')) ? readFileSync(join(home, 'started'), 'utf8').trim() : ''
  }
  return {
    calls: () => (existsSync(calls) ? readFileSync(calls, 'utf8') : ''),
    table: () => (existsSync(table) ? readFileSync(table, 'utf8') : ''),
    writeTable: (text: string) => writeFileSync(table, text),
    started,
  }
}

test('an account that may linger starts its connection as a systemd user service', async t => {
  const home = machine(t)
  const stub = commands(t, home, { userManager: true, linger: 'allowed', cron: true })
  assert.equal(await installBootStart(), 'systemd')
  const unit = readFileSync(join(home, '.config/systemd/user/outpost-machine.service'), 'utf8')
  assert.match(unit, new RegExp(`ExecStart='?${machineExecutable()}'? connect`))
  assert.match(unit, /WantedBy=default\.target/)
  assert.match(stub.calls(), /loginctl enable-linger/)
  assert.match(stub.calls(), /systemctl --user enable outpost-machine\.service/)
  assert.match(stub.calls(), /systemctl --user restart outpost-machine\.service/)
  assert.equal(stub.table(), '', 'the crontab is left alone')
  assert.equal(await bootStart(), 'systemd')
  await removeBootStart()
  assert.equal(existsSync(join(home, '.config/systemd/user/outpost-machine.service')), false)
  assert.match(stub.calls(), /systemctl --user disable outpost-machine\.service/)
  assert.equal(await bootStart(), null)
})

test("without lingering, the account's crontab starts it, and other entries stay", async t => {
  const home = machine(t)
  const stub = commands(t, home, { userManager: true, linger: 'no', cron: true })
  stub.writeTable('0 3 * * * backup.sh\n')
  assert.equal(await installBootStart(), 'cron')
  assert.equal(await stub.started(), 'connect', 'it connects right away')
  const lines = stub.table().trim().split('\n')
  assert.equal(lines[0], '0 3 * * * backup.sh')
  assert.match(lines[1], /^\* \* \* \* \* .*outpost-terminal'? connect >>.*outbound\.log'? 2>&1 # outpost-machine$/)
  assert.equal(existsSync(join(home, '.config/systemd/user/outpost-machine.service')), false)
  // Setting up again replaces its entry rather than adding another.
  assert.equal(await installBootStart(), 'cron')
  assert.equal(stub.table().trim().split('\n').length, 2)
  assert.equal(await bootStart(), 'cron')
  await removeBootStart()
  assert.equal(stub.table(), '0 3 * * * backup.sh\n')
})

test('with neither, it connects until the machine restarts and says so', async t => {
  const home = machine(t)
  const stub = commands(t, home, { userManager: false, linger: 'no', cron: false })
  assert.equal(await installBootStart(), null)
  assert.equal(await stub.started(), 'connect')
  assert.equal(await bootStart(), null)
})
