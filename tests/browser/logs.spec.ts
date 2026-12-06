import { createServer, type IncomingHttpHeaders } from 'node:http'
import { expect, test } from './fixtures'
import { newSession } from './chat-fixture'

test('logs show what sessions did, filter by kind, and webhooks deliver it', async ({ page }) => {
  const received: { headers: IncomingHttpHeaders; body: { event: { kind: string; message: string } } }[] = []
  const receiver = createServer((request, response) => {
    let body = ''
    request.on('data', chunk => (body += chunk))
    request.on('end', () => {
      received.push({ headers: request.headers, body: JSON.parse(body) })
      response.end()
    })
  })
  await new Promise<void>(resolve => receiver.listen(0, '127.0.0.1', resolve))
  const url = `http://127.0.0.1:${(receiver.address() as { port: number }).port}/hook`

  const machine = await page.request.post('/api/targets', {
    headers: { 'x-outpost-request': '1' },
    data: { kind: 'local', name: 'Logs box' },
  })
  expect(machine.status()).toBe(201)
  await page.goto('/')
  await expect(page.getByRole('region', { name: 'Software' })).toContainText('Ready')
  await page.getByRole('link', { name: 'Logs and webhooks' }).click()
  await expect(page).toHaveURL(/\/logs$/)
  // A webhook for agent status, with a header the receiver can check.
  await page.getByRole('button', { name: 'New webhook' }).click()
  const create = page.getByRole('dialog', { name: 'New webhook' })
  await create.getByLabel('Name').fill('Receiver')
  await create.getByLabel('URL').fill(url)
  await create.getByRole('button', { name: 'Add header' }).click()
  await create.getByLabel('Header 1 name').fill('Authorization')
  await create.getByLabel('Header 1 value').fill('Bearer logs-test')
  await create.getByLabel('Agent status').check()
  await create.getByRole('button', { name: 'Create webhook' }).click()
  await expect(create).toBeHidden()

  await page.getByRole('navigation', { name: 'Workspace tools' }).getByRole('link', { name: 'Chat' }).click()
  await newSession(page, 'Logger', '~/logs-logger')
  const composer = page.getByRole('textbox', { name: 'Message' })
  await composer.fill('Check the build')
  await composer.press('Enter')
  await expect(page.locator('.reply .markdown').last()).toContainText('Fixture reply to: Check the build')

  // The viewer follows the newest entries; the quick views narrow them by kind.
  await page.goto('/logs')
  const viewer = page.frameLocator('iframe.log-frame')
  await expect(viewer.getByText('Logger finished its turn').last()).toBeVisible()
  await page.getByRole('button', { name: 'Machines' }).click()
  await expect(viewer.getByText('Logs box was added')).toBeVisible()
  await expect(viewer.getByText('Logger finished its turn')).toHaveCount(0)
  await page.getByRole('button', { name: 'Agent status' }).click()
  await expect(viewer.getByText('Logger finished its turn').last()).toBeVisible()
  await expect(viewer.getByText('Logs box was added')).toHaveCount(0)

  await expect.poll(() => received.some(item => item.body.event.message === 'Logger finished its turn')).toBe(true)
  expect(received.every(item => item.body.event.kind === 'agent')).toBe(true)
  expect(received[0].headers.authorization).toBe('Bearer logs-test')

  // The saved header is not shown again; a test send reports what happened.
  await page.getByRole('button', { name: /Receiver/ }).click()
  const edit = page.getByRole('dialog', { name: 'Edit Receiver' })
  await expect(edit.getByLabel('Header 1 value')).toHaveValue('')
  await edit.getByRole('button', { name: 'Send a test' }).click()
  await expect(edit.getByText('Test: Delivered (200).')).toBeVisible()
  receiver.close()
})

test('field filters can be edited, shared and restored from browser history', async ({ page, request, context }) => {
  const first = 'Ops & 主机 = 1'
  const second = 'Night shift'
  for (const name of [first, second]) {
    const created = await request.post('/api/webhooks', {
      headers: { 'x-outpost-request': '1' },
      data: { name, url: 'https://example.org/hook', headers: [], kinds: [], level: 'info', enabled: false },
    })
    expect(created.status()).toBe(201)
  }

  await page.goto('/logs?keep=1#activity')
  const viewer = page.frameLocator('iframe.log-frame')
  const filters = page.getByRole('region', { name: 'Field filters' })
  const row = (name: string) => viewer.getByText(`Webhook ${name} was created`, { exact: true }).first()
  await row(first).click()
  await viewer.getByTitle(`Filter by webhook = ${first}`).click()
  const chip = (name: string) => filters.getByRole('button', { name: `Edit ${name}`, exact: true })
  await expect(chip('webhook = ' + first)).toBeVisible()
  await expect(row(second)).toBeHidden()

  const dialog = page.getByRole('dialog')
  async function apply(key: string, value: string) {
    await dialog.getByLabel('Key', { exact: true }).fill(key)
    await dialog.getByLabel('Value', { exact: true }).fill(value)
    await dialog.getByRole('button', { name: 'Apply filter' }).click()
  }
  await filters.getByRole('button', { name: 'Add filter' }).click()
  await apply('webhook', second)
  await expect(row(first)).toBeVisible()
  await expect(row(second)).toBeVisible()
  const shared = page.url()
  expect(new URL(shared).searchParams.getAll('field.webhook')).toEqual([first, second])
  expect(new URL(shared).searchParams.get('keep')).toBe('1')
  expect(new URL(shared).hash).toBe('#activity')

  await chip('webhook = ' + second).click()
  await apply('type', 'edited')
  await expect(chip('type = edited')).toBeVisible()
  await expect(viewer.getByRole('status')).toHaveText(/^0 records/)
  await page.goBack()
  await expect(page).toHaveURL(shared)
  await expect(row(second)).toBeVisible()
  await page.goForward()
  await expect(chip('type = edited')).toBeVisible()
  await expect(viewer.getByRole('status')).toHaveText(/^0 records/)
  await filters.getByRole('button', { name: 'Remove type = edited' }).click()
  await expect(row(first)).toBeVisible()
  await expect(row(second)).toBeHidden()

  const linked = await context.newPage()
  await linked.goto(shared)
  const linkedViewer = linked.frameLocator('iframe.log-frame')
  await expect(linked.getByRole('button', { name: 'Edit webhook = ' + first })).toBeVisible()
  await expect(linkedViewer.getByText(`Webhook ${second} was created`, { exact: true })).toBeVisible()
  await linked.close()

  await page.getByRole('button', { name: 'Machines', exact: true }).click()
  await expect(viewer.getByRole('status')).toHaveText(/^0 records/)
  await viewer.getByLabel('Filter log text').fill(first)
  await viewer.getByLabel('Filter log text').press('Enter')
  await expect.poll(() => new URL(page.url()).searchParams.get('text')).toBe(first)
  await viewer.getByRole('button', { name: 'Show DEBUG' }).click()
  await expect.poll(() => new URL(page.url()).searchParams.getAll('level')).toEqual(['0', '2', '3', '4', '5'])
  await page.reload()
  await expect(chip('webhook = ' + first)).toBeVisible()
  await expect(viewer.getByLabel('Filter log text')).toHaveValue(first)
  await expect(viewer.getByRole('button', { name: 'Show DEBUG' })).toHaveAttribute('aria-pressed', 'false')
  await expect(page.getByRole('button', { name: 'Machines', exact: true })).toHaveAttribute('aria-current', 'true')
  expect(new URL(page.url()).searchParams.get('kind')).toBe('machine')
})
