import { expect, test as base } from '@playwright/test'
import { execFileSync, spawn, type ChildProcess } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { createServer, type AddressInfo } from 'node:net'
import { once } from 'node:events'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { useDomRenderer } from './terminal-fixture'

async function stop(proc: ChildProcess) {
  if (proc.exitCode === null && proc.signalCode === null) {
    const exit = once(proc, 'exit')
    proc.kill()
    await exit
  }
}

const notice = 'IT reviews remote access and keeps these records for 30 days.'
type Gateway = { dir: string; publicURL: string; origin: string; token: string; certificate: string; database: string }

// The employee and reviewer use separate listeners on a real Gateway.
const test = base.extend<{ gateway: Gateway }>({
  gateway: async ({ page }, use) => {
    const errors: string[] = []
    page.on('pageerror', err => errors.push(err.message))
    const dir = await mkdtemp(join(tmpdir(), 'outpost-admin-'))
    const config = join(dir, 'gateway.json')
    const database = join(dir, 'audit.sqlite')
    const certificate = join(dir, 'gateway.crt')
    const privateKey = join(dir, 'gateway.key')
    const bin = process.env.OUTPOST_SERVER_BIN ?? resolve('target/debug/outpost-server')
    const settings = {
      tls: { certificate, privateKey },
      tunnelListen: '127.0.0.1:0',
      adminListen: '127.0.0.1:0',
      minimumVersion: 'none',
      signupOpen: true,
      audit: { mode: 'required', database, notice },
    }
    try {
      execFileSync(
        'openssl',
        [
          'req',
          '-x509',
          '-newkey',
          'ec',
          '-pkeyopt',
          'ec_paramgen_curve:P-256',
          '-nodes',
          '-subj',
          '/CN=localhost',
          '-addext',
          'subjectAltName=IP:127.0.0.1',
          '-addext',
          'basicConstraints=critical,CA:FALSE',
          '-days',
          '1',
          '-keyout',
          privateKey,
          '-out',
          certificate,
        ],
        { stdio: 'ignore' },
      )
      await writeFile(config, JSON.stringify(settings), { mode: 0o600 })
      await writeFile(database, '', { mode: 0o600 })
      // The public origin must be known before starting the Gateway.
      const listener = createServer().listen(0, '127.0.0.1')
      await once(listener, 'listening')
      const { port } = listener.address() as AddressInfo
      await new Promise<void>(resolve => listener.close(() => resolve()))
      const publicURL = 'http://127.0.0.1:' + port
      const proc = spawn(bin, ['--mode', 'gateway', '--port', String(port), '--data-dir', dir], {
        env: {
          PATH: process.env.PATH,
          HOME: dir,
          OUTPOST_GATEWAY_CONFIG: config,
          PUBLIC_APP_URL: publicURL,
        },
        stdio: ['ignore', 'pipe', 'inherit'],
      })
      try {
        let output = ''
        proc.stdout.on('data', chunk => {
          output += chunk
        })
        await expect.poll(() => output.includes('Gateway admin token file: '), { timeout: 45000 }).toBe(true)
        const origin = output.match(/Gateway admin listening at (http:\/\/127\.0\.0\.1:\d+)/)![1]
        const token = (await readFile(output.match(/Gateway admin token file: (.*)/)![1].trim(), 'utf8')).trim()
        await use({ dir, publicURL, origin, token, certificate, database })
        expect(errors).toEqual([])
      } finally {
        await stop(proc)
      }
    } finally {
      await rm(dir, { recursive: true, force: true })
    }
  },
})
test.use({ trace: 'off' })
test.describe.configure({ timeout: 120_000 })

test('Gateway admin reviews the journal and saves policy without changing live access', async ({ page, gateway }) => {
  const { dir, origin, token, database } = gateway
  const config = join(dir, 'gateway.json')
  const readConfig = async () => JSON.parse(await readFile(config, 'utf8'))
  const settings = await readConfig()
  const accounts = new DatabaseSync(join(dir, 'gateway', 'outpost.sqlite'))
  accounts.exec(
    "INSERT INTO users VALUES ('person','alex@example.org','Alex','unused',NULL,'now'); INSERT INTO gateway_servers VALUES ('work','person','Work PC','unused')",
  )
  accounts.close()
  const journal = new DatabaseSync(database)
  journal.exec(
    "WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<51) INSERT INTO gateway_events (at_ms, id,account,login,workstation,revision,operation,bytes,status,results) SELECT 1700000000000+n,n,'person','login','work','r','/api/history/search',232,200,3 FROM ids",
  )
  // Place the recording behind a full page of ordinary audit events.
  const id = '6309323c-3adf-4ea5-87ae-14be6281214e'
  journal
    .prepare("UPDATE gateway_events SET id=?,operation='/api/gateway/terminal',status=NULL,results=NULL WHERE seq=1")
    .run(id)
  journal
    .prepare(
      "INSERT INTO gateway_recordings (id,target,session,duration_us,reason) VALUES (?,'machine','session',1200000,'viewer disconnected')",
    )
    .run(id)
  let seq = 0
  const insert = journal.prepare(
    'INSERT INTO gateway_frames (recording, seq,elapsed_us,kind,bytes,data) VALUES (?,?,?,?,?,?)',
  )
  const append = (at: number, kind: string, data: Buffer | null) =>
    insert.run(id, ++seq, at, kind, data?.length ?? 7, data)
  const screen = (message: object, at = 0) => append(at, 'screen', Buffer.from(JSON.stringify(message)))
  screen({ type: 'restore', checkpoint: { phase: 'begin', version: 1, cols: 80, rows: 12, altScreen: false } })
  screen({ type: 'restore', checkpoint: { phase: 'data', buffer: 'normal', data: 'Opening screen\r\n' } })
  screen({ type: 'restore', checkpoint: { phase: 'end', footer: '' } })
  screen({ type: 'ready' })
  append(100000, 'input', null)
  // Cross an API page and split both a color sequence and a multibyte character.
  for (let n = 0; n < 250; n++) append(150000, 'output', Buffer.from('\r'))
  const sample = Buffer.from('\x1b[32m中文 release ready\x1b[0m')
  append(200000, 'output', sample.subarray(0, 3))
  append(250000, 'output', sample.subarray(3, 6))
  append(300000, 'output', sample.subarray(6))
  screen({ type: 'geometry', cols: 96, rows: 20 }, 500000)
  journal
    .prepare(
      "UPDATE gateway_recordings SET frame_count=?,display_bytes=(SELECT sum(bytes) FROM gateway_frames WHERE kind<>'input') WHERE id=?",
    )
    .run(seq, id)
  journal.close()
  const click = (name: string) => page.getByRole('button', { name, exact: true }).click()
  await page.goto(origin)
  const field = page.getByLabel('Admin token')
  await field.fill('invalid')
  await click('Unlock console')
  await expect(page.getByRole('alert')).toContainText('current admin token')
  await field.fill(token)
  await click('Unlock console')
  await expect(page.getByText('Auditing required')).toBeVisible()
  await expect(page.getByRole('row')).toHaveCount(51)
  await click('Older')
  await expect(page.getByRole('row')).toHaveCount(2)
  await click('Details for event 1')
  await expect(page.getByRole('dialog')).toContainText('alex@example.org')
  await expect(page.getByRole('dialog')).toContainText('Work PC')
  await click('Close')
  await click('Newer')
  await expect(page.getByRole('row')).toHaveCount(51)
  await page.getByLabel('Event type').selectOption('terminal')
  await click('Replay')
  const review = page.getByRole('dialog', { name: 'Terminal recording' })
  await expect(review.locator('.xterm-rows')).toContainText('Opening screen')
  await expect(review.locator('.xterm-rows')).not.toContainText('release ready')
  await expect(review).toContainText('7 B input')
  await click('Play')
  await expect(review).toContainText('96 × 20')
  await expect(review.locator('.xterm-rows')).toContainText('中文 release ready')
  await page.keyboard.press('Home')
  await expect(review).toContainText('80 × 12')
  await expect(review.locator('.xterm-rows')).not.toContainText('release ready')
  await page.keyboard.press('End')
  await expect(review.locator('.xterm-rows')).toContainText('中文 release ready')
  await click('Close recording')
  await expect(page.locator('.xterm')).toHaveCount(0)
  // A missing final frame leaves no gap in the remaining sequence numbers.
  const damaged = new DatabaseSync(database)
  damaged.prepare('DELETE FROM gateway_frames WHERE recording=? AND seq=?').run(id, seq)
  damaged.close()
  await click('Replay')
  await expect(review).toContainText('Incomplete recording')
  await expect(page.locator('.xterm')).toHaveCount(0)
  await click('Close recording')
  await page.getByLabel('Event type').selectOption('')
  await expect(page.getByRole('row')).toHaveCount(51)
  await page.setViewportSize({ width: 390, height: 800 })
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(390)
  await page.getByRole('searchbox').fill('no such user')
  await expect(page.getByText('No matching events on this page.')).toBeVisible()
  await click('Settings')
  await expect(page.getByLabel('Employee notice')).toHaveValue(notice)
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(390)
  await page.getByRole('switch', { name: 'Require auditing' }).click()
  await page.getByLabel('Minimum Outpost version').fill('1.0.12')
  page.once('dialog', dialog => dialog.dismiss())
  await click('Save for restart')
  expect(await readConfig()).toEqual(settings)
  page.once('dialog', dialog => dialog.accept())
  await click('Save for restart')
  await expect(page.getByText('Restart required.')).toBeVisible()
  await expect(page.getByText('Auditing required')).toBeVisible()
  expect(await readConfig()).toMatchObject({
    minimumVersion: '1.0.12',
    audit: { mode: 'off', archive: { database, notice } },
  })
  await click('Lock')
  await expect(field).toBeEmpty()
  expect(await page.evaluate(() => localStorage.length + sessionStorage.length)).toBe(0)
})

test('a paired terminal replays the same restored screen and live output in the admin console', async ({
  page,
  browser,
  gateway,
}) => {
  // Give just this disposable Outpost server the test trust root. All machines
  // and agent processes come from the normal browser suite's offline fixture.
  const context = await browser.newContext()
  const local = spawn(process.execPath, ['--import', 'tsx', 'tests/browser/server.ts'], {
    env: { ...process.env, PORT: '0', SSL_CERT_FILE: gateway.certificate },
    stdio: ['ignore', 'pipe', 'inherit'],
  })
  const click = (name: string) => page.getByRole('button', { name, exact: true }).click()
  try {
    const direct = await context.newPage()
    await direct.addInitScript(useDomRenderer)
    let log = ''
    local.stdout.on('data', chunk => {
      log += chunk
    })
    await expect.poll(() => log).toContain('Outpost local mode listening at')
    const url = log.match(/Outpost local mode listening at (http:\/\/127\.0\.0\.1:\d+)/)![1]
    const headers = { 'x-outpost-request': '1' }
    const [target] = await (await direct.request.get(url + '/api/targets')).json()
    const created = await direct.request.post(url + '/api/targets/' + target.id + '/sessions', {
      headers,
      data: { name: 'Build review', rootDir: '~/gateway-test', tool: 'claude', createDirectory: true },
    })
    expect(created.ok()).toBeTruthy()
    const session = await created.json()
    await writeFile(join(session.rootDir, 'capture-input'), '')
    await direct.goto(url + '/terminal?target=' + target.id + '&session=' + session.id)
    await expect(direct.locator('.xterm-rows')).toContainText('OUTPOST_FIXTURE_READY')

    const signup = await page.request.post(gateway.publicURL + '/api/auth/signup', {
      headers,
      data: { email: 'alex@example.org', name: 'Alex', password: randomUUID() },
    })
    expect(signup.status()).toBe(201)
    await page.goto((await signup.json()).devUrl)
    await click('Verify email')
    // Pass the one-time token between contexts without using the host clipboard.
    const issued = page.waitForResponse(gateway.publicURL + '/api/gateway/token')
    await click('Generate pairing token')
    const { token } = await (await issued).json()
    const pairing = await context.newPage()
    await pairing.goto(url + '/gateway/connect')
    await pairing.getByLabel('Pairing token').fill(token)
    await pairing.getByRole('button', { name: 'Review connection' }).click()
    await pairing.getByLabel('Server name').fill('Work PC')
    await pairing.getByRole('checkbox').check()
    await pairing.getByRole('button', { name: 'Connect server' }).click()
    await expect(pairing.getByRole('heading', { name: 'Connected to Gateway' })).toBeVisible()

    await page.reload()
    await expect(page.getByText('Online', { exact: true })).toBeVisible()
    await click('Open')
    await expect(page.getByText(/records the restored screen/)).toBeVisible()
    await click('I understand, continue')
    await click('Open terminal')
    const remote = page.locator('.gateway-screen .xterm-rows')
    await expect(remote).toContainText('OUTPOST_FIXTURE_READY')
    await expect(page.getByRole('dialog').getByRole('status')).toHaveText('Connected')
    // The fixture replies to this marker. The PTY has echo disabled.
    await page.keyboard.insertText('OUTPOST_KEYS_END')
    await expect(remote).toContainText('OUTPOST_KEYBOARD_COMPLETE:1!')
    await expect(direct.locator('.xterm-rows')).toContainText('OUTPOST_KEYBOARD_COMPLETE:1!')
    await click('Disconnect')

    await page.goto(gateway.origin)
    await page.getByLabel('Admin token').fill(gateway.token)
    await click('Unlock console')
    await page.getByLabel('Event type').selectOption('terminal')
    // The unfiltered journal includes both the start and the close.
    await expect(page.getByRole('button', { name: 'Replay' })).toHaveCount(1)
    await click('Replay')
    const review = page.getByRole('dialog', { name: 'Terminal recording' })
    await expect(review).toContainText('viewer disconnected')
    await expect(review.locator('.xterm-rows')).toContainText('OUTPOST_FIXTURE_READY')
    await page.keyboard.press('End')
    await expect(review.locator('.xterm-rows')).toContainText('OUTPOST_KEYBOARD_COMPLETE:1!')
  } finally {
    await context.close()
    await stop(local)
  }
})
