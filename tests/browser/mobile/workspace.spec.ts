import { readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { test, expect, viewport, fitsScreen } from './helpers'
import type { Session, Target, TargetInput } from '../../../shared/model'

test('app approval starts near the top and keeps both choices in reach on phones', async ({ page }) => {
  const request = 'r'.repeat(43)
  await page.route('**/api/desktop/authorizations/' + request, route => route.fulfill({ json: { accountId: null } }))
  await page.setViewportSize({ width: 390, height: 795 })
  await page.goto('/desktop/authorize?request=' + request)
  const connect = page.getByRole('button', { name: 'Connect app' })
  const cancel = page.getByRole('button', { name: 'Cancel' })
  await expect(connect).toBeEnabled()
  const logo = (await page.getByRole('img', { name: 'Outpost' }).boundingBox())!
  expect(logo.y).toBeLessThan(64)

  for (const size of [
    { width: 320, height: 568 },
    { width: 812, height: 375 },
  ]) {
    await page.setViewportSize(size)
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(size.width)
    for (const button of [cancel, connect]) {
      await expect(button).toBeInViewport({ ratio: 1 })
      expect((await button.boundingBox())!.height).toBeGreaterThanOrEqual(44)
    }
  }
})

test('Gateway sign-in fits a small phone and stays usable on a short screen', async ({ page }) => {
  const gateway = { servers: [], notice: null, signupOpen: false, recovery: false }
  await page.route('**/api/auth/session', route => route.fulfill({ json: { mode: 'hosted', user: null, gateway } }))
  await page.setViewportSize({ width: 364, height: 692 })
  await page.goto('/login')

  const title = page.getByRole('heading', { name: 'Sign in to Outpost Gateway' })
  const email = page.getByRole('textbox', { name: 'Email' })
  const password = page.getByLabel('Password', { exact: true })
  const reveal = page.getByRole('button', { name: 'Show password' })
  const submit = page.getByRole('button', { name: 'Sign in', exact: true })
  await expect(title).toBeVisible()
  await expect(email).not.toBeFocused()
  const logo = (await page.getByRole('link', { name: 'Outpost Gateway' }).boundingBox())!
  const heading = (await title.boundingBox())!
  expect(heading.y - logo.y - logo.height).toBeLessThan(logo.height)

  await page.setViewportSize({ width: 320, height: 568 })
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320)
  for (const control of [email, password, reveal, submit]) {
    await expect(control).toBeInViewport({ ratio: 1 })
    expect((await control.boundingBox())!.height).toBeGreaterThanOrEqual(44)
  }

  await email.tap()
  await expect(email).toBeFocused()
  await page.setViewportSize({ width: 320, height: 300 })
  await password.tap()
  await expect(password).toBeFocused()
  await reveal.tap()
  await expect(password).toHaveAttribute('type', 'text')
  await submit.scrollIntoViewIfNeeded()
  await expect(submit).toBeInViewport({ ratio: 1 })

  await page.emulateMedia({ colorScheme: 'dark' })
  await page.setViewportSize({ width: 932, height: 430 })
  await expect(page.locator('html')).toHaveCSS('color-scheme', 'dark')
  await expect(submit).toBeInViewport({ ratio: 1 })
})

test('long machine and session lists stay within the viewport and Connect remains tappable', async ({ page }, info) => {
  const headers = { 'x-outpost-request': '1' }
  let target!: Target
  for (let index = 0; index < 10; index++) {
    const response = await page.request.post('/api/targets', {
      headers,
      data: {
        kind: index === 9 ? 'local' : 'outbound',
        name: `Layout ${info.project.name} machine ${index}`,
      } satisfies TargetInput,
    })
    expect(response.status()).toBe(201)
    target = await response.json()
  }
  for (let index = 0; index < 6; index++) {
    const response = await page.request.post(`/api/targets/${target.id}/sessions`, {
      headers,
      data: {
        name: `Layout ${info.project.name} session ${index}`,
        rootDir: `~/layout-${info.project.name}-${index}`,
        tool: 'claude',
        createDirectory: true,
      },
    })
    expect(response.status()).toBe(201)
  }
  await page.goto('/')
  const navigation = page.getByRole('navigation', { name: 'Machines' })
  const selected = navigation.getByRole('button', { name: new RegExp(target.name) })
  await selected.tap()
  await expect(page.getByRole('heading', { name: target.name, exact: true })).toBeVisible()
  const session = `Layout ${info.project.name} session 5`
  for (const width of [320, 390, 768]) {
    await page.setViewportSize({ width, height: 780 })
    await expect
      .poll(() => page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth))
      .toBeLessThanOrEqual(1)
    await expect
      .poll(() => navigation.evaluate(element => element.scrollWidth - element.clientWidth))
      .toBeGreaterThan(0)
    await page.getByRole('row').filter({ hasText: session }).getByRole('button', { name: 'Connect', exact: true }).tap()
    const dialog = page.getByRole('dialog', { name: `Connect to ${session}`, exact: true })
    await expect(dialog).toBeVisible()
    await dialog.getByRole('button', { name: 'Close dialog', exact: true }).tap()
    expect(await page.evaluate(() => scrollX)).toBe(0)
  }
})

test('create and connect on a phone, send to the real process, resize, and resume without restarting', async ({
  page,
}, info) => {
  const suffix = info.project.name
  await page.goto('/')
  await page.getByRole('button', { name: 'Add a machine', exact: true }).first().tap()
  const add = page.getByRole('dialog', { name: 'Add a machine' })
  await add.getByRole('tab', { name: 'Add local machine' }).tap()
  await add.getByRole('button', { name: 'Add local machine' }).tap()
  await expect(page.getByRole('heading', { name: 'This computer', level: 1 })).toBeVisible()
  await page.getByRole('button', { name: 'Actions for This computer' }).tap()
  await page.getByRole('menuitem', { name: 'Edit machine' }).tap()
  const edit = page.getByRole('dialog', { name: 'Edit This computer' })
  await edit.getByLabel('Name', { exact: true }).fill(`Mobile ${suffix}`)
  await edit.getByRole('button', { name: 'Save', exact: true }).tap()
  await expect(edit).toBeHidden()
  await expect(page.getByRole('heading', { name: `Mobile ${suffix}`, level: 1 })).toBeVisible()
  await page.getByRole('button', { name: 'New session', exact: true }).first().tap()
  const create = page.getByRole('dialog', { name: 'New session', exact: true })
  await create.getByLabel('Name', { exact: true }).fill(`Mobile coding ${suffix}`)
  await create.getByRole('combobox', { name: 'Project directory' }).fill(`~/mobile-${suffix}`)
  const created = page.waitForResponse(
    response =>
      response.url().endsWith('/sessions') && response.request().method() === 'POST' && response.status() === 201,
  )
  await create.getByRole('button', { name: 'Create session', exact: true }).tap()
  await page
    .getByRole('dialog', { name: 'Create the directory?' })
    .getByRole('button', { name: 'Create directory' })
    .tap()
  const session: Session = await (await created).json()
  await writeFile(join(session.rootDir, 'capture-input'), '')
  const row = page.getByRole('row').filter({ hasText: `Mobile coding ${suffix}` })
  await expect(row).toBeVisible()
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth),
  ).toBeLessThanOrEqual(1)
  await page.screenshot({ path: info.outputPath('session-list.png'), fullPage: true })
  await row.getByRole('button', { name: 'Connect', exact: true }).tap()
  const connect = page.getByRole('dialog', { name: `Connect to Mobile coding ${suffix}` })
  await connect.getByLabel('Remember my choice').check()
  const popup = page.waitForEvent('popup')
  await connect.getByRole('button', { name: /Web terminal/ }).tap()
  const terminal = await popup
  await expect(terminal.locator('.xterm-rows')).toContainText('OUTPOST_FIXTURE_READY')
  expect(await terminal.evaluate(() => window.opener)).toBeNull()
  expect(new URL(terminal.url()).searchParams.has('token')).toBe(false)
  const field = terminal.getByLabel('Message to the session')
  const screen = terminal.locator('.xterm-screen')
  const imageGeometry = await screen.boundingBox()
  const message = 'Mobile real input 你好 📱\nSecond line'
  await field.fill(message)
  await terminal.getByRole('button', { name: 'Send', exact: true }).tap()
  await expect(field).toHaveValue('')
  const input = () => readFile(join(session.rootDir, 'input.bin'), 'utf8').catch(() => '')
  await expect.poll(input).toContain(message.replace('\n', '\r'))
  expect((await input()).split(message.replace('\n', '\r'))).toHaveLength(2)
  // The multiline composer temporarily takes a row from the terminal. Wait for its empty layout.
  await expect.poll(() => screen.boundingBox()).toEqual(imageGeometry)
  await terminal.locator('input[type=file]').setInputFiles({
    name: 'mobile-image.png',
    mimeType: 'image/png',
    buffer: await readFile('public/outpost-256.png'),
  })
  await expect(terminal.getByRole('status').filter({ hasText: 'Image attached' })).toBeVisible()
  await expect
    .poll(() => readFile(join(session.rootDir, 'clipboard.png')).catch(() => null))
    .toEqual(await readFile('public/outpost-256.png'))
  expect(await screen.boundingBox()).toEqual(imageGeometry)
  expect((await input()).endsWith('\x16')).toBe(true)
  const starts = await readFile(join(session.rootDir, 'starts.log'), 'utf8')
  const sizes = await readFile(join(session.rootDir, 'sizes.log'), 'utf8')
  await viewport(terminal, { height: 350, offsetTop: 15 })
  await expect.poll(() => readFile(join(session.rootDir, 'sizes.log'), 'utf8')).not.toBe(sizes)
  await fitsScreen(terminal)
  await field.fill('Unsent draft')
  await terminal.evaluate(() => {
    window.dispatchEvent(new Event('online'))
    window.dispatchEvent(new Event('pageshow'))
  })
  await expect(terminal.getByRole('status', { name: 'Connected', exact: true })).toBeVisible()
  await expect(field).toHaveValue('Unsent draft')
  await terminal.reload()
  await expect(terminal.locator('.xterm-rows')).toContainText('OUTPOST_FIXTURE_READY')
  expect(await readFile(join(session.rootDir, 'starts.log'), 'utf8')).toBe(starts)
  await terminal.close()
  const second = page.waitForEvent('popup')
  await row.getByRole('button', { name: 'Connect', exact: true }).tap()
  const remembered = await second
  await expect(remembered.locator('.xterm-rows')).toContainText('OUTPOST_FIXTURE_READY')
  await expect(page.getByRole('dialog', { name: /Connect to/ })).toBeHidden()
  await remembered.close()
  await page.getByRole('button', { name: 'Connection preferences', exact: true }).tap()
  const preferences = page.getByRole('dialog', { name: 'Connection preferences', exact: true })
  await preferences.getByRole('combobox').selectOption('')
  await preferences.getByRole('button', { name: 'Save', exact: true }).tap()
  await row.getByRole('button', { name: 'Connect', exact: true }).tap()
  await expect(page.getByRole('dialog', { name: /Connect to/ })).toBeVisible()
})

test('Home Screen mode connects in its own window and closing returns to the workspace', async ({
  page,
  context,
}, info) => {
  const name = `Standalone session ${info.project.name}`
  await page.addInitScript(() => Object.defineProperty(navigator, 'standalone', { value: true }))
  const headers = { 'x-outpost-request': '1' }
  const targetResponse = await page.request.post('/api/targets', {
    headers,
    data: { kind: 'local', name: `Standalone ${info.project.name}` },
  })
  expect(targetResponse.status()).toBe(201)
  const target: Target = await targetResponse.json()
  const sessionResponse = await page.request.post(`/api/targets/${target.id}/sessions`, {
    headers,
    data: { name, rootDir: `~/standalone-${info.project.name}`, tool: 'claude', createDirectory: true },
  })
  expect(sessionResponse.status()).toBe(201)
  await page.goto('/')
  const machines = page.getByRole('navigation', { name: 'Machines' })
  const machine = machines.getByRole('button', { name: new RegExp(target.name) })
  await machine.tap()
  const row = page.getByRole('row').filter({ hasText: name })
  await row.getByRole('button', { name: 'Connect', exact: true }).tap()
  await page.getByRole('button', { name: /Web terminal/ }).tap()
  await expect(page).toHaveURL(/\/terminal\?target=/)
  await expect(page.locator('.xterm-rows')).toContainText('OUTPOST_FIXTURE_READY')
  expect(context.pages()).toHaveLength(1)
  await page.getByRole('button', { name: 'Close terminal', exact: true }).tap()
  await expect(page).toHaveURL(`/?target=${target.id}`)
  await expect(machines).toBeVisible()
  await machine.tap()
  await expect(page.getByRole('row').filter({ hasText: name })).toContainText('Native CLI')
  const manifest = await page.request.get('/outpost.webmanifest')
  expect(manifest.ok()).toBe(true)
  const data = await manifest.json()
  expect(data).toMatchObject({ start_url: '/', scope: '/', display: 'standalone' })
  for (const icon of data.icons) expect((await page.request.get(icon.src)).ok()).toBe(true)
})
