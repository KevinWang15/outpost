import { expect, test } from '@playwright/test'
import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join, resolve } from 'node:path'
import { DatabaseSync } from 'node:sqlite'

// Exercise the standalone console embedded in the real Rust binary. The public
// Vite app and its login cookies have no role in admin authentication.
test.use({ trace: 'off' })
test('Gateway admin reviews the journal and saves policy without changing live access', async ({ page }) => {
  test.setTimeout(120_000)
  const dir = await mkdtemp(join(tmpdir(), 'outpost-admin-'))
  const config = join(dir, 'gateway.json')
  const database = join(dir, 'audit.sqlite')
  const certificate = join(dir, 'gateway.crt')
  const privateKey = join(dir, 'gateway.key')
  const bin = process.env.OUTPOST_SERVER_BIN ?? resolve('target/debug/outpost-server')
  const notice = 'IT reviews remote access and keeps these records for 30 days.'
  const settings = {
    tls: { certificate, privateKey },
    tunnelListen: '127.0.0.1:0',
    adminListen: '127.0.0.1:0',
    minimumVersion: 'none',
    audit: { mode: 'required', database, notice },
  }
  const readConfig = async () => JSON.parse(await readFile(config, 'utf8'))
  const errors: string[] = []
  page.on('pageerror', err => errors.push(err.message))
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
    const proc = spawn(bin, ['--mode', 'gateway', '--port', '0', '--data-dir', dir], {
      env: {
        PATH: process.env.PATH,
        HOME: dir,
        OUTPOST_GATEWAY_CONFIG: config,
        PUBLIC_APP_URL: 'http://127.0.0.1:3000',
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
        .prepare(
          "UPDATE gateway_events SET id=?,operation='/api/gateway/terminal',status=NULL,results=NULL WHERE seq=1",
        )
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
      expect(errors).toEqual([])
    } finally {
      if (proc.exitCode === null && proc.signalCode === null) {
        const exit = once(proc, 'exit')
        proc.kill()
        await exit
      }
    }
  } finally {
    await rm(dir, { recursive: true, force: true })
  }
})
