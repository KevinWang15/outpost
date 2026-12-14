import { readFileSync } from 'node:fs'
import { randomUUID } from 'node:crypto'
import { readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { expect, test, type Page } from './fixtures'
import type { Session, Target } from '../../shared/model'

const bytes = readFileSync('public/favicon-32x32.png')

async function openSession(page: Page, tool: 'claude' | 'kimi' = 'claude') {
  const headers = { 'x-outpost-request': '1' }
  const id = randomUUID()
  const targetResponse = await page.request.post('/api/targets', {
    headers,
    data: { kind: 'local', name: `Image target ${id}` },
  })
  expect(targetResponse.status()).toBe(201)
  const target: Target = await targetResponse.json()
  const response = await page.request.post(`/api/targets/${target.id}/sessions`, {
    headers,
    data: { name: `Images ${id}`, rootDir: `~/images-${id}`, tool, createDirectory: true },
  })
  expect(response.status()).toBe(201)
  const session: Session = await response.json()
  await writeFile(join(session.rootDir, 'capture-input'), '')
  await page.goto(`/terminal?target=${target.id}&session=${session.id}`)
  await expect(page.getByRole('status', { name: 'Connected', exact: true })).toBeVisible()
  await expect(page.locator('.xterm-rows')).toContainText('OUTPOST_FIXTURE_READY')
  return session
}

async function gesture(
  page: Page,
  kind: 'paste' | 'drop',
  files: { type: string; name: string; data?: number[] }[] = [{ type: 'image/png', name: 'screen.png' }],
) {
  return page.locator('.xterm').evaluate(
    (element, { kind, files, bytes }) => {
      const transfer = new DataTransfer()
      for (const file of files)
        transfer.items.add(new File([new Uint8Array(file.data ?? bytes)], file.name, { type: file.type }))
      const event =
        kind === 'paste'
          ? new ClipboardEvent('paste', { bubbles: true, cancelable: true, clipboardData: transfer })
          : new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: transfer })
      element.dispatchEvent(event)
      return event.defaultPrevented
    },
    { kind, files, bytes: [...bytes] },
  )
}

test(`Web terminal: picker, clipboard paste and drop deliver exact pixels through one native paste`, async ({
  page,
}) => {
  const errors: string[] = []
  page.on('pageerror', error => errors.push(error.message))
  const session = await openSession(page)
  const originalSize = await page.locator('.xterm-screen').boundingBox()
  const input = () => readFile(join(session.rootDir, 'input.bin'), 'utf8').catch(() => '')
  for (const kind of ['picker', 'paste', 'drop'] as const) {
    const before = await input()
    if (kind === 'picker')
      await page.locator('input[type=file]').setInputFiles({ name: 'screen.png', mimeType: 'image/png', buffer: bytes })
    else expect(await gesture(page, kind)).toBe(true)
    // A drop asks first; the image is attached as a paste would.
    if (kind === 'drop') await page.getByRole('menuitem', { name: 'Attach the image' }).click()
    await expect.poll(async () => (await input()).slice(before.length)).toBe('\x16')
    await expect.poll(() => readFile(join(session.rootDir, 'clipboard.png')).catch(() => null)).toEqual(bytes)
    expect(await page.locator('.xterm-screen').boundingBox()).toEqual(originalSize)
  }
  expect(errors).toEqual([])
})

test('the explicit file path action inserts a readable path without pressing Enter', async ({ page }) => {
  const session = await openSession(page)
  await page.evaluate(
    pixels => {
      const blob = new Blob([new Uint8Array(pixels)], { type: 'image/png' })
      Object.defineProperty(navigator.clipboard, 'read', {
        value: async () => [new ClipboardItem({ 'image/png': blob })],
      })
    },
    [...bytes],
  )
  await page.locator('.xterm-screen').click({ button: 'right' })
  await page.getByRole('menuitem', { name: 'Paste image as file path' }).click()
  const capture = () => readFile(join(session.rootDir, 'input.bin'), 'utf8').catch(() => '')
  await expect.poll(capture).toContain('.png')
  const inserted = (await capture()).replaceAll('\x1b[200~', '').replaceAll('\x1b[201~', '')
  expect(inserted).toMatch(/^\/[^\r\n]+\.png$/)
  expect(await readFile(inserted)).toEqual(bytes)
})

test('a drop asks first: other files and several images offer only the upload, and nothing is sent', async ({
  page,
}) => {
  let uploads = 0
  page.on('request', request => {
    if (request.url().endsWith('/uploads')) uploads++
  })
  page.on('websocket', socket =>
    socket.on('framesent', ({ payload }) => {
      const type = typeof payload === 'string' ? JSON.parse(payload).type : ''
      if (type === 'image-write' || type === 'file-write') uploads++
    }),
  )
  const session = await openSession(page)
  const url = page.url()
  const menu = page.getByRole('menu', { name: 'Dropped files' })
  expect(await gesture(page, 'drop', [{ name: 'document.txt', type: 'text/plain' }])).toBe(true)
  await expect(menu.getByRole('menuitem', { name: /^Upload to .+ and paste its path/ })).toBeVisible()
  await expect(menu.getByRole('menuitem', { name: 'Attach the image' })).toHaveCount(0)
  await page.keyboard.press('Escape')
  await expect(menu).toBeHidden()
  expect(
    await gesture(page, 'drop', [
      { name: 'a.png', type: 'image/png' },
      { name: 'b.png', type: 'image/png' },
    ]),
  ).toBe(true)
  await expect(menu.getByRole('menuitem', { name: /^Upload 2 files to .+ and paste their paths/ })).toBeVisible()
  await expect(menu.getByRole('menuitem', { name: 'Attach the image' })).toHaveCount(0)
  await page.keyboard.press('Escape')
  await page
    .locator('input[type=file]')
    .setInputFiles({ name: 'empty.png', mimeType: 'image/png', buffer: Buffer.alloc(0) })
  await expect(page.getByRole('status').filter({ hasText: 'Images must be between' })).toBeVisible()
  expect(uploads).toBe(0)
  expect(page.url()).toBe(url)
  expect(await readFile(join(session.rootDir, 'input.bin')).catch(() => Buffer.alloc(0))).toHaveLength(0)
})

test('upload progress leaves the viewport and live typing intact, and a second image is not queued', async ({
  page,
}) => {
  let release!: () => void
  const gate = new Promise<void>(resolve => {
    release = resolve
  })
  let uploads = 0
  await page.routeWebSocket(/\/api\/terminal\?/, socket => {
    const server = socket.connectToServer()
    socket.onMessage(async frame => {
      if (typeof frame === 'string' && JSON.parse(frame).type === 'image-write') {
        uploads++
        await gate
      }
      server.send(frame)
    })
  })
  const session = await openSession(page)
  const size = await page.locator('.xterm-screen').boundingBox()
  try {
    await gesture(page, 'paste')
    await expect(page.getByRole('status').filter({ hasText: 'Uploading image' })).toBeVisible()
    expect(await page.locator('.xterm-screen').boundingBox()).toEqual(size)
    await page.getByRole('textbox', { name: 'Terminal input' }).pressSequentially('typing-during-upload')
    await expect
      .poll(() =>
        readFile(join(session.rootDir, 'input.bin'), 'utf8').catch(error => {
          if ((error as NodeJS.ErrnoException).code === 'ENOENT') return ''
          throw error
        }),
      )
      .toBe('typing-during-upload')
    await gesture(page, 'paste')
    await expect(page.getByRole('status').filter({ hasText: 'An image is already' })).toBeVisible()
    expect(uploads).toBe(1)
  } finally {
    release()
  }
  await expect(page.getByRole('status').filter({ hasText: 'Image attached' })).toBeVisible()
  expect(await page.locator('.xterm-screen').boundingBox()).toEqual(size)
  expect(uploads).toBe(1)
})

test('a dropped file uploads to the machine and its path is pasted there', async ({ page }) => {
  const session = await openSession(page)
  const data = [...Buffer.from('quarter,total\nq4,42\n')]
  await gesture(page, 'drop', [{ name: 'Quarterly report.csv', type: 'text/csv', data }])
  const upload = page.getByRole('menuitem', { name: /^Upload to .+ and paste its path/ })
  await expect(upload).toContainText(`${data.length} B`)
  await upload.click()
  const capture = () => readFile(join(session.rootDir, 'input.bin'), 'utf8').catch(() => '')
  await expect.poll(capture).toContain('Quarterly report.csv')
  const pasted = (await capture()).replaceAll('\x1b[200~', '').replaceAll('\x1b[201~', '')
  // One shell word, quoted as a shell reads it; the test home itself holds a quote.
  const path = /^'(.+)' $/.exec(pasted)?.[1]?.replaceAll(`'\\''`, `'`)
  expect(path, pasted).toMatch(/\/Quarterly report\.csv$/)
  expect([...(await readFile(path!))]).toEqual(data)
  await expect(page.getByRole('status', { name: 'Upload progress' })).toBeHidden()
})

test('a machine without streamed terminal uploads still accepts empty and multi-chunk files', async ({ page }) => {
  const session = await openSession(page)
  await page.route('**/uploads', route => route.fulfill({ json: { transport: 'terminal' } }))
  await page.locator('.xterm').evaluate(element => {
    const transfer = new DataTransfer()
    transfer.items.add(new File([], 'empty file.bin'))
    transfer.items.add(new File([new Uint8Array(400_000).fill(9), 'end'], 'multiple chunks.bin'))
    element.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: transfer }))
  })
  await page.getByRole('menuitem', { name: /^Upload 2 files/ }).click()
  const input = () => readFile(join(session.rootDir, 'input.bin'), 'utf8').catch(() => '')
  await expect.poll(input).toContain('chunks.bin')
  const paths = (await input()).replaceAll('\x1b[200~', '').replaceAll('\x1b[201~', '').trim().slice(1, -1).split("' '")
  expect(paths).toHaveLength(2)
  const [empty, chunks] = await Promise.all(paths.map(path => readFile(path.replaceAll(`'\\''`, `'`))))
  expect(empty.length).toBe(0)
  expect(chunks.equals(Buffer.concat([Buffer.alloc(400_000, 9), Buffer.from('end')]))).toBe(true)
})

test('an upload shows its progress while the terminal stays usable, and Cancel stops it', async ({ page }) => {
  let release!: () => void
  const gate = new Promise<void>(resolve => {
    release = resolve
  })
  await page.route('**/uploads/*?offset=*', async route => {
    await gate
    await route.abort()
  })
  const session = await openSession(page)
  const sending = page.waitForRequest(r => r.method() === 'PUT' && r.url().includes('/uploads/'))
  await gesture(page, 'drop', [
    { name: 'big.bin', type: 'application/octet-stream', data: [...Buffer.alloc(300_000, 7)] },
  ])
  await page.getByRole('menuitem', { name: /^Upload to/ }).click()
  const url = (await sending).url().split('?')[0]
  const progress = page.getByRole('status', { name: 'Upload progress' })
  await expect(progress).toContainText('Uploading big.bin')
  await page.getByRole('textbox', { name: 'Terminal input' }).pressSequentially('typing-during-upload')
  await expect
    .poll(() => readFile(join(session.rootDir, 'input.bin'), 'utf8').catch(() => ''))
    .toBe('typing-during-upload')
  const removed = page.waitForResponse(r => r.url() === url && r.request().method() === 'DELETE')
  await progress.getByRole('button', { name: 'Cancel upload' }).click()
  release()
  expect((await removed).status()).toBe(204)
  await expect(progress).toBeHidden()
  expect(await readFile(join(session.rootDir, 'input.bin'), 'utf8')).toBe('typing-during-upload')
  await expect(page.getByRole('button', { name: /Session files/ })).toHaveCount(0)
})

test('an empty file can commit, and a failed second file rolls back the whole batch', async ({ page }) => {
  const session = await openSession(page)
  const target = new URL(page.url()).searchParams.get('target')
  const files = `/api/targets/${target}/sessions/${session.id}/files`
  let requests = 0
  await page.route('**/uploads/*?offset=*', async route => {
    if (++requests === 1) {
      const result = await route.fetch()
      expect((await result.json()).stored.file.size).toBe(0)
      return route.fulfill({ response: result })
    }
    await route.fulfill({ status: 409, json: { message: 'Test upload rejected' } })
  })
  await gesture(page, 'drop', [
    { name: 'empty.bin', type: 'application/octet-stream', data: [] },
    { name: 'second.bin', type: 'application/octet-stream', data: [1] },
  ])
  await page.getByRole('menuitem', { name: /^Upload 2 files/ }).click()
  await expect(page.getByRole('alertdialog')).toContainText('Test upload rejected')
  expect(requests).toBe(2)
  expect(await (await page.request.get(files)).json()).toEqual([])
  expect(await readFile(join(session.rootDir, 'input.bin'), 'utf8').catch(() => '')).toBe('')
})

test('a lost final upload response retries just that part and pastes one path', async ({ page }) => {
  const session = await openSession(page)
  const parts: number[] = []
  await page.route('**/uploads/*?offset=*', async route => {
    const offset = Number(new URL(route.request().url()).searchParams.get('offset'))
    parts.push(offset)
    // Lose the acknowledgement after a real machine commit.
    if (parts.length === 2) {
      const response = await route.fetch()
      expect(response.status()).toBe(200)
      return route.abort('connectionreset')
    }
    return route.continue()
  })
  await page.locator('.xterm').evaluate(element => {
    const transfer = new DataTransfer()
    transfer.items.add(new File([new Uint8Array(4 * 1024 * 1024).fill(9), 'end'], 'resume.bin'))
    element.dispatchEvent(new DragEvent('drop', { bubbles: true, cancelable: true, dataTransfer: transfer }))
  })
  await page.getByRole('menuitem', { name: /^Upload to/ }).click()
  const input = () => readFile(join(session.rootDir, 'input.bin'), 'utf8').catch(() => '')
  await expect.poll(input).toContain('resume.bin')
  expect(parts).toEqual([0, 4 * 1024 * 1024, 4 * 1024 * 1024])
  expect((await input()).match(/resume[.]bin/g)).toHaveLength(1)
  await expect(page.getByRole('button', { name: 'Session files (1)' })).toBeVisible()
  const sessionRoot = '/api/targets/' + new URL(page.url()).searchParams.get('target') + '/sessions/' + session.id
  const [stored] = await (await page.request.get(sessionRoot + '/files')).json()
  expect(stored.source).toBe('uploaded')
  const content = await (await page.request.get(sessionRoot + '/files/' + stored.id)).body()
  expect(content.equals(Buffer.concat([Buffer.alloc(4 * 1024 * 1024, 9), Buffer.from('end')]))).toBe(true)
})

test('a completed upload never pastes into a reconnected terminal', async ({ page }) => {
  let disconnect!: () => Promise<void>
  let opens = 0
  await page.routeWebSocket(/\/api\/terminal\?/, socket => {
    socket.connectToServer()
    opens++
    disconnect = () => socket.close({ code: 1012 })
  })
  const session = await openSession(page)
  await page.route('**/uploads/*?offset=*', async route => {
    const response = await route.fetch()
    await disconnect()
    await expect.poll(() => opens).toBe(2)
    await expect(page.getByRole('status', { name: 'Connected', exact: true })).toBeVisible()
    await route.fulfill({ response })
  })
  await gesture(page, 'drop', [{ name: 'reconnect.txt', type: 'text/plain' }])
  await page.getByRole('menuitem', { name: /^Upload to/ }).click()
  await expect(page.getByText(/Upload complete. The terminal connection changed/)).toBeVisible()
  await expect(page.getByRole('button', { name: 'Session files (1)' })).toBeVisible()
  expect(await readFile(join(session.rootDir, 'input.bin'), 'utf8').catch(() => '')).toBe('')
})

test('an inline image a program shows can be opened in the image viewer', async ({ page }) => {
  const session = await openSession(page)
  // 8 cells wide; the fixture reserves 3 rows for it, as Kimi Code does.
  const picture = readFileSync('public/outpost-256.png')
  await writeFile(join(session.rootDir, 'inline.png'), picture)
  await page.locator('.xterm-helper-textarea').focus()
  await page.keyboard.type('show-image')
  await page.keyboard.press('Enter')
  await expect(page.locator('.xterm-rows')).toContainText('AFTER-IMAGE')
  // The image takes the 3 rows above the line after it. Hovering it once it has
  // loaded shows that it opens.
  const row = await page
    .locator('.xterm-rows > div')
    .evaluateAll(rows => rows.findIndex(row => row.textContent?.includes('AFTER-IMAGE')))
  const screen = (await page.locator('.xterm-screen').boundingBox())!
  const cell = screen.height / (await page.locator('.xterm-rows > div').count())
  const imageTop = screen.y + (row - 3) * cell
  await page.mouse.move(screen.x + 20, imageTop + cell / 2)
  await expect(page.locator('.xterm-screen')).toHaveCSS('cursor', 'zoom-in')
  await page.mouse.click(screen.x + 20, imageTop + cell / 2)
  const viewer = page.getByRole('dialog', { name: 'Image viewer' })
  await expect(viewer).toBeVisible()
  await expect(viewer).toContainText('Image from the terminal')
  await expect(viewer).toContainText('256 × 256')
  const shown = await viewer.locator('img').evaluate(img => (img as HTMLImageElement).naturalWidth)
  expect(shown).toBe(256)
  await page.keyboard.press('Escape')
  await expect(viewer).toBeHidden()
  // Dragging across the image still selects instead.
  await page.mouse.move(screen.x + 5, imageTop + cell / 2)
  await page.mouse.down()
  await page.mouse.move(screen.x + 200, imageTop + cell * 1.5, { steps: 5 })
  await page.mouse.up()
  await expect(viewer).toBeHidden()
})

test('a managed Kimi terminal selects Kitty and its preview survives reconnecting', async ({ page }) => {
  const session = await openSession(page, 'kimi')
  expect(JSON.parse(await readFile(join(session.rootDir, 'heartbeat.json'), 'utf8')).imageProtocol).toBe('kitty')
  await writeFile(join(session.rootDir, 'inline.png'), readFileSync('public/outpost-256.png'))
  const enter = async (command: string) => {
    await page.locator('.xterm-helper-textarea').focus()
    await page.keyboard.type(command)
    await page.keyboard.press('Enter')
  }
  const overlay = page.locator('.terminal-inline-images')
  const pixels = () =>
    overlay.evaluate(canvas => {
      const { width, height } = canvas as HTMLCanvasElement
      return (canvas as HTMLCanvasElement).getContext('2d')!.getImageData(0, 0, width, height).data.some(Boolean)
    })
  await enter('show-kitty')
  await expect(page.locator('.xterm-rows')).toContainText('[Image #1]')
  await expect.poll(pixels).toBe(true)
  await page.reload()
  await expect(page.getByRole('status', { name: 'Connected', exact: true })).toBeVisible()
  await expect(page.locator('.xterm-rows')).toContainText('[Image #1]')
  await expect.poll(pixels).toBe(true)
  const screen = (await page.locator('.xterm-screen').boundingBox())!
  const cell = screen.height / (await page.locator('.xterm-rows > div').count())
  await page.mouse.click(screen.x + 20, screen.y + 1.5 * cell)
  const viewer = page.getByRole('dialog', { name: 'Image viewer' })
  await expect(viewer).toContainText('256 × 256')
  await page.keyboard.press('Escape')
  await enter('hide-kitty')
  await expect(page.locator('.xterm-rows')).toContainText('REMOVED')
  await expect.poll(pixels).toBe(false)
})

test('Kimi main-screen Kitty images render full height after EL 2K scroll-in and stay visible in scrollback', async ({
  page,
}) => {
  const session = await openSession(page, 'kimi')
  await writeFile(join(session.rootDir, 'inline.png'), readFileSync('public/outpost-256.png'))
  const enter = async (command: string) => {
    await page.locator('.xterm-helper-textarea').focus()
    await page.keyboard.type(command)
    await page.keyboard.press('Enter')
  }
  const overlay = page.locator('.terminal-inline-images')
  const bandHasPixels = (yStartFrac: number, yEndFrac: number) =>
    overlay.evaluate(
      (canvas, { yStartFrac, yEndFrac }) => {
        const el = canvas as HTMLCanvasElement
        if (!el.width || !el.height) return false
        const y0 = Math.max(0, Math.floor(el.height * yStartFrac))
        const y1 = Math.min(el.height, Math.ceil(el.height * yEndFrac))
        if (y1 <= y0) return false
        const data = el.getContext('2d')!.getImageData(0, y0, el.width, y1 - y0).data
        for (let i = 3; i < data.length; i += 4) if (data[i]! > 0) return true
        return false
      },
      { yStartFrac, yEndFrac },
    )

  await enter('show-kitty-main')
  await expect(page.locator('.xterm-rows')).toContainText('AFTER-KIMI-MAIN')

  const rowCount = await page.locator('.xterm-rows > div').count()
  const afterRow = await page
    .locator('.xterm-rows > div')
    .evaluateAll(rows => rows.findIndex(row => row.textContent?.includes('AFTER-KIMI-MAIN')))
  expect(afterRow).toBeGreaterThanOrEqual(6)

  // Both top half (rows 0..2) and bottom half (rows 3..5) must render pixels without resizing.
  await expect.poll(() => bandHasPixels((afterRow - 6) / rowCount, (afterRow - 3) / rowCount)).toBe(true)
  await expect.poll(() => bandHasPixels((afterRow - 3) / rowCount, afterRow / rowCount)).toBe(true)

  // Clicking the projected bottom half opens the full image viewer.
  const screen = (await page.locator('.xterm-screen').boundingBox())!
  const cellHeight = screen.height / rowCount
  const cellWidth = screen.width / 80
  await page.mouse.click(screen.x + 4 * cellWidth, screen.y + (afterRow - 1.5) * cellHeight)
  const viewer = page.getByRole('dialog', { name: 'Image viewer' })
  await expect(viewer).toContainText('256 × 256')
  await page.keyboard.press('Escape')
  await expect(viewer).toBeHidden()

  // Push the image completely into scrollback and emit d=A (visible-only clear);
  // scrolling up must keep showing the full image in scrollback.
  await enter('scroll-kitty-main')
  await expect(page.locator('.xterm-rows')).toContainText('SCROLLED-OFF-SCREEN')
  await expect(page.locator('.xterm-rows')).not.toContainText('AFTER-KIMI-MAIN')
  await expect.poll(() => bandHasPixels(0, 1)).toBe(false)

  // Scroll up with the mouse wheel until AFTER-KIMI-MAIN and the 6-row image above it are in view.
  await page.mouse.move(screen.x + screen.width / 2, screen.y + screen.height / 2)
  for (let i = 0; i < 30; i++) {
    await page.mouse.wheel(0, -600)
    const idx = await page
      .locator('.xterm-rows > div')
      .evaluateAll(rows => rows.findIndex(row => row.textContent?.includes('AFTER-KIMI-MAIN')))
    if (idx >= 10) break
  }
  await expect(page.locator('.xterm-rows')).toContainText('AFTER-KIMI-MAIN')
  await expect.poll(() => bandHasPixels(0, 1)).toBe(true)

  // Also verify the image in scrollback stays interactive (opens viewer on click).
  const scrolledAfterRow = await page
    .locator('.xterm-rows > div')
    .evaluateAll(rows => rows.findIndex(row => row.textContent?.includes('AFTER-KIMI-MAIN')))
  expect(scrolledAfterRow).toBeGreaterThanOrEqual(6)
  await expect
    .poll(() => bandHasPixels((scrolledAfterRow - 6) / rowCount, (scrolledAfterRow - 3) / rowCount))
    .toBe(true)
  await expect.poll(() => bandHasPixels((scrolledAfterRow - 3) / rowCount, scrolledAfterRow / rowCount)).toBe(true)
  await page.mouse.click(screen.x + 4 * cellWidth, screen.y + (scrolledAfterRow - 1.5) * cellHeight)
  await expect(viewer).toContainText('256 × 256')
  await page.keyboard.press('Escape')
})

test('an uploaded page and Markdown file preview in the session file viewer', async ({ page }) => {
  await openSession(page)
  const upload = async (name: string, type: string, text: string) => {
    await gesture(page, 'drop', [{ name, type, data: [...Buffer.from(text)] }])
    await page.getByRole('menuitem', { name: /^Upload to .+ and paste its path/ }).click()
    await expect(page.getByRole('status', { name: 'Upload progress' })).toBeHidden()
  }
  await upload('notes.md', 'text/markdown', '# Release notes\n\n- **Faster** previews\n')
  await upload(
    'report.html',
    'text/html',
    '<!doctype html><title>Report</title><h1>Quarterly</h1><p id="storage"></p>' +
      '<script>try { localStorage.length; storage.textContent = "readable" } catch { storage.textContent = "isolated" }</script>',
  )
  await page.getByRole('button', { name: 'Session files (2)' }).click()
  const save = page.waitForEvent('download')
  await page.getByRole('button', { name: 'Download notes.md' }).click()
  const download = await save
  expect(download.url()).toContain('/api/targets/')
  expect(download.suggestedFilename()).toBe('notes.md')
  expect(await readFile(await download.path(), 'utf8')).toBe('# Release notes\n\n- **Faster** previews\n')
  await page.getByTitle('View notes.md').click()
  const viewer = page.getByRole('dialog', { name: 'Session file viewer' })
  await expect(viewer.getByRole('heading', { name: 'Release notes' })).toBeVisible()
  await expect(viewer.locator('.file-viewer-markdown strong')).toHaveText('Faster')
  await viewer.getByRole('button', { name: 'Next file' }).click()
  await expect(viewer).toContainText('report.html')
  // The page runs its scripts with an opaque origin: Outpost's storage is out of its reach.
  const frame = viewer.frameLocator('iframe.file-viewer-page')
  await expect(frame.getByRole('heading', { name: 'Quarterly' })).toBeVisible()
  await expect(frame.locator('#storage')).toHaveText('isolated')
  const loaded = page.frames().find(f => f.url().includes('/api/file-views/'))!
  expect(await loaded.evaluate(() => [self.origin, document.querySelector('base')?.target])).toEqual(['null', '_blank'])
})

test('image quality persists and Auto prepares a smaller copy before the upload limit is checked', async ({ page }) => {
  const session = await openSession(page)
  const quality = async () => {
    await page.locator('.xterm-screen').click({ button: 'right' })
    await page.getByRole('menuitem', { name: 'Image paste quality' }).hover()
  }
  await quality()
  await expect(page.getByRole('menuitemradio', { name: 'Auto' })).toBeChecked()
  await page.getByRole('menuitemradio', { name: 'Original' }).click()
  await page.reload()
  await expect(page.getByRole('status', { name: 'Connected', exact: true })).toBeVisible()
  await quality()
  await expect(page.getByRole('menuitemradio', { name: 'Original' })).toBeChecked()
  await page.getByRole('menuitemradio', { name: 'Original' }).click()
  // Pad a valid PNG past the wire limit. Use the path action to inspect the
  // machine-side copy without writing to the system pasteboard.
  await page.evaluate(
    pixels => {
      const blob = new Blob([new Uint8Array(pixels), new Uint8Array(16 * 1024 * 1024)], { type: 'image/png' })
      Object.defineProperty(navigator.clipboard, 'read', {
        value: async () => [new ClipboardItem({ 'image/png': blob })],
      })
    },
    [...bytes],
  )
  const paste = async () => {
    await page.locator('.xterm-screen').click({ button: 'right' })
    await page.getByRole('menuitem', { name: 'Paste image as file path' }).click()
  }
  await paste()
  await expect(page.getByRole('status').filter({ hasText: 'original exceeds' })).toBeVisible()
  await quality()
  await page.getByRole('menuitemradio', { name: 'Auto' }).click()
  await paste()
  const capture = () => readFile(join(session.rootDir, 'input.bin'), 'utf8').catch(() => '')
  await expect.poll(capture).toContain('.png')
  const path = (await capture()).replaceAll('\x1b[200~', '').replaceAll('\x1b[201~', '')
  const saved = await readFile(path)
  expect(saved.length).toBeLessThan(65536)
  expect(saved.subarray(0, 24)).toEqual(bytes.subarray(0, 24))
})
