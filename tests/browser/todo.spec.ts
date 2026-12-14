import { mkdir, readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { expect, test } from './fixtures'
import { addClaudeTarget, newSession } from './chat-fixture'

const screenshotDir = process.env.OUTPOST_TODO_SCREENSHOTS || ''

test('session TODO persists across Web UI, Web Terminal, and Chat, types into terminal, and confirms deletes', async ({
  page,
}) => {
  const headers = { 'x-outpost-request': '1' }
  const targetResponse = await page.request.post('/api/targets', {
    headers,
    data: { kind: 'local', name: 'Workstation' },
  })
  expect(targetResponse.status()).toBe(201)
  const target = await targetResponse.json()
  const sessionResponse = await page.request.post(`/api/targets/${target.id}/sessions`, {
    headers,
    data: { name: 'Billing API refactor', rootDir: '~/todo-project', tool: 'claude', createDirectory: true },
  })
  expect(sessionResponse.status()).toBe(201)
  const session = await sessionResponse.json()
  await writeFile(join(session.rootDir, 'capture-input'), '')

  // Create a second session with zero Session TODO to verify nothing renders for it.
  const cleanSessionResponse = await page.request.post(`/api/targets/${target.id}/sessions`, {
    headers,
    data: { name: 'Search indexer', rootDir: '~/search-project', tool: 'claude', createDirectory: true },
  })
  expect(cleanSessionResponse.status()).toBe(201)

  // 1. Web UI (Machines page): before any Session TODO exists, no pending-prompt badges render.
  await page.goto('/')
  await expect(page.locator('.session-todo-badge')).toHaveCount(0)
  await page.getByRole('button', { name: 'More actions for Billing API refactor' }).click()
  await page.getByRole('menuitem', { name: 'Session TODO' }).click()

  const modal = page.getByRole('dialog', { name: /Session TODO/ })
  await expect(modal).toBeVisible()
  const scratchpad = modal.getByRole('textbox', { name: 'Scratch pad' })
  await scratchpad.fill(
    'Notes for Billing API refactor:\n- Keep webhook idempotency keys backwards compatible\n- Verify Stripe retry backoff in staging',
  )

  await modal.getByRole('button', { name: 'Add prompt', exact: true }).click()
  const prompt1 = modal.getByRole('textbox', { name: 'Pending prompt 1' })
  await expect(prompt1).toBeFocused()
  await prompt1.fill('Run cargo test -p billing-api and summarize any failing webhook cases')

  await modal.getByRole('button', { name: 'Add prompt', exact: true }).click()
  const prompt2 = modal.getByRole('textbox', { name: 'Pending prompt 2' })
  const multiLinePrompt =
    'Audit the invoice retry handler:\n1. Check idempotency key collision handling\n2. Ensure 429 responses honor Retry-After\n3. Add a regression test for duplicate callbacks'
  await prompt2.fill(multiLinePrompt)

  // Verify the multi-line prompt auto-grew taller than a single-line prompt.
  const h1 = (await prompt1.boundingBox())!.height
  const h2 = (await prompt2.boundingBox())!.height
  expect(h2).toBeGreaterThan(h1 + 20)

  // Add a third prompt we will delete via Popconfirm.
  await modal.getByRole('button', { name: 'Add prompt', exact: true }).click()
  const prompt3 = modal.getByRole('textbox', { name: 'Pending prompt 3' })
  await prompt3.fill('Temporary scratch prompt to delete')

  // On Machines page (no live terminal attached), Type In is shown disabled.
  await expect(modal.getByRole('button', { name: 'Type In' }).first()).toBeDisabled()

  // Wait for debounced auto-save to settle.
  await expect(modal.locator('.session-todo-status.saved')).toBeVisible()

  if (screenshotDir) {
    await mkdir(screenshotDir, { recursive: true })
    await page.screenshot({ path: join(screenshotDir, 'web-ui-todo.png') })
  }

  // Test Delete Popconfirm: Cancel keeps prompt 3; Delete removes it.
  await modal.getByRole('button', { name: 'Delete' }).nth(2).click()
  const confirm = page.getByRole('alertdialog', { name: 'Delete this prompt?' })
  await expect(confirm).toBeVisible()
  await confirm.getByRole('button', { name: 'Cancel' }).click()
  await expect(confirm).toBeHidden()
  await expect(modal.locator('.session-todo-row')).toHaveCount(3)

  await modal.getByRole('button', { name: 'Delete' }).nth(2).click()
  await expect(confirm).toBeVisible()
  await confirm.getByRole('button', { name: 'Delete' }).click()
  await expect(confirm).toBeHidden()
  await expect(modal.locator('.session-todo-row')).toHaveCount(2)
  await expect(modal.locator('.session-todo-status.saved')).toBeVisible()

  await modal.getByRole('button', { name: 'Close dialog' }).click()
  await expect(modal).toBeHidden()

  // Machines table now displays a quiet pending-prompt badge ONLY on "Billing API refactor" (not "Search indexer").
  await expect(page.locator('.session-todo-badge')).toHaveCount(1)
  const tableBadge = page.getByRole('button', { name: '2 pending prompts in Session TODO' })
  await expect(tableBadge).toBeVisible()
  await tableBadge.hover()
  await expect(page.getByRole('tooltip')).toContainText('2 pending prompts in Session TODO · Click to open')
  if (screenshotDir) {
    await mkdir(screenshotDir, { recursive: true })
    await page.screenshot({ path: join(screenshotDir, 'web-ui-pending-badge.png') })
  }

  // 2. Web Terminal: open Session TODO from the toolbar button next to Message.
  await page.goto(`/terminal?target=${target.id}&session=${session.id}`)
  await expect(page.locator('.xterm-rows')).toContainText('OUTPOST_FIXTURE_READY')

  // Web Terminal header displays the quiet pending-prompt badge next to the session name with tooltip on hover.
  const termBadge = page.locator('.terminal-title .session-todo-badge')
  await expect(termBadge).toHaveText('2')
  await termBadge.hover()
  await expect(page.getByRole('tooltip')).toContainText('2 pending prompts in Session TODO · Click or press')
  if (screenshotDir) {
    await mkdir(screenshotDir, { recursive: true })
    await page.screenshot({ path: join(screenshotDir, 'web-terminal-pending-badge.png') })
  }
  await page.mouse.move(0, 0)

  // Right-click context menu lists Session TODO alongside Message box with its shortcut hint.
  await page.locator('.terminal-surface').click({ button: 'right', position: { x: 160, y: 120 } })
  const menu = page.getByRole('menu', { name: 'Terminal actions' })
  await expect(menu.getByRole('menuitemcheckbox', { name: 'Message box' })).toBeVisible()
  const todoMenuItem = menu.getByRole('menuitemcheckbox', { name: 'Session TODO' })
  await expect(todoMenuItem).toBeVisible()
  await expect(todoMenuItem.locator('.terminal-menu-shortcut')).toHaveText(
    process.platform === 'darwin' ? '⌘⇧L' : 'Ctrl+Shift+L',
  )
  await page.keyboard.press('Escape')
  await expect(menu).toBeHidden()

  // Open Session TODO drawer via toolbar button right next to Message.
  const todoButton = page.getByRole('button', { name: 'Session TODO', exact: true })
  await todoButton.click()
  const drawer = page.getByRole('dialog', { name: /Session TODO/ })
  await expect(drawer).toBeVisible()

  // Persisted content loaded from server.
  await expect(drawer.getByRole('textbox', { name: 'Scratch pad' })).toHaveValue(
    /Keep webhook idempotency keys backwards compatible/,
  )
  await expect(drawer.getByRole('textbox', { name: 'Pending prompt 1' })).toHaveValue(
    'Run cargo test -p billing-api and summarize any failing webhook cases',
  )
  await expect(drawer.getByRole('textbox', { name: 'Pending prompt 2' })).toHaveValue(multiLinePrompt)

  if (screenshotDir) {
    // Capture Web Terminal TODO drawer cleanly, then capture with Delete Popconfirm open.
    await page.screenshot({ path: join(screenshotDir, 'web-terminal-todo.png') })
    await drawer.getByRole('button', { name: 'Delete' }).nth(1).click()
    await expect(page.getByRole('alertdialog', { name: 'Delete this prompt?' })).toBeVisible()
    await page.screenshot({ path: join(screenshotDir, 'web-terminal-todo-popconfirm.png') })
    await page.getByRole('alertdialog', { name: 'Delete this prompt?' }).getByRole('button', { name: 'Cancel' }).click()
  }

  // Click "Type In" on prompt 1 -> types into live PTY without pressing Enter, and closes drawer.
  const inputPath = join(session.rootDir, 'input.bin')
  const marker = 'Run cargo test -p billing-api and summarize any failing webhook cases'
  await drawer.getByRole('button', { name: 'Type In' }).first().click()
  await expect(drawer).toBeHidden()
  await expect(page.locator('.terminal-notice')).toContainText('Typed prompt into terminal')
  await expect.poll(async () => (await readFile(inputPath, 'latin1').catch(() => '')).includes(marker)).toBe(true)
  const raw = await readFile(inputPath, 'latin1')
  expect(raw.endsWith('\r')).toBe(false)

  // Prompt stays in the list until explicitly deleted.
  await todoButton.click()
  await expect(drawer.locator('.session-todo-row')).toHaveCount(2)
  await drawer.getByRole('button', { name: 'Close Session TODO' }).click()
  await expect(drawer).toBeHidden()

  // Keyboard shortcut (Ctrl+Shift+L on Linux/Windows, Cmd+Shift+L on macOS) toggles the drawer
  // from the focused terminal without leaking Ctrl+L to the PTY, and flushes pending edits on close.
  const todoShortcut = process.platform === 'darwin' ? 'Meta+Shift+KeyL' : 'Control+Shift+KeyL'
  const inputBeforeShortcut = await readFile(inputPath, 'latin1').catch(() => '')
  await page.locator('.terminal-surface').click()
  await page.keyboard.press(todoShortcut)
  await expect(drawer).toBeVisible()
  await expect(drawer.getByRole('textbox', { name: 'Scratch pad' })).toHaveValue(
    /Keep webhook idempotency keys backwards compatible/,
  )
  await drawer.getByRole('textbox', { name: 'Scratch pad' }).fill('Updated via keyboard shortcut toggle')
  // Immediately close via shortcut before the 500ms autosave debounce fires; unmount flushes it.
  const flushedSave = page.waitForResponse(
    res => res.url().endsWith('/todo') && res.request().method() === 'PUT' && res.status() === 200,
  )
  await page.keyboard.press(todoShortcut)
  await expect(drawer).toBeHidden()
  await flushedSave
  const inputAfterShortcut = await readFile(inputPath, 'latin1').catch(() => '')
  expect(inputAfterShortcut).toBe(inputBeforeShortcut)

  // Reopen via shortcut and verify the flushed edit persisted on the server.
  await page.keyboard.press(todoShortcut)
  await expect(drawer).toBeVisible()
  await expect(drawer.getByRole('textbox', { name: 'Scratch pad' })).toHaveValue('Updated via keyboard shortcut toggle')
  await page.keyboard.press(todoShortcut)
  await expect(drawer).toBeHidden()
})

test('session TODO in Chat types a pending prompt into the chat composer', async ({ page }) => {
  await addClaudeTarget(page, 'Chat TODO box')
  await page.getByRole('navigation', { name: 'Workspace tools' }).getByRole('link', { name: 'Chat' }).click()
  await newSession(page, 'CleanChat', '~/chat-clean-project')
  await newSession(page, 'TodoChat', '~/chat-todo-project')

  // Before any pending prompts exist, neither Chat sidebar nor header shows a badge.
  await expect(page.locator('.session-todo-badge')).toHaveCount(0)

  await page.getByRole('button', { name: 'Actions for TodoChat' }).click()
  await page.getByRole('menuitem', { name: 'Session TODO' }).click()

  const modal = page.getByRole('dialog', { name: /Session TODO/ })
  await expect(modal).toBeVisible()
  await modal.getByRole('button', { name: 'Add prompt', exact: true }).click()
  await modal.getByRole('textbox', { name: 'Pending prompt 1' }).fill('Summarize the current git diff')
  await modal.getByRole('button', { name: 'Type In' }).first().click()

  await expect(modal).toBeHidden()
  await expect(page.getByRole('textbox', { name: 'Message' })).toHaveValue('Summarize the current git diff')

  // Chat sidebar row and conversation header both show the quiet pending-prompt badge for TodoChat only.
  const headerBadge = page.locator('.conversation-heading .session-todo-badge')
  await expect(headerBadge).toHaveText('1')
  await expect(page.locator('.chat-row .session-todo-badge')).toHaveCount(1)
  await headerBadge.hover()
  await expect(page.getByRole('tooltip')).toContainText('1 pending prompt in Session TODO · Click or press')
  if (screenshotDir) {
    await mkdir(screenshotDir, { recursive: true })
    await page.screenshot({ path: join(screenshotDir, 'web-chat-pending-badge.png') })
  }
  await page.mouse.move(0, 0)

  // Keyboard shortcut toggles Session TODO dialog in Chat view as well.
  const todoShortcut = process.platform === 'darwin' ? 'Meta+Shift+KeyL' : 'Control+Shift+KeyL'
  await page.keyboard.press(todoShortcut)
  await expect(modal).toBeVisible()
  await page.keyboard.press(todoShortcut)
  await expect(modal).toBeHidden()
})
