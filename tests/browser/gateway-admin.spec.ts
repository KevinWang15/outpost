import { expect, test as base } from '@playwright/test'
import { execFileSync, spawn, type ChildProcess } from 'node:child_process'
import { createHash, randomBytes, randomUUID } from 'node:crypto'
import { parseDesktopLoginCallback } from '../fixtures/desktop-login'
import { createServer, type AddressInfo } from 'node:net'
import { once } from 'node:events'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { outpostVersion } from '../../shared/outpostRelease'
import { newSession } from './chat-fixture'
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

test('audit search filters the full journal and keeps a stable page while new events arrive', async ({
  page,
  gateway,
}) => {
  const { dir, origin, database, token } = gateway
  const accounts = new DatabaseSync(join(dir, 'gateway', 'outpost.sqlite'))
  accounts.exec(`
    INSERT INTO users VALUES ('person','alex@example.org','Alex 林','unused',NULL,'now');
    INSERT INTO gateway_servers VALUES ('work','person','研发主机','unused');
  `)
  accounts.close()
  const start = Date.parse('2026-01-01T00:00:00Z')
  const journal = new DatabaseSync(database)
  journal.exec(`
    WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<2200)
    INSERT INTO gateway_events (seq, at_ms, id, account, login, workstation, revision, operation, bytes, status)
    SELECT n, ${start} + n*60000 + 59999, 'op-'||n, 'person', 'login', 'work', 'r',
      'GET /api/desktop/targets/{target_id}/sessions', 1, iif(n%40=0,503,200) FROM ids;
  `)
  journal.close()

  const click = (name: string) => page.getByRole('button', { name, exact: true }).click()
  const event = (seq: number) => page.getByRole('button', { name: 'Details for event ' + seq, exact: true })
  const search = page.getByLabel('Search audit log')
  await page.goto(origin)
  await page.getByLabel('Admin token').fill(token)
  await click('Unlock console')
  await expect(event(2200)).toBeVisible()
  await search.fill('LIST sessions example.org')
  await page.getByLabel('Event type').selectOption('response')
  await page.getByLabel('Outcome', { exact: true }).selectOption('server')
  await expect(event(240)).toBeVisible()
  await click('Older')
  await expect(event(200)).toBeVisible()
  await expect(event(40)).toBeVisible()
  await expect(page.getByRole('button', { name: 'Older' })).toBeDisabled()
  const live = new DatabaseSync(database)
  live.exec(`INSERT INTO gateway_events (at_ms,id,account,login,workstation,revision,operation,bytes,status)
    VALUES (${start} + 2201*60000,'new','person','login','work','r','GET /api/targets/{target_id}/sessions',1,503)`)
  live.close()
  await click('Newer')
  await expect(event(240)).toBeVisible()
  await expect(event(2201)).toHaveCount(0)
  await click('Refresh')
  await expect(event(2201)).toBeVisible()

  await click('Filters')
  const account = page.getByLabel('Account', { exact: true })
  const server = page.getByLabel('Server', { exact: true })
  const empty = page.getByText('No events match these filters.')
  await account.fill('研发')
  await expect(empty).toBeVisible()
  await account.fill('aLeX 林')
  await expect(event(2201)).toBeVisible()
  await server.fill('alex@example.org')
  await expect(empty).toBeVisible()
  await server.fill('研发')
  await page.getByLabel('From (UTC)', { exact: true }).fill('2026-01-01T01:20')
  await page.getByLabel('Through (UTC)', { exact: true }).fill('2026-01-01T01:20')
  await expect(page.getByRole('row')).toHaveCount(2)
  await expect(event(80)).toBeVisible()
  await page.getByLabel('Through (UTC)', { exact: true }).fill('2026-01-01T01:19')
  await expect(page.getByText('Choose an end time at or after the start time.')).toBeVisible()
  await click('Clear filters')
  await expect(event(2201)).toBeVisible()
  await expect(search).toBeEmpty()
  await click('Last page')
  await expect(event(1)).toBeVisible()
  await click('First page')
  await expect(event(2201)).toBeVisible()
  await click('Page 3')
  await expect(event(2101)).toBeVisible()
  const jump = page.getByRole('spinbutton', { name: 'Go to page' })
  await jump.fill('20')
  await jump.press('Enter')
  await expect(event(1251)).toBeVisible()
  await page.getByRole('combobox', { name: 'Rows per page' }).selectOption('25')
  await expect(page.getByRole('row')).toHaveCount(26)
  await expect(page.getByLabel('Outcome', { exact: true })).toHaveValue('')
  await expect(page.getByLabel('Through (UTC)', { exact: true })).toBeEmpty()
  for (const width of [1250, 860, 390, 320]) {
    await page.setViewportSize({ width, height: 800 })
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width)
  }
  await search.fill('op-2201')
  await click('Lock')
  await page.getByLabel('Admin token').fill(token)
  await click('Unlock console')
  await expect(search).toBeEmpty()
  await expect(account).toBeHidden()
  await expect(event(2201)).toBeVisible()
})

test('deep search scans ANSI output, pages all occurrences and replays before a same-frame erase', async ({
  page,
  gateway,
}) => {
  const { database, origin, token } = gateway
  const id = randomUUID()
  const broken = randomUUID()
  const db = new DatabaseSync(database)
  const screen = (msg: object) => Buffer.from(JSON.stringify(msg))
  const frames: Buffer[] = [
    screen({ type: 'restore', checkpoint: { phase: 'begin', version: 1, cols: 80, rows: 12, altScreen: false } }),
    screen({
      type: 'restore',
      checkpoint: { phase: 'data', buffer: 'normal', data: 'Opening text\r\n' + 'unrelated line\r\n'.repeat(25) },
    }),
    screen({ type: 'restore', checkpoint: { phase: 'end', footer: '' } }),
    screen({ type: 'ready' }),
  ]
  const data = Buffer.from('Found 中')
  frames.push(
    data.subarray(0, data.length - 1),
    Buffer.concat([data.subarray(-1), Buffer.from('\x1b[32m文\x1b[0m visible\r\x1b[2Kerased\r\n')]),
  )
  frames.push(Buffer.from(Array.from({ length: 74 }, (_, i) => 'line ' + (i + 2) + ' 中文 visible\r\n').join('')))
  for (const recording of [id, broken]) {
    db.prepare(
      "INSERT INTO gateway_events(at_ms,id,account,login,workstation,revision,operation,bytes) VALUES (1700000000000,?,'person','login','pc','r','/api/terminal',0)",
    ).run(recording)
    db.prepare(
      "INSERT INTO gateway_recordings(id,target,session,frame_count,display_bytes,duration_us,reason) VALUES (?,'target','session',?,?,2000000,'ended')",
    ).run(
      recording,
      frames.length,
      frames.reduce((n, b) => n + b.length, 0),
    )
  }
  const insert = db.prepare('INSERT INTO gateway_frames VALUES(?,?,?,?,?,?)')
  frames.forEach((data, i) => insert.run(id, i + 1, i < 4 ? 0 : 600000, i < 4 ? 'screen' : 'output', data.length, data))
  db.close()

  const click = (name: string) => page.getByRole('button', { name, exact: true }).click()
  await page.goto(origin)
  await page.getByLabel('Admin token').fill(token)
  await click('Unlock console')
  await click('Deep search')
  const phrase = page.getByLabel('Search terminal output')
  await phrase.fill('中文 VISIBLE')
  const request = page.waitForRequest(req => req.url().endsWith('/search'))
  await click('Search recordings')
  expect((await request).method()).toBe('POST')
  await expect(page.locator('#scan-status')).toContainText('2 of 2 recordings · 75 matches')
  await expect(page.getByText(/recordings skipped/)).toContainText('1')
  await expect(page.locator('#hits mark')).toHaveCount(50)
  await page.getByRole('button', { name: 'Replay' }).first().click()
  const review = page.getByRole('dialog', { name: 'Terminal recording' })
  await expect(review.locator('.xterm-rows')).toContainText('Found 中文 visible')
  await expect(review.locator('.xterm-rows')).not.toContainText('erased')
  await expect(review.locator('mark')).toHaveText('中文 visible')
  await page.keyboard.press('End')
  await expect(review.locator('.xterm-rows')).toContainText('line 75')
  await click('Close recording')
  await click('Next')
  await expect(page.locator('#hits mark')).toHaveCount(25)
  await expect(page.locator('#hits tr').last()).toContainText('line 75')
  await page.getByRole('combobox', { name: 'Rows per page' }).selectOption('100')
  await expect(page.locator('#hits mark')).toHaveCount(75)
  await phrase.fill('Opening text')
  await click('Search recordings')
  await expect(page.locator('#scan-status')).toContainText('1 match')
  await click('Replay')
  await expect(review.locator('.xterm-rows')).toContainText('Opening text')
  await page.keyboard.press('End')
  await expect(review.locator('.xterm-rows')).toContainText('line 75')
  await click('Close recording')

  // Keep one request pending to make Stop deterministic.
  let release!: () => void
  const held = new Promise<void>(resolve => {
    release = resolve
  })
  await page.route('**/audit/*/search', async route => {
    await held
    await route.abort()
  })
  const pending = page.waitForRequest(req => req.url().endsWith('/search'))
  await click('Search recordings')
  await pending
  await click('Stop search')
  release()
  await expect(page.locator('#scan-status')).toContainText('Stopped')
  await click('Lock')
  await expect(phrase).toHaveValue('')
  await expect(page.locator('#hits')).toBeEmpty()
})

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
  const removedServer = randomUUID()
  journal
    .prepare(
      "UPDATE gateway_events SET workstation=?,operation='GET /api/desktop/targets/{target_id}/sessions' WHERE seq=51",
    )
    .run(removedServer)
  journal.exec(
    "UPDATE gateway_events SET operation='/api/gateway/servers/{id}/acknowledge',notice_sha256='notice' WHERE seq=50",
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
  // A windowed viewer requests older rows on the same connection.
  screen({ type: 'restore', checkpoint: { phase: 'begin', version: 1, cols: 80, rows: 12, altScreen: false } }, 120000)
  screen({ type: 'restore', checkpoint: { phase: 'data', buffer: 'normal', data: 'Older rows\r\n' } }, 120000)
  screen({ type: 'restore', checkpoint: { phase: 'end', footer: '' } }, 120000)
  // Cross an API page and split both a color sequence and a multibyte character.
  for (let n = 0; n < 247; n++) append(150000, 'output', Buffer.from('\r'))
  const sample = Buffer.from('\x1b[32m中文 release ready\x1b[0m')
  append(200000, 'output', sample.subarray(0, 3))
  append(250000, 'output', sample.subarray(3, 6))
  append(300000, 'output', sample.subarray(6))
  screen({ type: 'geometry', cols: 168, rows: 43 }, 500000)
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
  // Long server IDs and routes used to squeeze even “Response” onto two lines.
  for (const width of [1250, 860, 390]) {
    await page.setViewportSize({ width, height: 800 })
    for (const label of ['Response', 'Acknowledged']) {
      const badge = page.getByText(label, { exact: true }).first()
      expect(
        await badge.evaluate(el => {
          const text = document.createRange()
          text.selectNodeContents(el)
          const cell = el.closest('td')!
          return text.getClientRects().length === 1 && cell.scrollWidth <= cell.clientWidth
        }),
      ).toBe(true)
    }
  }
  await page.setViewportSize({ width: 1360, height: 900 })
  await page.getByRole('searchbox').fill(removedServer)
  await expect(page.getByRole('row')).toHaveCount(2)
  await expect(page.getByText('List sessions', { exact: true })).toBeVisible()
  await click('Details for event 51')
  await expect(page.getByRole('dialog')).toContainText(removedServer)
  await click('Close')
  await page.getByRole('searchbox').clear()
  await click('Older')
  await expect(page.getByRole('row')).toHaveCount(2)
  await click('Details for event 1')
  await expect(page.getByRole('dialog')).toContainText('alex@example.org')
  await expect(page.getByRole('dialog')).toContainText('Work PC')
  await click('Close')
  await click('Newer')
  await expect(page.getByRole('row')).toHaveCount(51)
  await page.getByLabel('Search audit log').fill('machine viewer TERMINAL')
  await expect(page.getByRole('button', { name: 'Replay' })).toHaveCount(1)
  await page.getByLabel('Search audit log').fill('中文 release ready')
  await expect(page.getByText('No events match these filters.')).toBeVisible()
  await click('Clear filters')
  await page.getByLabel('Event type').selectOption('terminal')
  await page.getByLabel('Outcome', { exact: true }).selectOption('unfinished')
  await expect(page.getByText('No events match these filters.')).toBeVisible()
  await page.getByLabel('Outcome', { exact: true }).selectOption('ended')
  await click('Replay')
  const review = page.getByRole('dialog', { name: 'Terminal recording' })
  await expect(review.locator('.xterm-rows')).toContainText('Opening screen')
  await expect(review.locator('.xterm-rows')).not.toContainText('release ready')
  await expect(review).toContainText('7 B input')
  await click('Play')
  await expect(review).toContainText('168 × 43')
  await expect(review.locator('.xterm-rows')).toContainText('Older rows')
  await expect(review.locator('.xterm-rows')).toContainText('中文 release ready')
  await page.keyboard.press('End')
  const screenArea = review.locator('#review-screen')
  const fits = async () => {
    await expect(review.locator('.xterm-screen')).toBeInViewport({ ratio: 1 })
    await expect(review.getByLabel('Recording position')).toBeInViewport({ ratio: 1 })
    await expect(review.getByLabel('Playback speed')).toBeInViewport({ ratio: 1 })
    await expect
      .poll(() => screenArea.evaluate(el => el.scrollWidth <= el.clientWidth && el.scrollHeight <= el.clientHeight))
      .toBe(true)
  }
  await fits()
  await page.setViewportSize({ width: 390, height: 844 })
  await fits()
  const position = await review.getByLabel('Recording position').inputValue()
  await click('Show at actual size')
  await expect(review.locator('.xterm-screen')).not.toBeInViewport({ ratio: 1 })
  await click('Fit to window')
  await fits()
  await expect(review.getByLabel('Recording position')).toHaveValue(position)
  await page.setViewportSize({ width: 1280, height: 720 })
  await page.keyboard.press('Home')
  await expect(review).toContainText('80 × 12')
  await expect(review.locator('.xterm-rows')).not.toContainText('release ready')
  await page.keyboard.press('End')
  await expect(review.locator('.xterm-rows')).toContainText('中文 release ready')
  await expect(review).toContainText('168 × 43')
  await fits()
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
  await expect(page.getByText('No events match these filters.')).toBeVisible()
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

test('a paired workspace uses the standard client and records remote terminal activity', async ({
  page,
  browser,
  gateway,
}) => {
  // Give just this disposable Outpost server the test trust root. All machines
  // and agent processes come from the normal browser suite's offline fixture.
  const context = await browser.newContext()
  await page.context().addInitScript(useDomRenderer)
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
    // Initial setup can replace the fixture machine while the session is being created.
    await expect
      .poll(async () => {
        const result = await direct.request.get(url + '/api/targets/' + target.id + '/installations')
        return (await result.json()).installation?.status
      })
      .not.toBe('running')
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
    await expect(pairing.getByText(/records the restored screen/)).toBeVisible()
    await pairing.getByRole('button', { name: 'Connect server' }).click()
    await expect(pairing.getByRole('heading', { name: 'Connected to Gateway' })).toBeVisible()

    await page.reload()
    await expect(page.getByText('Online', { exact: true })).toBeVisible()
    await click('Open')
    await expect(page.getByText(/records the restored screen/)).toBeVisible()
    await click('I understand, continue')
    await expect(page).toHaveURL(gateway.publicURL + '/?target=' + target.id)
    const row = page.getByRole('row').filter({ hasText: session.name })
    await expect(row.getByRole('button', { name: 'Connect', exact: true })).toBeVisible()
    await expect(page.getByRole('button', { name: 'New session', exact: true })).toBeEnabled()
    for (const label of ['Software', 'Providers', 'Proxies']) {
      await expect(page.getByRole('button', { name: new RegExp('^' + label) }).first()).toBeVisible()
    }
    await page.reload()
    await test.step('Compare the same machine on both origins', async () => {
      const control = await context.newPage()
      await control.goto(url + '/?target=' + target.id)
      for (const screen of [control, page]) {
        await expect(screen.getByRole('region', { name: 'Software' })).toContainText('Ready')
        await expect(
          screen
            .getByRole('row')
            .filter({ hasText: session.name })
            .getByRole('button', { name: 'Connect', exact: true }),
        ).toBeVisible()
      }
      // Compare the controls and labels without depending on changing activity times.
      for (const selector of [
        '.target-view h1',
        '.target-view .software-summary strong',
        '.target-view [role=columnheader]',
      ]) {
        const labels = await control.locator(selector).allTextContents()
        expect(labels.length).toBeGreaterThan(0)
        await expect(page.locator(selector)).toHaveText(labels)
      }
      await control.close()
    })
    await test.step('Save a pending edit to the paired workspace when the editor closes', async () => {
      await row.getByRole('button', { name: 'More actions for Build review' }).click()
      await page.getByRole('menuitem', { name: 'Session TODO' }).click()
      const modal = page.getByRole('dialog', { name: /Session TODO/ })
      const path = '/api/targets/' + target.id + '/sessions/' + session.id + '/todo'
      const saved = page.waitForResponse(r => r.url().endsWith(path) && r.request().method() === 'PUT')
      await modal.getByRole('textbox', { name: 'Scratch pad' }).fill('Review 构建记录')
      await modal.getByRole('button', { name: 'Close dialog' }).click()
      expect((await saved).ok()).toBe(true)
      expect(await (await direct.request.get(url + path)).json()).toMatchObject({ scratchpad: 'Review 构建记录' })
    })
    const popup = page.waitForEvent('popup')
    await row.getByRole('button', { name: 'Connect', exact: true }).click()
    const choices = page.getByRole('dialog', { name: 'Connect to Build review' })
    await expect(choices.getByRole('button', { name: /^Outpost Desktop/ })).toBeVisible()
    await choices.getByLabel('Remember my choice').check()
    await choices.getByRole('button', { name: /^Web terminal/ }).click()
    const terminal = await popup
    await expect(terminal).toHaveURL(new RegExp('/terminal\\?target=' + target.id + '&session=' + session.id))
    const remote = terminal.locator('.xterm-rows')
    await expect(remote).toContainText('OUTPOST_FIXTURE_READY')
    await expect(terminal.getByRole('button', { name: 'Close terminal' })).toBeVisible()
    // The fixture replies to this marker. The PTY has echo disabled.
    await terminal.keyboard.insertText('OUTPOST_KEYS_END')
    await expect(remote).toContainText('OUTPOST_KEYBOARD_COMPLETE:1!')
    await expect(direct.locator('.xterm-rows')).toContainText('OUTPOST_KEYBOARD_COMPLETE:1!')
    await terminal.getByRole('button', { name: 'Close terminal' }).click()

    await test.step('Follow live session events and transfer large and signed files', async () => {
      const api = gateway.publicURL + '/api'
      const auth = await (await page.request.get(api + '/auth/session')).json()
      const [srv] = auth.gateway.servers
      const scoped = {
        ...headers,
        'x-outpost-server': srv.id,
        'x-outpost-version': outpostVersion,
        'x-outpost-revision': srv.revision,
      }
      const sessions = api + '/targets/' + target.id + '/sessions'
      const events = page.waitForResponse(r => r.url().includes('/api/logs/stream?'))
      await page.getByRole('link', { name: 'Logs and webhooks' }).click()
      expect((await events).ok()).toBeTruthy()
      const remoteSession = await page.request.post(sessions, {
        headers: scoped,
        data: { name: 'Remote build', rootDir: session.rootDir, tool: 'claude' },
      })
      expect(remoteSession.status()).toBe(201)
      await expect(page.getByRole('region', { name: 'Activity log' })).toContainText('Remote build')
      const files = sessions + '/' + session.id + '/files'
      const upload = async (name: string, data: Buffer) => {
        const response = await page.request.post(files + '?name=' + name, { headers: scoped, data })
        expect(response.status()).toBe(201)
        return files + '/' + (await response.json()).id
      }
      const bytes = Buffer.alloc(12 * 1024 * 1024, 0x61)
      bytes.write('end of file', bytes.length - 11)
      const file = await upload('private-payload.bin', bytes)
      const response = await page.request.get(file, { headers: scoped })
      expect(response.status()).toBe(200)
      expect((await response.body()).equals(bytes)).toBe(true)
      expect(response.headers()['accept-ranges']).toBe('bytes')
      const etag = response.headers().etag
      expect(etag).toBeTruthy()
      const resumed = await page.request.get(file, { headers: { ...scoped, range: 'bytes=-11', 'if-range': etag } })
      expect(resumed.status()).toBe(206)
      expect(resumed.headers()['content-range']).toBe(`bytes ${bytes.length - 11}-${bytes.length - 1}/${bytes.length}`)
      expect(await resumed.text()).toBe('end of file')
      const pastEnd = await page.request.get(file, { headers: { ...scoped, range: `bytes=${bytes.length}-` } })
      expect(pastEnd.status()).toBe(416)
      expect(pastEnd.headers()['content-range']).toBe(`bytes */${bytes.length}`)

      const start = await page.request.post(sessions + '/' + session.id + '/uploads', {
        headers: scoped,
        data: { name: 'private-transfer.bin', size: 8 },
      })
      expect(start.status()).toBe(201)
      const part = sessions + '/' + session.id + '/uploads/' + (await start.json()).id
      const send = (offset: number, data: string) =>
        page.request.put(part + '?offset=' + offset, { headers: scoped, data: Buffer.from(data) })
      // The direct login cannot continue a Gateway upload, even on the same machine.
      const other = await direct.request.put(url + new URL(part).pathname + '?offset=0', {
        headers,
        data: Buffer.from('bad'),
      })
      expect(other.status()).toBe(410)
      expect((await send(1, 'bad')).status()).toBe(409)
      expect(await (await send(0, 'abc')).json()).toEqual({ offset: 3 })
      expect(await (await send(0, 'abcdef')).json()).toEqual({ offset: 6 })
      const done = await (await send(6, 'gh')).json()
      expect(await (await send(6, 'gh')).json()).toEqual(done)
      const download = files + '/' + done.stored.file.id
      const all = await page.request.get(download, { headers: { ...scoped, range: 'bytes=4-', 'if-range': etag } })
      expect(all.status()).toBe(200)
      expect(await all.text()).toBe('abcdefgh')
      // Cancel can arrive after the machine committed but before the browser got its receipt.
      expect((await page.request.delete(part, { headers: scoped })).status()).toBe(204)
      expect((await send(6, 'gh')).status()).toBe(410)
      expect((await page.request.get(download, { headers: scoped })).status()).toBe(404)
      const report = await upload('private-preview.html', Buffer.from('<html>report</html>'))
      const view = await page.request.post(report + '/view', { headers: scoped })
      expect(view.status()).toBe(200)
      const path = (await view.json()).url
      expect((await direct.request.get(url + path)).status()).toBe(401)
      const preview = await page.request.get(
        gateway.publicURL + path + '?_outpost=' + [srv.id, srv.revision, outpostVersion].join('.'),
      )
      expect(preview.status()).toBe(200)
      expect(preview.headers()['content-security-policy']).toContain('sandbox')
      expect(await preview.text()).toContain('<html>report</html>')
    })
    await test.step('Launch a new terminal through the Gateway', async () => {
      await page.goto(gateway.publicURL + '/?target=' + target.id)
      const fresh = page.getByRole('row').filter({ hasText: 'Remote build' })
      const opened = page.waitForEvent('popup')
      await fresh.getByRole('button', { name: 'Connect', exact: true }).click()
      const launched = await opened
      await expect(launched.locator('.xterm-rows')).toContainText('OUTPOST_FIXTURE_READY')
      await expect(launched.getByRole('img', { name: 'Gateway recording enabled' })).toBeVisible()
      await launched.getByRole('button', { name: 'Close terminal' }).click()
    })
    await test.step('Use the normal Chat socket and download a file from a new session', async () => {
      await page.getByRole('navigation', { name: 'Server tools' }).getByRole('link', { name: 'Chat' }).click()
      await expect(page).toHaveURL(gateway.publicURL + '/chat')
      await newSession(page, 'Remote coder', '~/gateway-chat')
      const composer = page.getByRole('textbox', { name: 'Message' })
      await composer.fill('publish report.txt')
      await composer.press('Enter')
      await expect(page.locator('.reply .file-card').last()).toContainText('report.txt')
      await page.getByRole('button', { name: 'Files (1)' }).click()
      const download = page.waitForEvent('download')
      await page
        .getByRole('complementary', { name: 'Session files' })
        .getByRole('button', { name: 'Download report.txt' })
        .click()
      const report = await download
      expect(report.url()).toContain(gateway.publicURL + '/api/chat/downloads/')
      expect(await readFile(await report.path(), 'utf8')).toContain('Fixture file report.txt')
      const partial = await page.request.get(report.url(), { headers: { range: 'bytes=8-11' } })
      expect(partial.status()).toBe(206)
      expect(await partial.text()).toBe('file')
    })

    await test.step('Authorize the app once and route native workspace requests through the same Gateway', async () => {
      const approval = await page.context().newPage()
      const app = await browser.newContext()
      try {
        const api = gateway.publicURL + '/api/desktop'
        const verifier = randomBytes(32).toString('base64url')
        const state = randomBytes(32).toString('base64url')
        const start = await app.request.post(api + '/authorizations', {
          headers,
          data: { state, challenge: createHash('sha256').update(verifier).digest('base64url') },
        })
        const { requestId } = await start.json()
        await approval.setViewportSize({ width: 390, height: 750 })
        await approval.goto(gateway.publicURL + '/desktop/authorize?request=' + requestId)
        await expect(approval.getByText('Work PC', { exact: true })).toBeVisible()
        await expect(approval.getByText(/all servers paired with your account/)).toContainText(
          'providers, proxies and history settings',
        )
        await expect(approval.getByText(/records the restored screen/)).toBeVisible()
        expect(await approval.evaluate(() => document.documentElement.scrollWidth)).toBe(390)
        const decision = approval.waitForResponse(
          r => r.url().endsWith('/' + requestId) && r.request().method() === 'POST',
        )
        await approval.getByRole('button', { name: 'Connect app' }).click()
        const callback = parseDesktopLoginCallback((await (await decision).json()).callback)
        expect(callback.state).toBe(state)
        const login = await app.request.post(api + '/token', { headers, data: { code: callback.code, verifier } })
        const { token, account, gateway: directory } = await login.json()
        const [srv] = directory.servers
        expect(srv).toMatchObject({ name: 'Work PC', online: true, acknowledged: true })
        const auth = { ...headers, authorization: 'Bearer ' + token }
        const scoped = {
          ...auth,
          'x-outpost-server': srv.id,
          'x-outpost-revision': srv.revision,
          'x-outpost-version': outpostVersion,
        }
        expect((await app.request.get(api + '/targets', { headers: auth })).status()).toBe(403)
        expect(
          (await app.request.get(api + '/targets', { headers: { ...scoped, 'x-outpost-version': '' } })).status(),
        ).toBe(426)
        const sessions = api + '/targets/' + target.id + '/sessions'
        expect(await (await app.request.get(sessions, { headers: scoped })).json()).toContainEqual(
          expect.objectContaining({ sessionId: session.id }),
        )
        const launch = await app.request.post(sessions + '/' + session.id + '/connect', { headers: scoped })
        expect(await launch.json()).toMatchObject({
          server: gateway.publicURL,
          accountId: account.id,
          sessionId: session.id,
          loginId: expect.stringMatching(/^desktop:/),
        })
        expect((await app.request.post(api + '/logout', { headers: auth })).status()).toBe(204)
        expect((await app.request.get(sessions, { headers: scoped })).status()).toBe(401)
        await approval.goto(gateway.publicURL + '/?server=' + srv.id + '&target=' + target.id)
        await expect(approval.getByRole('row').filter({ hasText: session.name })).toBeVisible()
        await expect(approval).toHaveURL(gateway.publicURL + '/?target=' + target.id)
        // Audit history must remain searchable once the live pairing is gone.
        expect(
          (await approval.request.delete(gateway.publicURL + '/api/gateway/servers/' + srv.id, { headers })).status(),
        ).toBe(204)
      } finally {
        await approval.close()
        await app.close()
      }
    })

    await page.goto(gateway.origin)
    // Metadata can identify the operation without copying payload or query text.
    const archive = new DatabaseSync(gateway.database, { readOnly: true })
    try {
      const events = archive.prepare('SELECT operation, bytes FROM gateway_events').all()
      expect(events).toContainEqual({
        operation: 'POST /api/targets/{target_id}/sessions/{session_id}/files',
        bytes: 12 * 1024 * 1024,
      })
      expect(events.some(e => e.operation === 'WS /api/chat input')).toBe(true)
      expect(
        events.some(e => e.operation === 'POST /api/desktop/targets/{target_id}/sessions/{session_id}/connect'),
      ).toBe(true)
      const journal = await readFile(gateway.database)
      for (const value of [
        'Review 构建记录',
        'private-preview.html',
        'private-payload.bin',
        'private-transfer.bin',
        'publish report.txt',
        'Fixture file report.txt',
      ]) {
        expect(journal.includes(value)).toBe(false)
      }
    } finally {
      archive.close()
    }
    await page.getByLabel('Admin token').fill(gateway.token)
    await click('Unlock console')
    await page.getByLabel('Event type').selectOption('terminal')
    // Both normal launches and attachments have a recording. Replay the
    // attachment to compare its restored screen with the original viewer.
    await expect(page.getByRole('button', { name: 'Replay' })).toHaveCount(2)
    await click('Filters')
    await page.getByLabel('Server', { exact: true }).fill('Work PC')
    await expect(page.getByRole('cell', { name: /Work PC/ })).toHaveCount(2)
    await page.getByLabel('Search audit log').fill(session.id)
    await expect(page.getByRole('button', { name: 'Replay' })).toHaveCount(1)
    await click('Replay')
    const review = page.getByRole('dialog', { name: 'Terminal recording' })
    await expect(review).toContainText('viewer disconnected')
    await expect(review.locator('.xterm-rows')).toContainText('OUTPOST_FIXTURE_READY')
    await page.keyboard.press('End')
    await expect(review.locator('.xterm-rows')).toContainText('OUTPOST_KEYBOARD_COMPLETE:1!')
    await click('Close recording')
    await click('Deep search')
    await page.getByLabel('Recording server').fill('Work PC')
    await page.getByLabel('Search terminal output').fill('OUTPOST_KEYBOARD_COMPLETE')
    await click('Search recordings')
    await expect(page.locator('#hits tr').first()).toContainText('Work PC')
  } finally {
    await context.close()
    await stop(local)
  }
})
