import { readFileSync } from 'node:fs'
import type { Target, Session } from '../../shared/model'
import { harnesses } from '../../shared/harnesses'
import { desktopEntryUrl } from '../../shared/desktopAuth'
import { unavailableActivity } from '../../shared/activity'
import { expect, test, type Page } from './fixtures'
import { appConnection } from './terminal-fixture'

const softwareIds = ['bash', 'outpost-terminal', ...harnesses.map(tool => tool.id), 'claude-agent-acp']
const png = readFileSync('public/outpost-256.png')

async function addMachine(page: Page, name: string) {
  await page.goto('/')
  await page.getByRole('button', { name: 'Add a machine' }).first().click()
  const dialog = page.getByRole('dialog', { name: 'Add a machine' })
  const local = dialog.getByRole('tab', { name: 'Add local machine' })
  const ssh = dialog.getByRole('tab', { name: 'Connect over SSH' })
  const next = dialog.getByRole('button', { name: 'Continue' })
  await expect(dialog.getByRole('tab').first()).toHaveText('Add local machine')
  await expect(local).toHaveAttribute('aria-selected', 'true')
  await expect(local).toBeFocused()
  await ssh.click()
  await next.click()
  await expect(dialog.getByLabel('Host', { exact: true })).toBeVisible()
  await dialog.getByRole('button', { name: 'Back' }).click()
  await local.click()
  await dialog.getByRole('button', { name: 'Add local machine' }).click()
  await expect(page.getByRole('heading', { name: 'This computer', level: 1 })).toBeVisible()
  await page.getByRole('button', { name: 'Actions for This computer' }).click()
  await page.getByRole('menuitem', { name: 'Edit machine' }).click()
  const edit = page.getByRole('dialog', { name: 'Edit This computer' })
  await edit.getByLabel('Name').fill(name)
  await edit.getByRole('button', { name: 'Save' }).click()
  await expect(page.getByRole('heading', { name, level: 1 })).toBeVisible()
  await expect(page.getByRole('region', { name: 'Software' })).toContainText('Ready')
}

test('the wizard hides local setup after the local machine is added', async ({ page }) => {
  await addMachine(page, 'Local workstation')
  await page.getByRole('button', { name: 'Add a machine' }).first().click()
  const dialog = page.getByRole('dialog', { name: 'Add a machine' })
  await expect(dialog.getByRole('tab')).toHaveText(['Connect over SSH', 'Run setup on the machine'])
  await expect(dialog.getByRole('tab', { name: 'Connect over SSH' })).toHaveAttribute('aria-selected', 'true')
})

test('a late local availability check preserves a chosen connection method', async ({ page }) => {
  let release = () => {}
  const pending = new Promise<void>(resolve => {
    release = resolve
  })
  await page.route('**/api/environment', async route => {
    await pending
    await route.continue()
  })
  await page.goto('/')
  const dialog = page.getByRole('dialog', { name: 'Add a machine' })
  const outbound = dialog.getByRole('tab', { name: 'Run setup on the machine' })
  const next = dialog.getByRole('button', { name: 'Continue' })
  try {
    await page.getByRole('button', { name: 'Add a machine' }).first().click()
    await expect(next).toBeDisabled()
    await outbound.click()
  } finally {
    release()
  }
  await expect(dialog.getByRole('tab').first()).toHaveText('Add local machine')
  await expect(outbound).toHaveAttribute('aria-selected', 'true')
  await next.click()
  await expect(dialog.getByText('Step 2 of 2 · Run setup on the machine details')).toBeVisible()
})

test('the wizard offers Local WSL with distro selection and synced default name when WSL distros are available', async ({
  page,
}) => {
  await page.route('**/api/environment', route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        mode: 'local',
        methods: [
          { kind: 'local' },
          { kind: 'wsl', distros: ['Ubuntu', 'Debian'] },
          { kind: 'ssh' },
          { kind: 'outbound' },
        ],
      }),
    }),
  )
  await page.goto('/')
  await page.getByRole('button', { name: 'Add a machine' }).first().click()
  const dialog = page.getByRole('dialog', { name: 'Add a machine' })
  await expect(dialog.getByRole('tab')).toHaveText([
    'Add local machine',
    'Add local WSL',
    'Connect over SSH',
    'Run setup on the machine',
  ])
  await dialog.getByRole('tab', { name: 'Add local WSL' }).click()
  await expect(dialog.getByText('Available: Ubuntu, Debian.')).toBeVisible()
  await dialog.getByRole('button', { name: 'Continue' }).click()
  await expect(dialog.getByText('Step 2 of 2 · Local WSL details')).toBeVisible()
  const distro = dialog.getByLabel('WSL distribution')
  const user = dialog.getByLabel(/^User/)
  const name = dialog.getByLabel('Name')
  await expect(distro).toHaveValue('Ubuntu')
  await expect(user).toHaveValue('')
  await expect(name).toHaveValue('Ubuntu (WSL)')
  await user.fill('root')
  await expect(name).toHaveValue('Ubuntu (WSL · root)')
  await distro.selectOption('Debian')
  await expect(name).toHaveValue('Debian (WSL · root)')
  await name.fill('Custom Debian')
  await distro.selectOption('Ubuntu')
  await expect(name).toHaveValue('Custom Debian')
  await dialog.getByRole('button', { name: 'Back' }).click()
  await expect(dialog.getByRole('tab', { name: 'Add local WSL' })).toHaveAttribute('aria-selected', 'true')
  await dialog.getByRole('button', { name: 'Continue' }).click()
  await expect(distro).toHaveValue('Ubuntu')
  await expect(user).toHaveValue('root')
  await expect(name).toHaveValue('Custom Debian')
})

/** A new directory is created after its confirmation; an existing one needs none. */
async function createSession(page: Page, name: string, directory: string, existing = false, tool?: string) {
  await page.getByRole('button', { name: 'New session' }).first().click()
  const dialog = page.getByRole('dialog', { name: 'New session' })
  if (tool) await dialog.getByText(tool, { exact: true }).click()
  await dialog.getByLabel('Name').fill(name)
  await dialog.getByRole('combobox', { name: 'Project directory' }).fill(directory)
  await dialog.getByRole('button', { name: 'Create session' }).click()
  const confirm = page.getByRole('dialog', { name: 'Create the directory?' })
  if (!existing) await confirm.getByRole('button', { name: 'Create directory' }).click()
  await expect(page.getByRole('row').filter({ hasText: name })).toBeVisible()
  await expect(confirm).toBeHidden()
}

test('remote setup offers SSH with a bastion or one outbound install command without preselecting tools', async ({
  page,
}) => {
  await page.goto('/')
  await page.getByRole('button', { name: 'Add a machine' }).first().click()
  const dialog = page.getByRole('dialog', { name: 'Add a machine' })
  const next = dialog.getByRole('button', { name: 'Continue' })
  await dialog.getByRole('tab', { name: 'Connect over SSH' }).click()
  await next.click()
  await dialog.getByLabel('Host', { exact: true }).fill('build.example.test')
  await dialog.getByText('Use an SSH bastion').click()
  await expect(dialog.getByLabel('Bastion host', { exact: true })).toBeVisible()
  await dialog.getByRole('button', { name: 'Back' }).click()
  await dialog.getByRole('tab', { name: 'Run setup on the machine' }).click()
  await next.click()
  await dialog.getByLabel('Name', { exact: true }).fill('Outbound installer')
  await expect(dialog.getByRole('checkbox')).toHaveCount(0)
  await dialog.getByRole('button', { name: 'Add machine' }).click()
  const panel = page.getByRole('region', { name: 'Machine installation' })
  await panel.getByRole('button', { name: 'Get install command' }).click()
  const command = panel.getByLabel('Install command', { exact: true })
  await expect(command).toContainText('/api/install/machine.sh')
  const first = await command.innerText()
  await panel.getByRole('button', { name: 'Generate new command' }).click()
  await expect(command).not.toHaveText(first)
})

test('New session recovers after software status was temporarily unavailable', async ({ page, request }) => {
  const created = await request.post('/api/targets', {
    headers: { 'x-outpost-request': '1' },
    data: { kind: 'local', name: 'Work PC' },
  })
  const target: Target = await created.json()
  const base = '**/api/targets/' + target.id
  let offline = true
  await page.route(base + '/installations', route => {
    expect(route.request().method()).toBe('GET')
    return route.fulfill({ json: { installations: [] } })
  })
  await page.route(base + '/software', route => {
    expect(route.request().method()).toBe('GET')
    if (offline) return route.fulfill({ status: 503, json: { message: 'Server offline' } })
    return route.continue()
  })
  await page.goto('/?target=' + target.id)
  const create = page.getByRole('button', { name: 'New session', exact: true }).first()
  await expect(page.getByText('Server offline', { exact: true })).toBeVisible()
  await expect(create).toBeDisabled()
  offline = false
  await expect(create).toBeEnabled()
})

test('Machines detects installed coding tools, offers auto-setup for unavailable ones, and stops offering creation when disconnected', async ({
  page,
  request,
}) => {
  const response = await request.post('/api/targets', {
    headers: { 'x-outpost-request': '1' },
    data: { kind: 'outbound', name: 'Build host' },
  })
  expect(response.status()).toBe(201)
  const target: Target = await response.json()
  const api = '**/api/targets/' + target.id
  let connected = true
  const installed = new Set(['bash', 'outpost-terminal', 'deepseek'])
  const installRequests: unknown[] = []
  await page.route(api + '/enrollment', route => route.fulfill({ json: { enrolled: true, connected } }))
  await page.route(api + '/installations', async route => {
    if (route.request().method() === 'POST') {
      const body = route.request().postDataJSON() as { software?: string[] }
      installRequests.push(body)
      for (const id of body.software ?? []) installed.add(id)
      return route.fulfill({
        status: 202,
        json: {
          id: crypto.randomUUID(),
          software: body.software ?? ['bash', 'outpost-terminal'],
          status: 'succeeded',
          startedAt: new Date().toISOString(),
          finishedAt: new Date().toISOString(),
          exitCode: 0,
          error: null,
        },
      })
    }
    return route.fulfill({ json: { installation: null } })
  })
  await page.route(api + '/software', route =>
    route.fulfill({
      json: {
        software: softwareIds.map(id => ({
          id,
          status: installed.has(id) ? 'installed' : 'missing',
          path: installed.has(id) ? `/usr/bin/${id}` : null,
          version: installed.has(id) ? 'fixture' : null,
          detail: installed.has(id) ? null : 'Not found on the interactive login PATH.',
        })),
      },
    }),
  )
  const now = new Date().toISOString()
  const session: Session = {
    id: crypto.randomUUID(),
    name: 'DeepSeek review',
    tool: 'deepseek',
    rootDir: '/work',
    createdAt: now,
    lastConnectedAt: null,
    storage: {},
    delivery: 'auto',
    config: {
      revision: 1,
      instructions: null,
      model: null,
      contextWindow: null,
      reasoningEffort: null,
      mode: null,
      mcpServers: {},
      args: '',
      env: {},
      proxy: null,
      provider: null,
    },
    conversation: crypto.randomUUID(),
    conversations: [{ id: crypto.randomUUID(), tool: 'deepseek', startedAt: now, movedTo: null }],
    status: 'ready',
    driver: null,
    runningRevision: null,
    activity: unavailableActivity('Not started'),
  }
  await page.route(api + '/sessions', route => route.fulfill({ json: { sessions: [session] } }))
  await page.clock.install()
  await page.goto('/')
  const softwarePanel = page.getByRole('region', { name: 'Software' })
  await expect(softwarePanel).toContainText(`1 of ${harnesses.length} coding tools available`)
  await softwarePanel.getByRole('button', { name: /Software/ }).click()
  await softwarePanel.getByRole('button', { name: 'Set up Codex' }).click()
  await expect.poll(() => installRequests.length).toBe(1)
  expect(installRequests[0]).toEqual({ software: ['codex'] })
  await expect(softwarePanel).toContainText(`2 of ${harnesses.length} coding tools available`)
  const row = page.getByRole('row').filter({ hasText: session.name })
  await expect(row.getByRole('link', { name: 'Open in chat' })).toBeVisible()
  await row.getByRole('button', { name: 'More actions for ' + session.name }).click()
  await page.getByRole('menuitem', { name: 'Open in Terminal' }).click()
  const connect = page.getByRole('dialog', { name: 'Connect to ' + session.name })
  await expect(connect.getByRole('button', { name: /Outpost Desktop/ })).toContainText('tabs and split panes')
  await page.keyboard.press('Escape')
  const start = page.getByRole('button', { name: 'New session', exact: true }).first()
  await start.click()
  const creator = page.getByRole('dialog', { name: 'New session' })
  await expect(creator.getByRole('button', { name: 'Create session' })).toBeEnabled()
  connected = false
  await page.clock.fastForward('00:16')
  await expect(creator.getByRole('button', { name: 'Create session' })).toBeDisabled()
  await creator.getByRole('button', { name: 'Cancel' }).click()
  await expect(start).toBeDisabled()
  await expect(start).toHaveAttribute('title', 'Connect the machine first')
  await page.getByRole('button', { name: 'Actions for Build host' }).click()
  await page.getByRole('menuitem', { name: 'Remove machine' }).click()
  await expect(page.getByRole('dialog', { name: 'Remove Build host?' })).toContainText('outpost-terminal unenroll')
})

test('Software panel installs multiple coding tools concurrently with per-tool logs and progressive completion', async ({
  page,
  request,
}) => {
  const response = await request.post('/api/targets', {
    headers: { 'x-outpost-request': '1' },
    data: { kind: 'outbound', name: 'Concurrent host' },
  })
  expect(response.status()).toBe(201)
  const target: Target = await response.json()
  const api = '**/api/targets/' + target.id
  const installed = new Set(['bash', 'outpost-terminal', 'deepseek'])
  let inspection = Promise.resolve()
  const jobs: {
    id: string
    software: string[]
    status: 'running' | 'succeeded' | 'failed'
    startedAt: string
    finishedAt: string | null
    exitCode: number | null
    error: string | null
  }[] = []
  await page.route(api + '/enrollment', route => route.fulfill({ json: { enrolled: true, connected: true } }))
  await page.route(api + '/sessions', route => route.fulfill({ json: { sessions: [] } }))
  await page.route(api + '/installations', async route => {
    if (route.request().method() === 'POST') {
      const body = route.request().postDataJSON() as { software?: string[] }
      const job = {
        id: crypto.randomUUID(),
        software: body.software ?? ['bash', 'outpost-terminal'],
        status: 'running' as const,
        startedAt: new Date().toISOString(),
        finishedAt: null,
        exitCode: null,
        error: null,
      }
      jobs.unshift(job)
      return route.fulfill({ status: 202, json: job })
    }
    if (route.request().method() === 'DELETE') {
      for (let i = jobs.length - 1; i >= 0; i--) if (jobs[i].status === 'failed') jobs.splice(i, 1)
      return route.fulfill({ status: 204 })
    }
    return route.fulfill({ json: { installation: jobs[0] ?? null, installations: jobs } })
  })
  await page.route(api + '/installations/*', async route => {
    if (route.request().method() !== 'DELETE') return route.fallback()
    const id = route.request().url().split('/installations/')[1]
    const index = jobs.findIndex(item => item.id === id)
    if (index >= 0) jobs.splice(index, 1)
    return route.fulfill({ status: 204 })
  })
  await page.route(api + '/installations/*/events', async route => {
    const id = route.request().url().split('/installations/')[1]?.split('/')[0]
    const job = jobs.find(item => item.id === id)
    const body =
      JSON.stringify({ type: 'output', text: `Installing ${job?.software.join(', ')}\n` }) +
      '\n' +
      JSON.stringify({ type: 'complete', installation: job }) +
      '\n'
    return route.fulfill({ status: 200, contentType: 'application/x-ndjson', body })
  })
  await page.route(api + '/software', async route => {
    await inspection
    await route.fulfill({
      json: {
        software: softwareIds.map(id => ({
          id,
          status: installed.has(id) ? 'installed' : 'missing',
          path: installed.has(id) ? `/usr/bin/${id}` : null,
          version: installed.has(id) ? '1.0.0' : null,
          detail: installed.has(id) ? null : 'Not found on the interactive login PATH.',
        })),
        warnings: [
          'Native image clipboard is unavailable (missing gir1.2-gtk-3.0). Pasted images fall back to file paths; ask an administrator to install gir1.2-gtk-3.0 for native clipboard attachments.',
        ],
      },
    })
  })
  await page.clock.install()
  await page.goto('/')
  const softwarePanel = page.getByRole('region', { name: 'Software' })
  await expect(softwarePanel).toContainText(`1 of ${harnesses.length} coding tools available`)
  await expect(softwarePanel).toHaveClass(/ready/)
  await softwarePanel.getByRole('button', { name: /Software/ }).click()
  await expect(softwarePanel).toContainText('missing gir1.2-gtk-3.0')

  // Start Codex, then immediately start Kimi Code without waiting for Codex to finish.
  await softwarePanel.getByRole('button', { name: 'Set up Codex' }).click()
  await expect(softwarePanel.getByRole('button', { name: 'Set up Codex' })).toBeDisabled()
  await expect(softwarePanel.getByRole('button', { name: 'Set up Kimi Code' })).toBeEnabled()
  await softwarePanel.getByRole('button', { name: 'Set up Kimi Code' }).click()
  await expect(softwarePanel.getByRole('button', { name: 'Set up Kimi Code' })).toBeDisabled()
  await expect(softwarePanel).toContainText('2 running')

  // Open the log for Codex while Kimi Code is also running.
  await softwarePanel.getByRole('button', { name: 'View setup log for Codex' }).click()
  const dialog = page.getByRole('dialog', { name: 'Machine setup log' })
  await expect(dialog).toContainText('Installing codex')
  await dialog.getByRole('button', { name: 'Close', exact: true }).click()

  // Complete Codex while Kimi Code keeps running; Codex flips to Available right away.
  const codexJob = jobs.find(item => item.software.includes('codex'))!
  codexJob.status = 'succeeded'
  codexJob.exitCode = 0
  codexJob.finishedAt = new Date().toISOString()
  installed.add('codex')
  await page.clock.fastForward('00:03')
  const codexRow = softwarePanel.locator('li', { hasText: 'Codex' })
  await expect(codexRow).toContainText('Available')
  await expect(softwarePanel.getByRole('button', { name: 'Set up Kimi Code' })).toBeDisabled()

  // Complete Kimi Code.
  const kimiJob = jobs.find(item => item.software.includes('kimi'))!
  kimiJob.status = 'succeeded'
  kimiJob.exitCode = 0
  kimiJob.finishedAt = new Date().toISOString()
  installed.add('kimi')
  await page.clock.fastForward('00:03')
  await expect(softwarePanel).toContainText(`3 of ${harnesses.length} coding tools available`)

  // Simulate two failed optional tool installs and verify per-row and bulk dismiss restore Ready state.
  await softwarePanel.getByRole('button', { name: 'Set up Claude Code' }).click()
  const claudeJob = jobs.find(item => item.software.includes('claude'))!
  claudeJob.status = 'failed'
  claudeJob.exitCode = 1
  claudeJob.finishedAt = new Date().toISOString()
  claudeJob.error = 'Installation failed for Claude Code.'
  await page.clock.fastForward('00:03')
  await expect(softwarePanel).toContainText(`Ready · 3 of ${harnesses.length} coding tools available · 1 failed`)
  await softwarePanel.getByRole('button', { name: 'Dismiss error for Claude Code' }).click()
  await expect(softwarePanel).toContainText(`Ready · 3 of ${harnesses.length} coding tools available`)
  await expect(softwarePanel).not.toContainText('1 failed')
  await expect(softwarePanel).toHaveClass(/ready/)

  // A fresh inspection can outlast a poll while an independent setup keeps running.
  installed.add('claude')
  await softwarePanel.getByRole('button', { name: 'Check software again' }).click()
  const claudeRow = softwarePanel.getByRole('listitem').filter({ hasText: 'Claude Code' })
  await claudeRow.getByRole('button', { name: 'Set up chat adapter' }).click()
  const antigravity = softwarePanel.getByRole('button', { name: 'Set up Antigravity CLI' })
  await antigravity.click()
  await expect(antigravity).toBeDisabled()

  const adapter = jobs.find(item => item.software[0] === 'claude-agent-acp')!
  adapter.status = 'succeeded'
  adapter.exitCode = 0
  adapter.finishedAt = new Date().toISOString()
  installed.add('claude-agent-acp')
  let finishInspection = () => {}
  inspection = new Promise<void>(resolve => {
    finishInspection = resolve
  })
  try {
    const probe = page.waitForRequest(request => request.url().endsWith(`/targets/${target.id}/software`))
    await page.clock.fastForward('00:03')
    await probe
    await page.clock.fastForward('00:03')
    await expect(claudeRow.getByRole('button', { name: 'Setting up…' })).toBeDisabled()
  } finally {
    finishInspection()
  }
  await expect(claudeRow).toContainText('Available')
  await expect(claudeRow.getByRole('button', { name: 'Set up chat adapter' })).toHaveCount(0)
  await expect(antigravity).toBeDisabled()
})

test('add a machine, create a session, and work in the web terminal', async ({ page }) => {
  await addMachine(page, 'Browser box')
  await createSession(page, 'Browser session', '~/browser-project')
  const row = page.getByRole('row').filter({ hasText: 'Browser session' })
  await expect(row).toContainText('Not started')

  await row.getByRole('button', { name: 'Connect' }).click()
  const connect = page.getByRole('dialog', { name: 'Connect to Browser session' })
  await expect(connect.getByRole('button', { name: /Outpost Desktop/ })).toBeVisible()
  const popupPromise = page.waitForEvent('popup')
  await connect.getByRole('button', { name: /Web terminal/ }).click()
  const popup = await popupPromise
  await expect(popup).toHaveTitle('Browser session · Browser box · Outpost')
  await expect(page).toHaveTitle('Outpost')
  await expect(connect).toBeHidden()
  expect(await popup.evaluate(() => window.opener)).toBeNull()
  expect(new URL(popup.url()).searchParams.has('token')).toBe(false)

  const terminal = popup.getByRole('dialog', { name: /^Terminal ·/ })
  await expect(terminal.getByRole('status', { name: 'Connected', exact: true })).toBeVisible()
  await expect(terminal.locator('.xterm-rows')).toContainText('OUTPOST_FIXTURE_READY')
  await terminal.locator('input[type=file]').setInputFiles({ name: 'design.png', mimeType: 'image/png', buffer: png })
  await expect(terminal.getByRole('status').filter({ hasText: 'Image attached' })).toBeVisible()
  const input = terminal.getByRole('textbox', { name: 'Terminal input' })
  await input.pressSequentially('ring-bell')
  await input.press('Enter')
  await expect(popup).toHaveTitle('🔔 Browser session · Browser box rang a bell · Outpost')
  await expect(terminal.getByRole('status').filter({ hasText: 'rang a bell' })).toBeVisible()
  await terminal.getByRole('button', { name: 'Dismiss bell notification' }).click()
  await expect(popup).toHaveTitle('Browser session · Browser box · Outpost')
  await popup.reload()
  await expect(terminal.getByRole('status', { name: 'Connected', exact: true })).toBeVisible()
  await expect(popup).toHaveTitle('Browser session · Browser box · Outpost')
  const closed = popup.waitForEvent('close')
  await terminal.getByRole('button', { name: 'Close terminal' }).click()
  await closed
  await expect(row).toContainText('Native CLI')

  await row.getByRole('button', { name: `More actions for Browser session` }).click()
  await page.getByRole('menuitem', { name: 'Stop coding tool' }).click()
  await page
    .getByRole('dialog', { name: 'Stop Browser session?' })
    .getByRole('button', { name: 'Stop coding tool' })
    .click()
  await expect(row).toContainText('Not running')
})

for (const tool of ['Claude Code', 'OpenCode']) {
  test(`Chat joins a running ${tool} CLI and displays both terminal and Chat turns`, async ({ page, context }) => {
    await addMachine(page, 'Shared machine')
    await createSession(page, 'Shared agent', '~/shared-terminal', true, tool)
    await page.evaluate(() => localStorage.setItem('outpost.connection.terminal', 'web'))
    const row = page.getByRole('row').filter({ hasText: 'Shared agent' })
    const opened = context.waitForEvent('page')
    await row.getByRole('button', { name: 'Connect' }).click()
    const terminal = await opened
    await expect(terminal.locator('.xterm-rows')).toContainText('OUTPOST_FIXTURE_READY')
    const input = terminal.getByRole('textbox', { name: 'Terminal input' })
    await input.pressSequentially('From the keyboard')
    await input.press('Enter')
    await row.getByRole('button', { name: 'More actions for Shared agent' }).click()
    await page.getByRole('menuitem', { name: 'Open in Chat' }).click()
    await expect(page.locator('.reply .markdown').last()).toContainText('Fixture reply to: From the keyboard')
    const composer = page.getByRole('textbox', { name: 'Message' })
    await composer.fill('From Chat')
    await composer.press('Enter')
    await expect(page.locator('.reply .markdown').last()).toContainText('Fixture reply to: From Chat')
    await expect(terminal.getByRole('status', { name: 'Connected', exact: true })).toBeVisible()
  })
}

test('Outpost Desktop hands off a session reference and uses app-owned access', async ({ page }) => {
  await page.goto('/desktop')
  await expect(page.getByRole('link', { name: 'Connect the installed app to this server' })).toHaveAttribute(
    'href',
    desktopEntryUrl({ server: new URL(page.url()).origin }),
  )
  await addMachine(page, 'Desktop app box')
  await createSession(page, 'Desktop app session', '~/desktop-app-project')
  await page
    .getByRole('row')
    .filter({ hasText: 'Desktop app session' })
    .getByRole('button', { name: 'Connect' })
    .click()
  const connect = page.getByRole('dialog', { name: 'Connect to Desktop app session' })
  const requests: string[] = []
  page.on('request', request => {
    if (request.url().endsWith('/connect')) requests.push(request.url())
  })
  await connect.getByRole('button', { name: /Outpost Desktop/ }).click()
  await expect(connect.getByText('Continue in Outpost Desktop')).toBeVisible()
  await connect.getByRole('button', { name: 'Open Outpost Desktop again' }).click()
  expect(requests).toEqual([])
  const targets = (await (await page.request.get('/api/targets')).json()) as Target[]
  const target = targets.find(item => item.name === 'Desktop app box')!
  const { sessions } = (await (await page.request.get(`/api/targets/${target.id}/sessions`)).json()) as {
    sessions: Session[]
  }
  const session = sessions.find(item => item.name === 'Desktop app session')!
  const launch = await appConnection(page.request, target.id, session.id)
  expect(launch.token).toBeTruthy()
  expect(launch.sessionId).toBe(session.id)
})

test('phones get on-screen keys and a message box', async ({ browser }) => {
  const context = await browser.newContext({ viewport: { width: 390, height: 780 }, hasTouch: true, isMobile: true })
  const page = await context.newPage()
  await addMachine(page, 'Phone box')
  await createSession(page, 'Phone session', '~/phone-project')
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth),
  ).toBeLessThanOrEqual(1)
  await page.getByRole('row').filter({ hasText: 'Phone session' }).getByRole('button', { name: 'Connect' }).tap()
  const popupPromise = page.waitForEvent('popup')
  await page.getByRole('button', { name: /Web terminal/ }).click()
  const popup = await popupPromise
  await expect(popup).toHaveTitle('Phone session · Phone box · Outpost')
  const terminal = popup.getByRole('dialog', { name: /^Terminal ·/ })
  await expect(terminal.getByRole('status', { name: 'Connected', exact: true })).toBeVisible()
  await expect(terminal.getByRole('group', { name: 'Terminal keys' })).toBeVisible()
  await terminal.getByLabel('Message to the session').fill('hello from the phone')
  await terminal.getByRole('button', { name: 'Send' }).click()
  await expect(terminal.getByLabel('Message to the session')).toHaveValue('')
  await context.close()
})

test('fork is New session filled in: the same directory, or a worktree that follows the branch', async ({ page }) => {
  await addMachine(page, 'Fork box')
  await createSession(page, 'Fork source', '~/fork-project', true)
  const source = page.getByRole('row').filter({ has: page.getByText('Fork source', { exact: true }) })
  const root = await source.locator('code').innerText()
  const tool = await source.locator('.chip').innerText()
  const openFork = async (name: string) => {
    await page.getByRole('button', { name: `More actions for ${name}`, exact: true }).click()
    await page.getByRole('menuitem', { name: 'Fork', exact: true }).click()
    return page.getByRole('dialog', { name: `Fork ${name}`, exact: true })
  }

  // No branch: the same directory, coding tool and settings, under a "(fork)" name.
  let dialog = await openFork('Fork source')
  const directory = dialog.getByRole('combobox', { name: 'Project directory' })
  await expect(dialog.getByLabel('Name')).toHaveValue('Fork source (fork)')
  await expect(directory).toHaveValue(root)
  await dialog.getByRole('button', { name: 'Fork session', exact: true }).click()
  await expect(dialog).toBeHidden()
  const sameDirectory = page.getByRole('row').filter({ hasText: 'Fork source (fork)' })
  await expect(sameDirectory).toHaveCount(1)
  await expect(sameDirectory.locator('code')).toHaveText(root)
  await expect(sameDirectory.locator('.chip')).toHaveText(tool)

  // A branch moves the directory to a worktree beside the source, until one is typed.
  dialog = await openFork('Fork source')
  await expect(dialog.getByLabel('Name')).toHaveValue('Fork source (fork 2)')
  const branch = dialog.getByLabel('New Git branch (optional)')
  const worktree = dialog.getByRole('combobox', { name: 'Project directory' })
  await branch.fill('feature/NewLogin_API')
  await expect(worktree).toHaveValue(`${root}-feature-new-login-api`)
  await branch.fill('fix/HTTPError')
  await expect(worktree).toHaveValue(`${root}-fix-http-error`)
  await branch.fill('')
  await expect(worktree).toHaveValue(root)
  await worktree.fill('~/chosen worktree')
  await branch.fill('feature/manual')
  await expect(worktree).toHaveValue('~/chosen worktree')
  await dialog.getByRole('button', { name: 'Use suggested directory' }).click()
  await expect(worktree).toHaveValue(`${root}-feature-manual`)
  await worktree.fill('~/chosen worktree')
  await dialog.getByLabel('Name').fill('feature/manual')
  await dialog.getByRole('button', { name: 'Fork session', exact: true }).click()
  await expect(dialog).toBeHidden()
  const fork = page.getByRole('row').filter({ has: page.getByText('feature/manual', { exact: true }) })
  await expect(fork).toContainText('chosen worktree')
  await expect(fork.locator('.chip')).toHaveText(tool)
  await expect(fork).toContainText('Not started')
  await expect(source).toBeVisible()

  // Forking from a linked worktree follows the same flow as a main checkout.
  const next = await openFork('feature/manual')
  await next.getByLabel('New Git branch (optional)').fill('feature/AutoPath')
  await expect(next.getByRole('combobox', { name: 'Project directory' })).toHaveValue(
    `${root.replace(/fork-project$/, 'chosen worktree')}-feature-auto-path`,
  )
  await next.getByRole('button', { name: 'Fork session', exact: true }).click()
  await expect(next).toBeHidden()
  await expect(page.getByRole('row').filter({ hasText: 'feature/manual (fork)' })).toContainText(
    'chosen worktree-feature-auto-path',
  )
})

test('a taken name opens the error window and marks the Name field until it is edited', async ({ page }) => {
  await addMachine(page, 'Name box')
  await createSession(page, 'Billing', '~/taken-name')
  await page.getByRole('button', { name: 'New session' }).first().click()
  const dialog = page.getByRole('dialog', { name: 'New session' })
  await dialog.getByLabel('Name').fill('billing')
  await dialog.getByRole('combobox', { name: 'Project directory' }).fill('~/taken-name')
  await dialog.getByRole('button', { name: 'Create session' }).click()
  const failure = page.getByRole('alertdialog', { name: 'Could not create the session' })
  await expect(failure).toContainText('A session with this name already exists on this machine.')
  await failure.getByRole('button', { name: 'OK', exact: true }).click()
  await expect(failure).toBeHidden()
  const name = dialog.getByLabel('Name')
  await expect(name).toHaveAttribute('aria-invalid', 'true')
  await expect(name).toBeFocused()
  await expect(dialog.getByText('Choose another name.')).toBeVisible()
  await name.fill('Billing two')
  await expect(name).not.toHaveAttribute('aria-invalid', 'true')
  await expect(dialog.getByText('Choose another name.')).toBeHidden()
  await dialog.getByRole('button', { name: 'Create session' }).click()
  await expect(page.getByRole('row').filter({ hasText: 'Billing two' })).toBeVisible()
})

test('a failed worktree creation shows the error and creates no session', async ({ page }) => {
  await addMachine(page, 'Non-Git box')
  await createSession(page, 'Not a repository', '~/not-a-repository')
  const rows = page.getByRole('table', { name: 'Sessions' }).getByRole('row')
  const initialCount = await rows.count()
  const source = page.getByRole('row').filter({ hasText: 'Not a repository' })
  await source.getByRole('button', { name: 'More actions for Not a repository' }).click()
  await page.getByRole('menuitem', { name: 'Fork', exact: true }).click()
  const dialog = page.getByRole('dialog', { name: 'Fork Not a repository', exact: true })
  await dialog.getByLabel('New Git branch (optional)').fill('feature/rejected')
  const response = page.waitForResponse(
    response => response.url().endsWith('/sessions') && response.request().method() === 'POST',
  )
  await dialog.getByRole('button', { name: 'Fork session', exact: true }).click()
  expect((await response).status()).toBe(409)
  // The error window says what failed; once closed, the branch it names is marked.
  const failure = page.getByRole('alertdialog', { name: 'Could not fork the session' })
  await expect(failure).toContainText('not a git repository')
  await failure.getByRole('button', { name: 'OK', exact: true }).click()
  await expect(failure).toBeHidden()
  const branch = dialog.getByLabel('New Git branch (optional)')
  await expect(branch).toHaveAttribute('aria-invalid', 'true')
  await expect(branch).toBeFocused()
  await expect(branch).toHaveValue('feature/rejected')
  await expect(dialog.getByRole('button', { name: 'Fork session', exact: true })).toBeEnabled()
  await dialog.getByRole('button', { name: 'Cancel', exact: true }).click()
  await page.getByRole('button', { name: 'Refresh sessions', exact: true }).click()
  await expect(rows).toHaveCount(initialCount)
  await expect(rows.filter({ hasText: 'feature/rejected' })).toHaveCount(0)
  await expect(source).toBeVisible()
})

test('a machine defines proxies; sessions choose one, and a proxy in use is kept', async ({ page }) => {
  await addMachine(page, 'Proxy box')
  const panel = page.getByRole('region', { name: 'Proxies' })
  await expect(panel).toContainText('None · sessions connect directly')
  await panel.getByRole('button', { name: 'Add proxy' }).click()
  const dialog = page.getByRole('dialog', { name: 'Add a proxy' })
  await dialog.getByLabel('Name', { exact: true }).fill('Office')
  await dialog.getByLabel('Host', { exact: true }).fill('proxy.example.com')
  await dialog.getByLabel('Port', { exact: true }).fill('3128')
  await dialog.getByLabel(/^Username/).fill('me')
  await dialog.getByLabel('Password', { exact: true }).fill('secret')
  await dialog.getByLabel('Reach the proxy over TLS').check()
  await dialog.getByLabel('Skip verifying the proxy’s certificate').check()
  await dialog.getByRole('button', { name: 'Add proxy' }).click()
  await expect(dialog).toBeHidden()
  await expect(panel).toContainText('1 proxy')
  await expect(panel).toContainText('https://proxy.example.com:3128 · signs in as me · certificate not checked')

  // New session offers the machine's proxies; none is the default.
  await page.getByRole('button', { name: 'New session' }).first().click()
  const create = page.getByRole('dialog', { name: 'New session' })
  const field = create.getByLabel('Proxy')
  await expect(field).toHaveValue('')
  await field.selectOption({ label: 'Office' })
  await create.getByLabel('Name', { exact: true }).fill('Behind the proxy')
  await create.getByRole('combobox', { name: 'Project directory' }).fill('~/behind-proxy')
  await create.getByRole('button', { name: 'Create session' }).click()
  await page
    .getByRole('dialog', { name: 'Create the directory?' })
    .getByRole('button', { name: 'Create directory' })
    .click()
  await expect(page.getByRole('row').filter({ hasText: 'Behind the proxy' })).toBeVisible()

  await page.getByRole('button', { name: 'More actions for Behind the proxy' }).click()
  await page.getByRole('menuitem', { name: 'Edit session' }).click()
  const edit = page.getByRole('dialog', { name: 'Edit Behind the proxy' })
  await expect(edit.getByLabel('Proxy').locator('option:checked')).toHaveText('Office')
  await edit.getByRole('button', { name: 'Cancel' }).click()

  // A proxy a session uses cannot be removed.
  await panel.getByRole('button', { name: 'Remove Office' }).click()
  await page.getByRole('dialog', { name: 'Remove Office?' }).getByRole('button', { name: 'Remove proxy' }).click()
  const failure = page.getByRole('alertdialog', { name: 'Could not remove the proxy' })
  await expect(failure).toContainText('used by Behind the proxy')
  await failure.getByRole('button', { name: 'OK', exact: true }).click()
  await page.getByRole('dialog', { name: 'Remove Office?' }).getByRole('button', { name: 'Cancel' }).click()
  await expect(panel).toContainText('1 proxy')
})

test('a machine defines 3rd-party providers; sessions choose one, and a provider in use is kept', async ({ page }) => {
  await addMachine(page, 'Provider box')
  const panel = page.getByRole('region', { name: 'Providers' })
  await expect(panel).toContainText('None · sessions use tool defaults')
  await panel.getByRole('button', { name: 'Add provider' }).click()
  const dialog = page.getByRole('dialog', { name: 'Add a provider' })
  await dialog.getByLabel('Name', { exact: true }).fill('Bifrost')
  await dialog.getByRole('combobox', { name: 'API protocol' }).selectOption('anthropic')
  await dialog.getByLabel('Base URL', { exact: true }).fill('https://gw.example.com/anthropic')
  await dialog.getByLabel('API token', { exact: true }).fill('sk-ant-test-token-1234567890')
  await dialog.getByLabel(/^Default model/).fill('claude-sonnet-4-6')
  await dialog.getByRole('button', { name: 'Add provider' }).click()
  await expect(dialog).toBeHidden()
  await expect(panel).toContainText('1 provider')
  await expect(panel).toContainText('Anthropic (Messages) · https://gw.example.com/anthropic · model claude-sonnet-4-6')

  // New session offers the machine's providers; default is empty.
  await page.getByRole('button', { name: 'New session' }).first().click()
  const create = page.getByRole('dialog', { name: 'New session' })
  const field = create.getByLabel('Provider')
  await expect(field).toHaveValue('')
  const providerLabel = 'Bifrost · Anthropic (Messages) · claude-sonnet-4-6'
  await field.selectOption({ label: providerLabel })
  await create.getByLabel('Name', { exact: true }).fill('Via Bifrost')
  await create.getByRole('combobox', { name: 'Project directory' }).fill('~/via-bifrost')
  await create.getByRole('button', { name: 'Create session' }).click()
  await page
    .getByRole('dialog', { name: 'Create the directory?' })
    .getByRole('button', { name: 'Create directory' })
    .click()
  await expect(page.getByRole('row').filter({ hasText: 'Via Bifrost' })).toBeVisible()

  await page.getByRole('button', { name: 'More actions for Via Bifrost' }).click()
  await page.getByRole('menuitem', { name: 'Edit session' }).click()
  const edit = page.getByRole('dialog', { name: 'Edit Via Bifrost' })
  await expect(edit.getByLabel('Provider').locator('option:checked')).toHaveText(providerLabel)
  await edit.getByRole('button', { name: 'Cancel' }).click()

  // A provider a session uses cannot be removed.
  await panel.getByRole('button', { name: 'Remove Bifrost' }).click()
  await page.getByRole('dialog', { name: 'Remove Bifrost?' }).getByRole('button', { name: 'Remove provider' }).click()
  const failure = page.getByRole('alertdialog', { name: 'Could not remove the provider' })
  await expect(failure).toContainText('used by Via Bifrost')
  await failure.getByRole('button', { name: 'OK', exact: true }).click()
  await page.getByRole('dialog', { name: 'Remove Bifrost?' }).getByRole('button', { name: 'Cancel' }).click()
  await expect(panel).toContainText('1 provider')
})
