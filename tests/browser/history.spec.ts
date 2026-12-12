import { expect, test, type Page } from './fixtures'

const machine = { id: 'lab', name: 'Build host', host: 'localhost' }
const hit = {
  cursor: 'build',
  role: 'tool',
  timestamp: '2026-12-12T12:00:00Z',
  machine,
  tool: 'codex',
  title: 'Desktop release',
  cwd: '/workspace/outpost',
  nativeSessionId: 'cd2a41df-93df-48dd-bd05-70b847fbb215',
  outpostSessionId: 'release',
  text: '构建完成 🚀 <img src=x> v42',
  snippetOffset: 3050,
  matchingMessages: 2,
  matchType: 'both',
  similarity: 0.867,
}
const other = {
  ...hit,
  cursor: 'other',
  matchType: 'semantic',
  title: 'Release notes',
  tool: 'claude',
  role: 'assistant',
  text: 'Updated the release notes.',
  snippetOffset: 0,
  matchingMessages: 1,
  outpostSessionId: undefined,
}
const earlier = { cursor: 'a', role: 'user', text: 'Please rebuild the desktop installer.' }
const later = { cursor: 'b', role: 'assistant', text: 'The package is ready for testing.' }

async function openHistory(page: Page) {
  await page.route('**/api/history/status', route =>
    route.fulfill({
      json: {
        coverage: { searchableChunks: 127, embeddedChunks: 127, pendingChunks: 0 },
        machines: [{ ...machine, warnings: [], indexing: false }],
      },
    }),
  )
  await page.goto('/')
  await page.getByRole('button', { name: 'History search' }).click()
  const dialog = page.getByRole('dialog', { name: 'History search' })
  await expect(dialog.getByRole('searchbox')).toBeFocused()
  return dialog
}

test('history search opens the matching turn and follows session, context and long message cursors', async ({
  page,
}) => {
  await page.route('**/api/history/search', async route => {
    const request = route.request()
    expect(request.method()).toBe('POST')
    const args = request.postDataJSON()
    expect(args.query).toBe('构建完成')
    if (args.sessionId) expect(args).toMatchObject({ machine: 'lab', sessionId: 'release', groupBy: 'message' })
    const results = args.offset ? [other] : args.sessionId ? [hit] : [hit, other]
    await route.fulfill({
      json: {
        results,
        semanticStatus: args.mode === 'mixed' ? 'used' : 'not_requested',
        nextOffset: args.offset || args.sessionId ? null : 10,
      },
    })
  })
  await page.route('**/api/history/context', route => {
    const { cursor, direction } = route.request().postDataJSON()
    if (direction === 'before' || direction === 'after') {
      expect(cursor).toBe(direction === 'before' ? 'a' : 'b')
      return route.fulfill({
        json: {
          messages: [
            {
              cursor: 'next',
              role: 'user',
              text: direction === 'before' ? 'Planning started' : 'Thanks for the update',
            },
          ],
        },
      })
    }
    if (cursor === 'other') return route.fulfill({ json: { messages: [other] } })
    return route.fulfill({
      json: {
        messages: [earlier, { ...hit, truncated: true, totalChars: 8000, text: 'First line of the job' }, later],
        beforeCursor: 'a',
        afterCursor: 'b',
      },
    })
  })
  await page.route('**/api/history/message', route => {
    const { cursor, offset } = route.request().postDataJSON()
    expect(cursor).toBe(hit.cursor)
    expect(offset).toBe(hit.snippetOffset + Array.from(hit.text).length)
    return route.fulfill({ json: { text: 'Checksum 67ac', nextOffset: null, totalChars: offset + 13 } })
  })
  const dialog = await openHistory(page)
  const input = dialog.getByRole('searchbox')
  await input.fill('构建完成')
  await input.press('Enter')
  const context = dialog.getByRole('region', { name: 'Conversation context' })
  await expect(context.getByText(earlier.text)).toBeVisible()
  await expect(context.getByText(later.text)).toBeVisible()
  await expect(context.locator('mark')).toHaveText('构建完成')
  await expect(context.locator('img')).toHaveCount(0)
  await expect(context.getByRole('link', { name: 'Open in Chat' })).toHaveAttribute(
    'href',
    '/chat?target=lab&session=release',
  )
  await context.getByRole('button', { name: 'Next part' }).click()
  await expect(context.getByText('Checksum 67ac')).toBeVisible()
  await context.getByRole('button', { name: 'Earlier messages' }).click()
  await expect(context.getByText('Planning started')).toBeVisible()
  await context.getByRole('button', { name: 'Back to match' }).click()
  await context.getByRole('button', { name: 'Later messages' }).click()
  await expect(context.getByText('Thanks for the update')).toBeVisible()
  await context.getByRole('button', { name: 'Back to match' }).click()
  await context.getByRole('button', { name: 'View 2 matches' }).click()
  await expect(dialog.getByText('1 message')).toBeVisible()
  await dialog.getByRole('button', { name: 'All sessions' }).click()
  await dialog.getByRole('button', { name: 'Next results' }).click()
  await expect(context.getByRole('heading', { name: other.title })).toBeVisible()
  await expect(context.getByText('Semantic match', { exact: true })).toBeVisible()
  await dialog.getByRole('button', { name: 'Index & settings' }).click()
  await expect(dialog.getByRole('strong').filter({ hasText: 'Build host' })).toBeVisible()
  await dialog.getByRole('button', { name: 'Back to search' }).click()
  await expect(input).toHaveValue('构建完成')
  await expect(context.getByRole('heading', { name: other.title })).toBeVisible()
  await dialog.getByRole('button', { name: 'Previous results' }).click()
  await expect(context.locator('mark')).toHaveText('构建完成')
  await dialog.getByRole('combobox', { name: 'Search mode' }).selectOption('keyword')
  await expect(dialog.getByRole('status').getByText('Keyword', { exact: true })).toBeVisible()
  await expect(page).not.toHaveURL(/history|构建/)
})

test('narrow screens can switch between the result list and transcript, handle errors and retry', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 780 })
  let failed = false
  await page.route('**/api/history/search', route => {
    if (!failed) {
      failed = true
      return route.fulfill({ status: 400, json: { message: 'Model is still indexing.' } })
    }
    const args = route.request().postDataJSON()
    expect(args).toMatchObject({
      query: 'C++ [index]',
      machine: 'lab',
      role: 'assistant',
      sort: 'newest',
      tool: 'claude',
      mode: 'substring',
    })
    return route.fulfill({
      json: {
        results: [{ ...other, matchType: 'text', similarity: undefined, text: 'Fixed C++ [index]' }],
        nextOffset: null,
        partial: true,
        semanticStatus: 'not_requested',
      },
    })
  })
  await page.route('**/api/history/context', route =>
    route.fulfill({ json: { messages: [{ ...other, text: 'Fixed C++ [index]' }] } }),
  )
  const dialog = await openHistory(page)
  for (const [name, value] of [
    ['Search mode', 'substring'],
    ['Machine', 'lab'],
    ['Agent', 'claude'],
    ['Role', 'assistant'],
    ['Sort results', 'newest'],
  ]) {
    await dialog.getByRole('combobox', { name }).selectOption(value)
  }
  await dialog.getByRole('searchbox').fill('C++ [index]')
  await dialog.getByRole('button', { name: 'Search', exact: true }).click()
  await expect(dialog.getByRole('alert')).toContainText('Model is still indexing')
  await dialog.getByRole('button', { name: 'Retry' }).click()
  const results = dialog.getByRole('region', { name: 'Search results' })
  await expect(dialog.getByText('Index incomplete')).toBeVisible()
  await results.getByRole('button', { name: /Release notes/ }).click()
  const context = dialog.getByRole('region', { name: 'Conversation context' })
  await expect(context.locator('mark')).toHaveText('C++ [index]')
  await expect(results).toBeHidden()
  expect(await dialog.evaluate(el => el.scrollWidth <= el.clientWidth)).toBe(true)
  await dialog.getByRole('button', { name: 'Results', exact: true }).click()
  await expect(results).toBeVisible()
  await dialog.getByRole('searchbox').clear()
  await expect(dialog.getByText('Find a past conversation')).toBeVisible()
})
