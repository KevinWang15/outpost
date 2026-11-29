// The one-time outbound installer, run by an account without administrator rights:
// on an OpenRC machine its crontab starts the connection; on a systemd machine a
// systemd user service does, with lingering the account enables itself.
import assert from 'node:assert/strict'
import { execFile } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import test, { type TestContext } from 'node:test'
import { setTimeout as delay } from 'node:timers/promises'
import { promisify } from 'node:util'
import { createApp } from '../../backend/app'
import { LocalDeployment } from '../../backend/deployment'
import { fakeSoftware } from '../unit/fakes'
import { api } from './helpers'

const exec = promisify(execFile)
const openrc = process.env.OUTPOST_OPENRC_TEST_IMAGE
const systemd = process.env.OUTPOST_SYSTEMD_TEST_IMAGE
const installed = '/home/dev/.outpost/bin/outpost-terminal'

/** A local server whose installer serves the built machine service for `libc`. */
async function server(t: TestContext, libc: 'musl' | 'glibc') {
  const directory = await mkdtemp(join(tmpdir(), 'outpost-outbound-'))
  const name = `outpost-terminal-linux-${process.arch}-${libc}`
  const path = resolve('machine/dist', name)
  await symlink(path, join(directory, name))
  const sum = createHash('sha256')
    .update(await readFile(path))
    .digest('hex')
  await writeFile(join(directory, 'SHA256SUMS'), `${sum}  ${name}\n`)
  const app = await createApp({
    deployment: await LocalDeployment.open(join(directory, 'server')),
    software: fakeSoftware,
    history: false,
    env: { ...process.env, OUTPOST_TERMINAL_ASSET_DIR: directory },
  })
  const hooks = { interrupt: false }
  app.addHook('onSend', async (request, reply, payload) => {
    if (hooks.interrupt && request.url === '/api/machine/enroll' && reply.statusCode === 200) {
      hooks.interrupt = false
      reply.hijack()
      reply.raw.destroy()
    }
    return payload
  })
  const origin = await app.listen({ host: '127.0.0.1', port: 0 })
  t.after(async () => {
    await app.close()
    await rm(directory, { recursive: true, force: true })
  })
  const call = api(origin)
  const { id } = await call<{ id: string }>('POST', '/targets', { kind: 'outbound', name: 'Boot' }, 201)
  const base = '/targets/' + id
  const code = async () => (await call<{ code: string }>('POST', base + '/enrollment')).code
  const enrolled = async () => (await call<{ enrolled: boolean }>('GET', base + '/enrollment')).enrolled
  const online = async (label: string, seconds = 30) => {
    for (const deadline = Date.now() + seconds * 1000; Date.now() < deadline; await delay(250))
      if ((await fetch(origin + '/api' + base + '/sessions')).ok) return
    assert.fail(`The machine did not connect ${label}.`)
  }
  const install = `curl -fsS "$1/api/install/machine.sh" | sh -s -- "$1" "$2"`
  return { origin, id, hooks, code, enrolled, online, install }
}

async function container(t: TestContext, image: string, options: string[] = []) {
  const id = (await exec('docker', ['run', '-d', '--network', 'host', ...options, image])).stdout.trim()
  t.after(() => exec('docker', ['rm', '-f', id]).catch(() => {}))
  return id
}

const connections = (ps: string) => ps.split('\n').filter(line => /outpost-terminal connect/.test(line)).length

test(
  'on OpenRC, the account’s crontab starts the connection at boot, and release removes it',
  { skip: !openrc || process.platform !== 'linux', timeout: 240_000 },
  async t => {
    const machine = await server(t, 'musl')
    const id = await container(t, openrc!, ['--init', '--stop-timeout', '1'])
    const asDev = (...args: string[]) => exec('docker', ['exec', '-u', 'dev', id, ...args], { timeout: 20_000 })
    const enroll = async () =>
      exec(
        'docker',
        [
          'exec',
          '-u',
          'dev',
          '-e',
          'OUTPOST_ENROLLMENT',
          id,
          'sh',
          '-ec',
          machine.install,
          'sh',
          machine.origin,
          machine.id,
        ],
        {
          env: { ...process.env, OUTPOST_ENROLLMENT: await machine.code() },
          timeout: 60_000,
        },
      )
    const table = async () => (await asDev('sh', '-c', 'crontab -l 2>/dev/null || true')).stdout
    const running = async () => connections((await exec('docker', ['exec', id, 'ps', '-o', 'user,args'])).stdout)

    // A fresh install loses its first confirmed redemption. Its normal CLI must
    // be usable to abandon the pending claim and revoke the accepted credential.
    machine.hooks.interrupt = true
    await assert.rejects(enroll(), /Could not confirm enrollment/)
    assert.equal(await machine.enrolled(), true)
    assert.match((await asDev(installed, 'status')).stdout, /Enrollment pending/)
    await asDev(installed, 'unenroll')
    assert.equal(await machine.enrolled(), false)

    const output = (await enroll()).stdout
    assert.match(output, /at boot from this account’s crontab/)
    assert.match(await table(), /outpost-terminal' connect >>.* # outpost-machine/)
    await machine.online('right after setup')
    // Every minute cron finds it running and leaves it be.
    await exec('docker', ['restart', id])
    await machine.online('after a restart', 90)
    assert.equal(await running(), 1)

    await asDev(installed, 'unenroll')
    assert.equal(await machine.enrolled(), false)
    assert.doesNotMatch(await table(), /outpost-machine/)
    for (let i = 0; i < 40 && (await running()) > 0; i++) await delay(250)
    assert.equal(await running(), 0, 'the connection stops with its enrollment')

    // Hold setup just before it writes the crontab, and release the machine meanwhile.
    // Both take the installation lock, so they agree on the final state.
    await exec('docker', [
      'exec',
      id,
      'sh',
      '-ec',
      `cat > /usr/local/bin/crontab <<'SH'
#!/bin/sh
if [ "$1" = - ]; then
  touch /tmp/outpost-crontab-started
  while [ ! -f /tmp/outpost-crontab-continue ]; do sleep 0.05; done
fi
exec /usr/bin/crontab "$@"
SH
chmod 755 /usr/local/bin/crontab`,
    ])
    const installing = enroll()
    const waitFor = (file: string) =>
      exec('docker', ['exec', id, 'sh', '-ec', 'while [ ! -f "$1" ]; do sleep 0.05; done', 'sh', file])
    await waitFor('/tmp/outpost-crontab-started')
    const releasing = asDev(installed, 'unenroll')
    try {
      assert.equal(await Promise.race([releasing.then(() => 'released'), delay(500, 'waiting')]), 'waiting')
    } finally {
      await exec('docker', ['exec', id, 'touch', '/tmp/outpost-crontab-continue'])
      await Promise.all([installing, releasing])
    }
    assert.equal(await machine.enrolled(), false)
    assert.doesNotMatch(await table(), /outpost-machine/)
  },
)

test(
  'on systemd, a user service the account set up itself starts the connection at boot',
  { skip: !systemd || process.platform !== 'linux', timeout: 240_000 },
  async t => {
    const machine = await server(t, 'glibc')
    const id = await container(t, systemd!, ['--privileged', '--cgroupns=private'])
    const directory = await mkdtemp(join(tmpdir(), 'outpost-systemd-'))
    t.after(() => rm(directory, { recursive: true, force: true }))
    const key = join(directory, 'id')
    await exec('ssh-keygen', ['-q', '-t', 'ed25519', '-N', '', '-f', key])
    const authorized = (await readFile(key + '.pub', 'utf8')).trim()
    await exec('docker', [
      'exec',
      id,
      'sh',
      '-c',
      'printf "%s\\n" "$1" > /home/dev/.ssh/authorized_keys && chown dev:dev /home/dev/.ssh/authorized_keys && chmod 600 /home/dev/.ssh/authorized_keys',
      'sh',
      authorized,
    ])
    // A login over SSH, as an operator runs setup: it starts the account's user manager.
    const ssh = (command: string) =>
      exec(
        'ssh',
        [
          '-i',
          key,
          '-p',
          '2222',
          '-o',
          'StrictHostKeyChecking=no',
          '-o',
          'UserKnownHostsFile=/dev/null',
          '-o',
          'LogLevel=ERROR',
          '-o',
          'BatchMode=yes',
          'dev@127.0.0.1',
          command,
        ],
        { timeout: 60_000 },
      )
    for (let i = 0; ; i++) {
      if (
        await ssh('true').then(
          () => true,
          () => false,
        )
      )
        break
      if (i > 120) assert.fail('The systemd machine did not start its SSH server.')
      await delay(250)
    }
    // The command the machine page shows, run in that login.
    const output = (
      await ssh(
        `curl -fsS '${machine.origin}/api/install/machine.sh' | OUTPOST_ENROLLMENT='${await machine.code()}' sh -s -- '${machine.origin}' '${machine.id}'`,
      )
    ).stdout
    assert.match(output, /at boot, as the systemd user service outpost-machine/)
    assert.equal((await ssh('systemctl --user is-enabled outpost-machine')).stdout.trim(), 'enabled')
    assert.equal((await ssh('loginctl show-user dev --property=Linger --value')).stdout.trim(), 'yes')
    await machine.online('right after setup')
    // Nobody logs in after the restart: lingering starts the user service.
    await exec('docker', ['restart', id])
    await machine.online('after a restart', 90)
    const ps = async () => (await exec('docker', ['exec', id, 'ps', '-u', 'dev', '-o', 'args'])).stdout
    assert.equal(connections(await ps()), 1)

    await ssh(`${installed} unenroll`)
    assert.equal(await machine.enrolled(), false)
    await assert.rejects(ssh('systemctl --user is-enabled outpost-machine'))
    for (let i = 0; i < 40 && connections(await ps()) > 0; i++) await delay(250)
    assert.equal(connections(await ps()), 0, 'the connection stops with its enrollment')
  },
)
