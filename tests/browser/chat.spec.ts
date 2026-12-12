import { readFile } from 'node:fs/promises'
import { expect, test } from './fixtures'
import { addClaudeTarget, newSession } from './chat-fixture'

test('Machines remains the home page after visiting Chat', async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem('outpost:mode', 'chat'))
  const addMachine = page.getByRole('button', { name: 'Add a machine', exact: true }).first()
  await page.goto('/')
  await expect(addMachine).toBeVisible()
  await page.getByRole('navigation', { name: 'Server tools' }).getByRole('link', { name: 'Chat' }).click()
  await expect(page).toHaveURL(/\/chat$/)
  await page.reload()
  await expect(page.getByRole('link', { name: 'Back to machines' })).toBeVisible()
  await page.locator('a.brand').click()
  await expect(addMachine).toBeVisible()
})

test('Outpost Chat: talk to a session, approve a step, and work with sessions in a channel', async ({ page }) => {
  if (process.env.CHAT_DEBUG)
    page.on('websocket', socket => {
      if (!socket.url().includes('/api/chat')) return
      socket.on('framesent', frame => console.log('>>', String(frame.payload).slice(0, 200)))
      socket.on('framereceived', frame => console.log('<<', String(frame.payload).slice(0, 200)))
      socket.on('close', () => console.log('WS CLOSED'))
    })
  await addClaudeTarget(page, 'Chat box')
  await page.getByRole('navigation', { name: 'Server tools' }).getByRole('link', { name: 'Chat' }).click()
  await expect(page).toHaveURL(/\/chat$/)

  await expect(page.getByRole('heading', { name: 'Chat box' }).getByRole('link')).toHaveAttribute('href', /\/\?target=/)
  await newSession(page, 'Coder', '~/chat-coder', 'Be brief.')
  const composer = page.getByRole('textbox', { name: 'Message' })
  await composer.fill('Check the build')
  await composer.press('Enter')
  await expect(page.locator('.prompt').last()).toContainText('Check the build')
  await expect(page.locator('.reply .markdown').last()).toContainText('Fixture reply to: Check the build')
  // Steps fold into one line and open to the tool call and its output.
  await page
    .getByRole('button', { name: /Worked · 1 step/ })
    .last()
    .click()
  await page
    .getByRole('button', { name: /Run fixture check/ })
    .last()
    .click()
  await expect(page.locator('.step-output').last()).toContainText('running\nchecked')

  await composer.fill('Please ask permission first')
  await composer.press('Enter')
  const request = page.getByRole('group', { name: 'Permission request' })
  await expect(request).toContainText('Run fixture check')
  await expect(page.getByRole('button', { name: /Coder/ }).first()).toBeVisible()
  await request.getByRole('button', { name: 'Allow' }).click()
  await expect(page.locator('.reply .markdown').last()).toContainText('Permission granted.')

  // A file the agent publishes shows in its turn and in the session's Files.
  await composer.fill('publish report.txt')
  await composer.press('Enter')
  const card = page.locator('.reply .file-card').last()
  await expect(card).toContainText('report.txt')
  await page.getByRole('button', { name: 'Files (1)' }).click()
  const files = page.getByRole('complementary', { name: 'Session files' })
  await expect(files).toContainText('report.txt')
  await card.getByRole('button', { name: /View report\.txt/ }).click()
  const viewer = page.getByRole('dialog', { name: 'Session file viewer' })
  await expect(viewer).toContainText('report.txt')
  await expect(viewer.locator('.file-viewer-text')).toContainText('Fixture file report.txt')
  await viewer.getByRole('button', { name: 'Close viewer' }).click()
  const report = page.waitForEvent('download')
  await files.getByRole('button', { name: 'Download report.txt' }).click()
  const download = await report
  expect(download.url()).toContain('/api/chat/downloads/')
  expect(download.suggestedFilename()).toBe('report.txt')
  expect(await readFile(await download.path(), 'utf8')).toContain('Fixture file report.txt')
  await files.getByRole('button', { name: 'Remove report.txt' }).click()
  await expect(card).toContainText('Removed')
  await files.getByRole('button', { name: 'Close files' }).click()

  // Files the user attaches go to the session's files; the agent reads them, and sees images inline.
  const png = Buffer.from(
    'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==',
    'base64',
  )
  await page.locator('.chat-composer input[type=file]').setInputFiles([
    { name: 'notes.txt', mimeType: 'text/plain', buffer: Buffer.from('Ship on Friday\n') },
    { name: 'dot.png', mimeType: 'image/png', buffer: png },
  ])
  await expect(page.locator('.attachments')).toContainText('notes.txt')
  await composer.fill('Summarize these')
  await composer.press('Enter')
  await expect(page.locator('.prompt').last().locator('.file-card')).toHaveCount(2)
  const summary = page.locator('.reply .markdown').last()
  await expect(summary).toContainText('(1 image) (read notes.txt: Ship on Friday) (read dot.png')
  await expect(page.getByRole('button', { name: 'Files (2)' })).toBeVisible()

  // A page loads in a frame from a view URL that Chat's grant asks for.
  await composer.fill('publish page.html')
  await composer.press('Enter')
  const pageCard = page.locator('.reply .file-card').filter({ hasText: 'page.html' })
  await pageCard.getByRole('button', { name: /View page\.html/ }).click()
  await expect(viewer.frameLocator('iframe.file-viewer-page').locator('body')).toContainText('Fixture file page.html')
  await viewer.getByRole('button', { name: 'Close viewer' }).click()

  await newSession(page, 'Writer', '~/chat-writer')
  await expect(page.getByText('Ask it anything about this project.')).toBeVisible()
  await page.getByRole('button', { name: 'New channel' }).click()
  const channel = page.getByRole('dialog', { name: 'New channel' })
  await channel.getByLabel('Name').fill('Release Team')
  await expect(channel.getByLabel('Name')).toHaveValue('release-team')
  await channel.getByLabel(/^Coder/).check()
  await channel.getByLabel(/^Writer/).check()
  await channel.getByRole('button', { name: 'Create channel' }).click()
  await expect(page.getByRole('heading', { name: 'release-team', level: 1 })).toBeVisible()

  const message = page.getByRole('textbox', { name: 'Message' })
  await message.fill('@wr')
  await page.getByRole('option', { name: /@writer/ }).click()
  await expect(message).toHaveValue('@writer ')
  await message.pressSequentially('draft the notes')
  await page.locator('.chat-composer input[type=file]').setInputFiles({
    name: 'brief.md',
    mimeType: 'text/markdown',
    buffer: Buffer.from('# Launch brief\n'),
  })
  await expect(page.locator('.attachments')).toContainText('brief.md')
  await message.press('Enter')
  await expect(
    page.locator('.channel-message').filter({ hasText: 'draft the notes' }).locator('.file-card'),
  ).toContainText('brief.md')
  const brief = page.waitForEvent('download')
  await page.getByRole('button', { name: 'Download brief.md' }).first().click()
  expect(await readFile(await (await brief).path(), 'utf8')).toBe('# Launch brief\n')
  const reply = page
    .locator('.channel-message')
    .filter({ hasText: 'Fixture reply to: the user: writer draft the notes' })
  await expect(reply).toBeVisible()
  await expect(reply).toContainText('(read brief.md: # Launch brief)')
  await expect(reply.getByRole('button', { name: 'Writer' })).toBeVisible()
  await reply.getByRole('button', { name: 'Steps' }).click()
  await expect(reply.locator('.member-steps')).toContainText('Worked')

  // The same conversation, seen from Machines, is running in chat.
  await page.getByRole('link', { name: 'Back to machines' }).click()
  await expect(page).toHaveURL(/\/(\?.*)?$/)
  await expect(page.getByRole('row').filter({ has: page.getByText('Coder', { exact: true }) })).toBeVisible()
})

test('a remembered web terminal shares prompts and replies with the open Chat view', async ({ page, context }) => {
  await addClaudeTarget(page, 'Handoff box')
  await page.evaluate(() => localStorage.setItem('outpost.connection.terminal', 'web'))
  await page.getByRole('navigation', { name: 'Server tools' }).getByRole('link', { name: 'Chat' }).click()
  await newSession(page, 'Handoff', '~/chat-handoff')
  const composer = page.getByRole('textbox', { name: 'Message' })
  await composer.fill('Start in Chat')
  await composer.press('Enter')
  await expect(page.locator('.reply .markdown').last()).toContainText('Fixture reply to: Start in Chat')
  const popups: string[] = []
  context.on('page', popup => popups.push(popup.url()))
  await page.getByRole('button', { name: 'Actions for Handoff' }).click()
  const opened = context.waitForEvent('page')
  await page.getByRole('menuitem', { name: 'Open in Terminal' }).click()
  const terminal = await opened
  await expect(terminal).toHaveURL(/\/terminal\?.*session=/)
  await expect(page.getByRole('dialog')).toHaveCount(0)
  const output = terminal.locator('.xterm-rows')
  await expect(output).toContainText('Start in Chat')
  const input = terminal.getByRole('textbox', { name: 'Terminal input' })
  await input.pressSequentially('Hello from Terminal')
  await input.press('Enter')
  await expect(page.locator('.reply .markdown').last()).toContainText('Fixture reply to: Hello from Terminal')
  await terminal.close()
  await composer.fill('Still here')
  await composer.press('Enter')
  await expect(page.locator('.reply .markdown').last()).toContainText('Fixture reply to: Still here')
  expect(popups).toHaveLength(1)
})

test('Fork in Chat is the same New session, filled in, on the source machine', async ({ page }) => {
  await addClaudeTarget(page, 'Fork chat box')
  await page.getByRole('navigation', { name: 'Server tools' }).getByRole('link', { name: 'Chat' }).click()
  await newSession(page, 'Release writer', '~/chat-fork-writer', 'Write release notes.')
  await page.getByRole('button', { name: 'Actions for Release writer' }).click()
  await page.getByRole('menuitem', { name: 'Fork', exact: true }).click()
  const dialog = page.getByRole('dialog', { name: 'Fork Release writer', exact: true })
  await expect(dialog.getByLabel('Name')).toHaveValue('Release writer (fork)')
  await expect(dialog.getByRole('combobox', { name: 'Project directory' })).toHaveValue(/chat-fork-writer$/)
  await expect(dialog.getByLabel(/^Machine/)).toBeDisabled()
  await expect(dialog.getByLabel('Instructions')).toHaveValue('Write release notes.')
  await dialog.getByRole('button', { name: 'Fork session', exact: true }).click()
  await expect(dialog).toBeHidden()
  await expect(page.getByRole('heading', { name: 'Release writer (fork)', level: 1 })).toBeVisible()
})

test('a schedule runs once at a chosen time or repeats, and shows when in the sidebar', async ({ page }) => {
  await addClaudeTarget(page, 'Schedule box')
  await page.getByRole('navigation', { name: 'Server tools' }).getByRole('link', { name: 'Chat' }).click()
  await newSession(page, 'Planner', '~/chat-planner')
  const soon = new Date(Date.now() + 30 * 86_400_000)
  const pad = (value: number) => String(value).padStart(2, '0')
  const day = `${soon.getFullYear()}-${pad(soon.getMonth() + 1)}-${pad(soon.getDate())}`

  await page.getByRole('button', { name: 'New schedule' }).click()
  let dialog = page.getByRole('dialog', { name: 'New schedule' })
  await dialog.getByLabel('Name').fill('Check CI')
  await dialog.getByLabel('Message').fill('See whether CI passed.')
  await dialog.getByLabel('When').selectOption('once')
  await dialog.getByLabel('Date and time').fill(`${day}T09:30`)
  await expect(dialog).toContainText('then is removed.')
  await expect(dialog.getByLabel('Time zone')).toBeHidden()
  await dialog.getByRole('button', { name: 'Create schedule' }).click()
  await expect(dialog).toBeHidden()
  const once = page.locator('.chat-row').filter({ hasText: 'Check CI' })
  await expect(once).toContainText(/Once, .*9:30/)

  // Reopened, it is still a one-time schedule at the same time.
  await once.click()
  dialog = page.getByRole('dialog', { name: 'Check CI' })
  await expect(dialog.getByLabel('When')).toHaveValue('once')
  await expect(dialog.getByLabel('Date and time')).toHaveValue(`${day}T09:30`)
  await dialog.getByLabel('Date and time').fill('2020-01-01T09:00')
  await expect(dialog).toContainText('That time has passed.')
  await dialog.getByRole('button', { name: 'Save' }).click()
  const failure = page.getByRole('alertdialog', { name: 'Could not save the schedule' })
  await expect(failure).toContainText('Choose a time in the future.')
  await failure.getByRole('button', { name: 'OK', exact: true }).click()
  await expect(failure).toBeHidden()
  await dialog.getByRole('button', { name: 'Cancel' }).click()

  await page.getByRole('button', { name: 'New schedule' }).click()
  dialog = page.getByRole('dialog', { name: 'New schedule' })
  await dialog.getByLabel('Name').fill('Morning review')
  await dialog.getByLabel('Message').fill('Review yesterday’s changes.')
  await expect(dialog.getByLabel('When')).toHaveValue('weekdays')
  await dialog.getByRole('button', { name: 'Create schedule' }).click()
  await expect(page.locator('.chat-row').filter({ hasText: 'Morning review' })).toContainText('Weekdays at 09:00')
})

for (const { tool, resume } of [
  { tool: 'OpenCode', resume: /^Resume ses_/ },
  { tool: 'Nex', resume: /^Resume [0-9a-f]{8}$/ },
]) {
  test(`${tool} chat resumes the same native conversation after restart`, async ({ page }) => {
    await addClaudeTarget(page, `${tool} box`)
    await page.getByRole('navigation', { name: 'Server tools' }).getByRole('link', { name: 'Chat' }).click()
    await newSession(page, 'Coder', `~/${tool.toLowerCase()}`, 'Be brief.', tool)
    const composer = page.getByRole('textbox', { name: 'Message' })
    await composer.fill(`测试 ${tool}`)
    await composer.press('Enter')
    await expect(page.locator('.reply .markdown').last()).toContainText(`Fixture reply to: 测试 ${tool}`)
    const actions = page.getByRole('button', { name: 'Actions for Coder' })
    await actions.click()
    await page.getByRole('menuitem', { name: 'New conversation' }).click()
    await expect(page.locator('.transcript')).toContainText('Started a new conversation.')
    await actions.click()
    await page.getByRole('menuitem', { name: 'Conversations' }).click()
    const entries = page.getByRole('list', { name: 'Conversations' }).getByRole('listitem')
    await expect(entries).toHaveCount(2)
    await entries.last().getByRole('button', { name: resume }).click()
    await expect(page.locator('.reply .markdown').last()).toContainText(`Fixture reply to: 测试 ${tool}`)
  })
}
