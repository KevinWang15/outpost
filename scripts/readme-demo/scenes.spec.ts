import { createServer, type Server } from 'node:net'
import { userInfo } from 'node:os'
import { devices, type Page, type WebSocketRoute } from '@playwright/test'
import { test, expect } from '../../tests/browser/fixtures'
import { restoreEmptyTerminal } from '../../tests/browser/terminal-fixture'
import { record } from './record'

const headers = { 'x-outpost-request': '1' }
const project = '~/projects/atlas'
const sessionName = 'Release notes'
const machine = 'Workstation'

// The fixture machines run as whoever records the demos, in temporary homes.
// Show a neutral account and home instead. Requests and machine operations
// still use the real disposable directories.
const fixtureHome = /\/(?:[^/"\s]+\/)*outpost-browser-[^/"\s]+\/(?:home with 'quotes|nodes\/[^/"\s]+)/g
const neutral = (text: string) =>
  text
    .replace(fixtureHome, '/home/dev')
    .replaceAll(`"username":${JSON.stringify(userInfo().username)}`, '"username":"dev"')

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('outpost.onboarding.dismissed', '1'))
  await page.route('**/api/**', async route => {
    const response = await route.fetch()
    if (!(response.headers()['content-type'] ?? '').includes('application/json')) return route.fulfill({ response })
    let body = neutral(await response.text())
    // Fresh disposable demo servers have an empty model cache and start downloading
    // tokenizer.json in the background; present the embedding model as already ready
    // so non-history demos stay focused on the feature being recorded.
    if (new URL(route.request().url()).pathname === '/api/history/status') {
      const parsed = JSON.parse(body) as { embedding?: Record<string, unknown> }
      if (parsed.embedding) {
        parsed.embedding = {
          ...parsed.embedding,
          state: 'ready',
          error: null,
          activeFile: null,
          downloadedBytes: null,
          totalBytes: null,
        }
        body = JSON.stringify(parsed)
      }
    }
    await route.fulfill({ response, body })
  })
  // Chat receives its sessions over a WebSocket.
  await page.routeWebSocket(/\/api\/chat/, socket => {
    const server = socket.connectToServer()
    socket.onMessage(message => server.send(message))
    server.onMessage(message => socket.send(typeof message === 'string' ? neutral(message) : message))
  })
})

// Background refreshes can still be in flight when a scene ends.
test.afterEach(async ({ page }) => page.unrouteAll({ behavior: 'ignoreErrors' }))

// Seed through the same API used by the web app. Each scene gets an empty,
// disposable workspace even when recorded in isolation.
async function workspace(page: Page, names: string[]) {
  const created = await page.request.post('/api/targets', { headers, data: { kind: 'local', name: machine } })
  expect(created.status()).toBe(201)
  const { id } = await created.json()
  await page.goto('/?target=' + id)
  await expect(page.getByRole('region', { name: 'Software' })).toContainText('Ready')
  for (const [index, name] of names.entries()) {
    const session = await page.request.post('/api/targets/' + id + '/sessions', {
      headers,
      data: { name, rootDir: project, tool: index === 0 ? 'claude' : 'codex', createDirectory: true },
    })
    await expect(session).toBeOK()
  }
  await page.reload()
  await expect(page.getByRole('button', { name: 'New session' }).first()).toBeEnabled()
}

test('local-machine', async ({ page }, info) => {
  await page.goto('/')
  const add = page.getByRole('button', { name: 'Add a machine', exact: true }).first()
  await expect(add).toBeVisible()
  await record(page, info, async click => {
    await click(add)
    const dialog = page.getByRole('dialog', { name: 'Add a machine' })
    await expect(dialog.getByRole('tab', { name: 'Add local machine' })).toHaveAttribute('aria-selected', 'true')
    await click(dialog.getByRole('button', { name: 'Add local machine' }))
    await expect(page.getByRole('heading', { name: 'This computer', exact: true })).toBeVisible()
    await expect(page.getByRole('region', { name: 'Software' })).toContainText('Ready')
  })
})

test('new-session', async ({ page }, info) => {
  await page.setViewportSize({ width: 1320, height: 740 })
  await workspace(page, ['API review'])
  await record(page, info, async click => {
    await click(page.getByRole('button', { name: 'New session' }).first())
    const dialog = page.getByRole('dialog', { name: 'New session' })
    await click(dialog.getByText('Codex', { exact: true }))
    const name = dialog.getByLabel('Name', { exact: true })
    await click(name)
    await name.fill('')
    await name.pressSequentially(sessionName, { delay: 45 })
    const dir = dialog.getByRole('combobox', { name: 'Project directory' })
    await click(dir)
    await dir.fill('')
    await dir.pressSequentially(project, { delay: 40 })
    await click(dialog.getByRole('button', { name: 'Create session' }))
    await expect(page.getByRole('row').filter({ hasText: sessionName })).toBeVisible()
  })
})

async function channelPicker(page: Page) {
  await workspace(page, ['Builder', 'Reviewer'])
  await page.goto('/chat')
  await expect(page.getByRole('button', { name: /Reviewer/ }).first()).toBeVisible()
  const button = page.getByRole('button', { name: 'New channel' })
  await expect(button).toBeVisible()
  return button
}
test('channel', async ({ page }, info) => {
  const add = await channelPicker(page)
  await record(page, info, async click => {
    await click(add)
    const dialog = page.getByRole('dialog', { name: 'New channel' })
    const name = dialog.getByLabel('Name')
    await click(name)
    await name.pressSequentially('release-room', { delay: 55 })
    await click(dialog.getByLabel(/^Builder/))
    await click(dialog.getByLabel(/^Reviewer/))
    await click(dialog.getByRole('button', { name: 'Create channel' }))
    await expect(page.getByRole('heading', { name: 'release-room', level: 1 })).toBeVisible()
    const message = page.getByRole('textbox', { name: 'Message' })
    await click(message)
    await message.pressSequentially('@rev', { delay: 90 })
    await click(page.getByRole('option', { name: /@reviewer/ }))
    await message.pressSequentially(' check the release notes', { delay: 40 })
  })
})

test('shared-files', async ({ page }, info) => {
  const add = await channelPicker(page)
  await add.click()
  const dialog = page.getByRole('dialog', { name: 'New channel' })
  await dialog.getByLabel('Name').fill('release-room')
  await dialog.getByLabel(/^Builder/).check()
  await dialog.getByLabel(/^Reviewer/).check()
  await dialog.getByRole('button', { name: 'Create channel' }).click()
  await expect(page.getByRole('heading', { name: 'release-room', level: 1 })).toBeVisible()
  const message = page.getByRole('textbox', { name: 'Message' })
  await page.locator('.chat-composer input[type=file]').setInputFiles({
    name: 'release-checklist.md',
    mimeType: 'text/markdown',
    buffer: Buffer.from(
      '# Release checklist\n\n## Before the release\n\n- Run the integration tests.\n- Review changes to the public API.\n- Try the upgrade on a clean machine.\n\n## After the release\n\nPublish the notes and share the download link.',
    ),
  })
  await message.fill('Here is the checklist for the release.')
  await record(page, info, async click => {
    await message.press('Enter')
    const post = page.locator('.channel-message').filter({ hasText: 'Here is the checklist for the release.' })
    await click(post.getByRole('button', { name: /View release-checklist\.md/ }))
    await expect(
      page.getByRole('dialog', { name: 'Session file viewer' }).getByRole('heading', { name: 'Release checklist' }),
    ).toBeVisible()
  })
})

test('activity', async ({ page }, info) => {
  await workspace(page, ['API review', 'Docs review'])
  await page.goto('/logs')
  const viewer = page.frameLocator('iframe.log-frame')
  await expect(viewer.getByText('Workstation was added', { exact: true }).first()).toBeVisible()
  await record(page, info, async click => {
    await click(page.getByRole('button', { name: /^Activity types:/ }))
    await click(page.getByRole('menuitemcheckbox', { name: 'Machines', exact: true }))
    await page.keyboard.press('Escape')
    await expect(viewer.getByText('Workstation was added', { exact: true }).first()).toBeVisible()
    await click(page.getByRole('textbox', { name: 'Search log messages' }))
    const search = page.getByRole('textbox', { name: 'Search log messages' })
    await search.pressSequentially(machine, { delay: 80 })
    await search.press('Enter')
    await expect(page).toHaveURL(/text=Workstation/)
  })
})

// A proxy on this computer, like a corporate proxy client at localhost:3128. It
// answers Outpost's test page itself, so recording needs no internet.
async function localProxy(): Promise<Server> {
  const proxy = createServer(client => {
    client.once('data', data => {
      const target = data.toString().split(' ')[1] ?? ''
      if (!target.startsWith('captive.apple.com:')) return client.end('HTTP/1.1 403 Forbidden\r\n\r\n')
      client.write('HTTP/1.1 200 Connection established\r\n\r\n')
      const body = '<HTML><HEAD><TITLE>Success</TITLE></HEAD><BODY>Success</BODY></HTML>'
      client.once('data', () => client.end(`HTTP/1.1 200 OK\r\nContent-Length: ${body.length}\r\n\r\n${body}`))
    })
  })
  await new Promise<void>((resolve, reject) => proxy.once('error', reject).listen(3128, '127.0.0.1', resolve))
  return proxy
}

test('proxy', async ({ page }, info) => {
  const proxy = await localProxy()
  try {
    await page.setViewportSize({ width: 1320, height: 740 })
    await workspace(page, ['API review'])
    const panel = page.getByRole('region', { name: 'Proxies' })
    await record(page, info, async (click, point) => {
      await click(panel.getByRole('button', { name: 'Add proxy' }))
      const dialog = page.getByRole('dialog', { name: 'Add a proxy' })
      const field = async (label: string, value: string) => {
        const input = dialog.getByLabel(label, { exact: true })
        await click(input)
        await input.fill('')
        await input.pressSequentially(value, { delay: 40 })
      }
      await field('Name', 'Office')
      await field('Host', 'localhost')
      await field('Port', '3128')
      await click(dialog.getByRole('button', { name: 'Add proxy' }))
      await expect(panel).toContainText('http://localhost:3128')
      await click(panel.getByRole('button', { name: 'Test' }))
      await expect(page.getByText(/Reached captive\.apple\.com through Office/)).toBeVisible()
      await page.waitForTimeout(900)
      await click(page.getByRole('button', { name: 'New session' }).first())
      const create = page.getByRole('dialog', { name: 'New session' })
      const name = create.getByLabel('Name', { exact: true })
      await click(name)
      await name.pressSequentially('Upgrade dependencies', { delay: 35 })
      // Choose from the list without opening it: a headless browser draws an
      // open list detached from its field.
      const choice = create.getByLabel('Proxy')
      await point(choice)
      await choice.selectOption({ label: 'Office' })
      await expect(create).toContainText('reaches the network through this proxy')
    })
  } finally {
    proxy.close()
  }
})

test('providers', async ({ page }, info) => {
  await page.setViewportSize({ width: 1320, height: 740 })
  await workspace(page, ['API review'])
  const panel = page.getByRole('region', { name: 'Providers' })
  await record(page, info, async (click, point) => {
    await click(panel.getByRole('button', { name: 'Add provider' }))
    const dialog = page.getByRole('dialog', { name: 'Add a provider' })
    const field = async (label: RegExp | string, value: string) => {
      const input = dialog.getByLabel(label, { exact: typeof label === 'string' })
      await click(input)
      await input.fill('')
      await input.pressSequentially(value, { delay: 35 })
    }
    await field('Name', 'Company Gateway')
    await field('Base URL', 'https://gateway.example.com/v1')
    await field('API token', 'sk-company-gateway-demo')
    await field(/^Default model/, 'claude-sonnet-4-6')
    await click(dialog.getByRole('button', { name: 'Add provider' }))
    await expect(panel).toContainText('https://gateway.example.com/v1')
    await expect(panel).toContainText('claude-sonnet-4-6')
    await page.waitForTimeout(900)
    await click(page.getByRole('button', { name: 'New session' }).first())
    const create = page.getByRole('dialog', { name: 'New session' })
    const name = create.getByLabel('Name', { exact: true })
    await click(name)
    await name.pressSequentially('Security audit', { delay: 35 })
    const choice = create.getByLabel('Provider')
    await point(choice)
    await choice.selectOption({ label: 'Company Gateway · Anthropic (Messages) · claude-sonnet-4-6' })
    await expect(create).toContainText('uses this 3rd-party provider with default model claude-sonnet-4-6')
  })
})

// The web terminal on a phone, attached to a running Claude Code session. Its
// output is scripted; the page, the key bar and the composer are the app's own.
test.describe(() => {
  const { defaultBrowserType: _, ...phone } = devices['Pixel 7']
  test.use({ ...phone, viewport: { width: 393, height: 740 }, deviceScaleFactor: 2 })
  test('phone', async ({ page }, info) => {
    let socket: WebSocketRoute | undefined
    const output = (text: string) => socket!.send(Buffer.from(text))
    const sent: string[] = []
    await page.route('**/api/targets/build-01/sessions/payments/connect', route =>
      route.fulfill({ json: { token: 'demo-ticket' } }),
    )
    await page.routeWebSocket(/\/api\/terminal\?/, ws => {
      socket = ws
      ws.onMessage(data => {
        if (Buffer.isBuffer(data)) return
        const message = JSON.parse(data)
        if (message.type === 'resize')
          ws.send(JSON.stringify({ type: 'geometry', cols: message.cols, rows: message.rows }))
        if (message.type === 'ping' || message.type === 'send')
          ws.send(JSON.stringify({ type: 'result', id: message.id, ok: true }))
        if (message.type === 'send') sent.push(message.data)
      })
      ws.send(
        JSON.stringify({
          type: 'hello',
          resume: 'demo-resume',
          session: { id: 'payments', name: 'Payments migration', tool: 'claude' },
          target: { id: 'build-01', name: 'build-01' },
        }),
      )
      restoreEmptyTerminal(ws)
    })
    await page.goto('/terminal?target=build-01&session=payments')
    await expect(page.getByRole('status', { name: 'Connected', exact: true })).toBeVisible()
    output(
      [
        '\x1b[?2004h\x1b[?25l',
        ' \x1b[1;38;5;209mClaude Code\x1b[0m \x1b[90m~/src/payments\x1b[0m',
        '',
        ' \x1b[1m> Move ledger writes to the new\x1b[0m',
        ' \x1b[1m  payments schema\x1b[0m',
        '',
        ' \x1b[32m●\x1b[0m \x1b[1mEdit\x1b[0m \x1b[36msrc/ledger/writer.ts\x1b[0m',
        ' \x1b[32m●\x1b[0m \x1b[1mBash\x1b[0m \x1b[90mmake test-migrations\x1b[0m',
        '   \x1b[32m✔\x1b[0m 14 migration tests pass',
        '',
        ' \x1b[37m●\x1b[0m Ledger writes now go to',
        '   \x1b[36mpayments.ledger_entries\x1b[0m.',
        '   Shall I push the branch and',
        '   open a pull request?',
        '',
        ' \x1b[38;5;209m>\x1b[0m \x1b[?25h',
      ].join('\r\n'),
    )
    const composer = page.getByRole('textbox', { name: 'Message to the session' })
    await expect(composer).toBeVisible()
    await record(page, info, async click => {
      await click(composer)
      await composer.pressSequentially('Yes, push it and open the PR', { delay: 55 })
      await click(page.getByRole('button', { name: 'Send', exact: true }))
      await expect.poll(() => sent.length).toBe(1)
      output(
        [
          'Yes, push it and open the PR',
          '',
          ' \x1b[32m●\x1b[0m \x1b[1mBash\x1b[0m \x1b[90mgit push -u origin\x1b[0m',
          '   \x1b[90mledger-schema\x1b[0m',
        ].join('\r\n') + '\r\n',
      )
      await page.waitForTimeout(900)
      output(
        [
          ' \x1b[32m●\x1b[0m \x1b[1mBash\x1b[0m \x1b[90mgh pr create --fill\x1b[0m',
          '',
          ' \x1b[37m●\x1b[0m Opened pull request \x1b[1m#482\x1b[0m:',
          '   \x1b[36mMove ledger writes to the\x1b[0m',
          '   \x1b[36mpayments schema\x1b[0m',
          '',
          ' \x1b[38;5;209m>\x1b[0m ',
        ].join('\r\n'),
      )
      await page.waitForTimeout(1200)
    })
  })
})
