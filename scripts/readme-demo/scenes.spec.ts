import { userInfo } from 'node:os'
import type { Page } from '@playwright/test'
import { test, expect } from '../../tests/browser/fixtures'
import { record } from './record'

const headers = { 'x-outpost-request': '1' }
const project = '~/projects/atlas'
const sessionName = 'Release notes'
const machine = 'Workstation'

// The fixture machines run as whoever records the demos, in temporary homes.
// Show a neutral account and home instead. Requests and machine operations
// still use the real disposable directories.
const fixtureHome = /\/(?:[^/"\s]+\/)*outpost-browser-[^/"\s]+\/home with 'quotes/g
const neutral = (text: string) =>
  text
    .replace(fixtureHome, '/home/dev')
    .replaceAll(`"username":${JSON.stringify(userInfo().username)}`, '"username":"dev"')

test.beforeEach(async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('outpost.onboarding.dismissed', '1'))
  await page.route('**/api/**', async route => {
    const response = await route.fetch()
    if (!(response.headers()['content-type'] ?? '').includes('application/json')) return route.fulfill({ response })
    await route.fulfill({ response, body: neutral(await response.text()) })
  })
  // Chat receives its sessions over a WebSocket.
  await page.routeWebSocket(/\/api\/chat/, socket => {
    const server = socket.connectToServer()
    socket.onMessage(message => server.send(message))
    server.onMessage(message => socket.send(typeof message === 'string' ? neutral(message) : message))
  })
})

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
