// Run against npm run dev:mobile. The preview has its own WASM toolchain and server.
import { test } from 'node:test'
import { chromium, expect } from '@playwright/test'
import sharp from 'sharp'

async function pullSessions(page, distance, { x, y } = { x: 0, y: 0 }) {
  await page.mouse.move(x + 160, y + 230)
  await page.mouse.down()
  await page.mouse.move(x + 160, y + 230 + distance, { steps: 12 })
}

async function paste(page, text) {
  await page.evaluate(value => navigator.clipboard.writeText(value), text)
  await page.keyboard.press('Control+v')
}

test('interactive files run in an isolated frame that is cleared on close', async t => {
  const browser = await chromium.launch({ args: ['--enable-unsafe-swiftshader'] })
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 390, height: 844 } })
  await page.goto('http://127.0.0.1:5180/phone.html?screen=sessions')
  await expect(page.locator('#loading')).toHaveCount(0)
  await page.evaluate(() =>
    globalThis.outpostPhone.preview(`<button onclick="this.textContent = self.origin">Show origin</button>`),
  )
  const viewer = page.getByRole('dialog', { name: 'Visualization' })
  const button = viewer.frameLocator('iframe').getByRole('button')
  await button.click()
  await expect(button).toHaveText('null')
  await viewer.getByRole('button', { name: 'Done' }).click()
  await expect(viewer).toBeHidden()
  await expect(page.locator('#visualization iframe')).not.toHaveAttribute('srcdoc')
})

test('Working spins, Idle stays still and only a tap or a full pull refreshes Sessions', async t => {
  const browser = await chromium.launch({ args: ['--enable-unsafe-swiftshader'] })
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 390, height: 844 } })
  await page.goto('http://127.0.0.1:5180/phone.html?screen=sessions')
  await expect(page.locator('#loading')).toHaveCount(0)
  // Compare just the icon pixels in the fixed Sessions sample.
  const frame = async () => {
    const png = await page.screenshot()
    const icon = (left, top) => sharp(png).extract({ left, top, width: 20, height: 20 }).raw().toBuffer()
    return { working: await icon(76, 234), idle: await icon(76, 634), refresh: await icon(296, 28) }
  }
  await expect.poll(async () => (await frame()).idle.some(value => value > 80 && value < 250)).toBe(true)
  const first = await frame()
  await expect.poll(async () => (await frame()).working.equals(first.working)).toBe(false)
  const next = await frame()
  expect(next.idle.equals(first.idle)).toBe(true)
  expect(next.refresh.equals(first.refresh)).toBe(true)
  await page.mouse.click(306, 38)
  const atRest = async () => (await frame()).refresh.equals(first.refresh)
  await expect.poll(atRest, { intervals: [50] }).toBe(false)
  await expect.poll(atRest).toBe(true)

  await pullSessions(page, 44)
  await page.mouse.up()
  await page.waitForTimeout(240)
  expect(await atRest()).toBe(true)

  await pullSessions(page, 128)
  // A long pause with the finger down must keep the pull armed.
  await page.waitForTimeout(650)
  expect(await atRest()).toBe(true)
  await page.mouse.up()
  await expect.poll(atRest, { intervals: [50] }).toBe(false)
  await expect.poll(atRest).toBe(true)
})

test('mouse drags scroll the terminal and a tap opens direct input with paste review', async t => {
  const browser = await chromium.launch({ args: ['--enable-unsafe-swiftshader'] })
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 390, height: 844 }, permissions: ['clipboard-write'] })
  const errors = []
  page.on('pageerror', error => errors.push(error.message))
  await page.goto('http://127.0.0.1:5180/phone.html?screen=terminal')
  await expect(page.locator('#loading')).toHaveCount(0)
  const keyboard = page.getByRole('group', { name: 'System keyboard' })

  // The blue inline image near the prompt moves off the canvas as we
  // pull down to read earlier lines. Check the movement before release.
  const logoVisible = async () => {
    const clip = { x: 12, y: 80, width: 50, height: 680 }
    const { channels } = await sharp(await page.screenshot({ clip })).stats()
    return channels[2].mean - channels[0].mean > 3
  }
  await expect.poll(logoVisible, { timeout: 15000 }).toBe(true)
  await page.mouse.move(180, 180)
  await page.mouse.down()
  await page.mouse.move(180, 460, { steps: 15 })
  await expect.poll(logoVisible).toBe(false)
  await page.mouse.up()
  await expect(keyboard).toBeHidden()
  await page.mouse.down()
  await page.mouse.move(180, 90, { steps: 18 })
  // Hold still before lifting. A tap during a fling stops it.
  await page.waitForTimeout(100)
  await page.mouse.up()
  await expect.poll(logoVisible).toBe(true)
  await expect(keyboard).toBeHidden()
  await page.mouse.click(180, 400)
  await expect(keyboard).toBeVisible()
  // Even a lone pasted newline opens Compose on an unbracketed terminal.
  const input = page.locator('textarea[inputmode="text"]')
  await paste(page, '\n')
  await expect(input).toHaveValue('\n')
  await page.keyboard.press('Control+a')
  await paste(page, '你好\nsecond line')
  await expect(input).toHaveValue('你好\nsecond line')
  await keyboard.getByRole('button', { name: 'a', exact: true }).click()
  await expect(input).toHaveValue('你好\nsecond linea')
  expect(errors).toEqual([])
})

test('the simulated keyboard follows GPUI focus and leaves the draft visible', async t => {
  const browser = await chromium.launch({ args: ['--enable-unsafe-swiftshader'] })
  t.after(() => browser.close())
  const page = await browser.newPage({ viewport: { width: 1200, height: 1040 }, hasTouch: true })
  const errors = []
  page.on('pageerror', error => errors.push(error.message))
  page.on('request', request => {
    if (new URL(request.url()).pathname.startsWith('/api/')) errors.push('Offline scene contacted the server')
  })
  await page.goto('http://127.0.0.1:5180/?screen=compose')
  const phone = page.frameLocator('iframe')
  const keyboard = phone.getByRole('group', { name: 'System keyboard' })
  const editor = phone.locator('textarea')
  const tap = name => keyboard.getByRole('button', { name, exact: true }).tap()
  await expect(keyboard).toBeVisible({ timeout: 15000 })
  await tap('Shift')
  await tap('H')
  await tap('i')
  await tap('Backspace')
  await expect(editor).toHaveValue('H')

  const mode = page.getByLabel('System keyboard')
  await mode.focus()
  await mode.selectOption('hardware')
  await expect(keyboard).toBeHidden()
  await page.keyboard.type('ello')
  await expect(editor).toHaveValue('Hello')
  await mode.selectOption('tall')
  await page.getByLabel('Rotate').click()
  await tap('Return')
  await tap('a')
  await expect(editor).toHaveValue('Hello\na')

  // An opaque HTML overlay could make Chromium drop the visible half of
  // the WebGL canvas. Check the actual controls immediately above the keys.
  await expect
    .poll(async () => {
      const { x, y, width } = await keyboard.boundingBox()
      if (width < 800) return 0
      const clip = { x: x + 8, y: y - 50, width: width - 16, height: 40 }
      const { channels } = await sharp(await page.screenshot({ clip })).stats()
      return channels[0].max
    })
    .toBeGreaterThan(150)
  await page.keyboard.press('Escape')
  await expect(keyboard).toBeHidden()
  expect(errors).toEqual([])
})

test('long bilingual drafts and Send stay above the keyboard on small and large phones', async t => {
  const browser = await chromium.launch({ args: ['--enable-unsafe-swiftshader'] })
  t.after(() => browser.close())
  const page = await browser.newPage()
  const errors = []
  page.on('pageerror', error => errors.push(error.message))
  const keyboard = page.getByRole('group', { name: 'System keyboard' })
  const draft =
    '请检查最近的更改，特别是手机键盘。 Verify that reconnecting the session preserves my draft. 这是第二行文字。'
  for (const [width, height, mode] of [
    [320, 568, 'tall'],
    [430, 932, 'auto'],
    [412, 915, 'compact'],
    [568, 320, 'auto'],
    [740, 360, 'tall'],
  ]) {
    await page.setViewportSize({ width, height })
    await page.goto(`http://127.0.0.1:5180/phone.html?screen=compose&keyboard=${mode}`)
    await expect(keyboard).toBeVisible({ timeout: 15000 })
    await page.keyboard.insertText(draft)
    await expect(page.locator('textarea')).toHaveValue(draft)

    // The editor and Send are painted on the canvas. Check for text in
    // the center and the white button at the right, allowing font variation.
    const bottom = Math.floor((await keyboard.boundingBox()).y)
    const clip = { x: 0, y: bottom - 52, width, height: 42 }
    await expect
      .poll(
        async () => {
          const png = await page.screenshot({ clip })
          const pixels = await sharp(png).greyscale().raw().toBuffer()
          let text = 0
          let send = 0
          for (const [i, value] of pixels.entries()) {
            const x = i % width
            if (x > width - 58 && value > 220) send++
            if (x > 120 && x < width - 115 && value > 160) text++
          }
          return send > 900 && text > 40
        },
        { message: `${width}×${height} with ${mode} keyboard` },
      )
      .toBe(true)
    if (process.env.OUTPOST_TEST_SCREENSHOTS) {
      await page.screenshot({ path: `${process.env.OUTPOST_TEST_SCREENSHOTS}/draft-${width}x${height}-${mode}.png` })
    }
  }
  expect(errors).toEqual([])
})

// Run only against tests/browser/server.ts, which uses disposable homes and
// fixture coding tools. This exercises a real app login, HTTP and terminal.
test(
  'live phone checks the socket on wake, keeps drafts through reconnect and only restarts on request',
  { skip: !process.env.MOBILE_LIVE_TEST },
  async t => {
    const browser = await chromium.launch({ args: ['--enable-unsafe-swiftshader'] })
    t.after(() => browser.close())
    const page = await browser.newPage({ viewport: { width: 1200, height: 1040 }, permissions: ['clipboard-write'] })
    page.setDefaultTimeout(15000)
    const errors = []
    page.on('pageerror', e => errors.push(e.message))
    let output = ''
    const connections = []
    let handshake
    await page.routeWebSocket(/\/api\/terminal\?/, async socket => {
      const start = new URL(socket.url()).searchParams.get('start')
      const link = { start, drafting: false, focused: false, pings: 0 }
      connections.push(link)
      if (handshake) await handshake.promise
      const server = socket.connectToServer()
      link.disconnect = () => Promise.all([socket.close({ code: 4000 }), server.close({ code: 4000 })])
      server.onMessage(data => {
        if (link.stalled) return
        output += data.toString()
        socket.send(data)
      })
      socket.onMessage(data => {
        if (typeof data === 'string') {
          const message = JSON.parse(data)
          if (message.type === 'draft') link.drafting = message.active
          if (message.type === 'focus') link.focused = message.active
          if (message.type === 'ping') link.pings++
        }
        server.send(data)
      })
    })
    const sessions = () => page.waitForResponse(res => res.url().endsWith('/sessions') && res.status() === 200)
    await page.goto('http://127.0.0.1:5180/?screen=live')
    const phone = page.frameLocator('iframe[title="Outpost mobile app"]')
    await expect(phone.locator('#loading')).toHaveCount(0)
    const origin = await phone.locator('body').boundingBox()
    const upstream = await phone.locator('body').evaluate(() => globalThis.outpostPhone.server())
    expect(upstream).toBe('http://127.0.0.1:4179')
    const [target] = await (await page.request.get(upstream + '/api/targets')).json()
    const software = await (await page.request.get(upstream + '/api/targets/' + target.id + '/software')).json()
    expect(software.environment.home).toContain('/outpost-browser-')
    // GPUI paints the phone onto one canvas. Use the same viewport as the
    // device screenshots and wait for actual app responses between screens.
    const waitForButton = (x, y) =>
      expect
        .poll(
          async () => {
            const clip = { x: x + origin.x, y: y + origin.y, width: 5, height: 5 }
            const { channels } = await sharp(await page.screenshot({ clip })).stats()
            return channels[0].max
          },
          { timeout: 10000 },
        )
        .toBeGreaterThan(220)
    await waitForButton(64, 592)
    const tap = (x, y) => page.mouse.click(x + origin.x, y + origin.y)
    await tap(338, 525) // Stay signed in
    await tap(120, 469)
    const address = phone.locator('textarea[inputmode="text"]')
    await expect(address).toHaveValue(upstream)
    await page.keyboard.press('Control+a')
    await page.keyboard.press('Backspace')
    await expect(address).toHaveValue('')
    await paste(page, upstream + '\n')
    await expect(address).toHaveValue(upstream)
    await expect(phone.getByRole('dialog', { name: 'System browser' })).toHaveCount(0)
    await phone.getByRole('button', { name: 'Return' }).click()
    const web = phone.frameLocator('iframe[title="Outpost sign-in"]')
    await expect(web.getByRole('heading', { name: 'Connect the Outpost app?' })).toBeVisible()
    await expect(web.getByText(upstream, { exact: true })).toBeVisible()
    await phone.getByRole('button', { name: 'Done' }).click()
    await waitForButton(64, 570)
    await tap(180, 570) // Open browser again without restarting sign-in
    await Promise.all([sessions(), web.getByRole('button', { name: 'Connect app' }).click()])
    await expect(phone.getByRole('dialog', { name: 'System browser' })).toHaveCount(0)
    await waitForButton(340, 36)

    // Exercise both mobile-only clients through the preview's real app login.
    // This fixture has no history index. A successful empty search is expected.
    await tap(316, 805)
    const search = phone.locator('textarea[inputmode="text"]')
    await tap(130, 123)
    await expect(search).toBeVisible()
    await page.keyboard.insertText('构建 finished')
    const [results] = await Promise.all([
      page.waitForResponse(res => res.url().endsWith('/api/history/search')),
      tap(355, 123),
    ])
    expect(results.status()).toBe(200)
    expect((await results.json()).results).toEqual([])
    await tap(28, 29)
    await waitForButton(340, 36)
    const chat = []
    page.on('websocket', socket => {
      if (new URL(socket.url()).pathname === '/api/chat')
        socket.on('framereceived', frame => chat.push(JSON.parse(frame.payload).type))
    })
    await tap(260, 805)
    await expect.poll(() => chat).toContain('sessions')
    expect(chat[0]).toBe('hello')
    expect(connections).toHaveLength(0)
    await Promise.all([sessions(), page.reload()])
    await waitForButton(340, 36)
    await pullSessions(page, 130, origin)
    await Promise.all([sessions(), page.mouse.up()])
    await Promise.all([page.waitForResponse(r => r.url().endsWith('/session-options')), tap(352, 37)])
    const name = 'Phone ' + Date.now()
    await waitForButton(61, 804)
    await tap(84, 560) // Codex
    await tap(334, 403) // Create folder
    await tap(72, 239)
    const input = phone.locator('textarea[inputmode="text"]')
    await expect(input).toBeVisible()
    await page.keyboard.type(name)
    await tap(72, 530) // Next field moves to Working directory
    await expect(input).toHaveValue('')
    await page.keyboard.type('~/phone-' + Date.now())
    await tap(351, 530) // Done closes the keyboard without submitting
    await expect(input).not.toBeVisible()
    await waitForButton(61, 804)
    await tap(162, 804)
    const rows = () => Number([...output.matchAll(/OUTPOST_FIXTURE_READY \d+ \d+x(\d+)/g)].at(-1)?.[1])
    await expect.poll(rows, { timeout: 15000 }).toBeGreaterThan(0)
    const fullHeight = rows()
    await waitForButton(311, 796)
    await tap(320, 807)
    await expect(input).toBeVisible()
    // The fixture repaints on SIGWINCH. Wait for an actual synchronized
    // redraw at the shorter keyboard height before exercising input again.
    await expect.poll(rows).toBeLessThan(fullHeight)
    expect(output).toContain('\x1b[?2026hOUTPOST_FIXTURE_READY')

    // Move focus out of the phone and back. A healthy socket gets probed and kept.
    const draft = '请检查 OUTPOST_KEYS_END'
    await page.keyboard.insertText(draft)
    const [first] = connections
    const leave = async link => {
      await page.getByLabel('System keyboard').focus()
      await expect.poll(() => link.focused).toBe(false)
    }
    await expect.poll(() => first.drafting).toBe(true)
    await leave(first)
    const probes = first.pings
    await input.focus()
    await expect.poll(() => first.focused).toBe(true)
    await expect.poll(() => first.pings).toBeGreaterThan(probes)
    expect(connections).toHaveLength(1)

    // Simulate a network change while away. The old socket stops receiving
    // replies without a close event. Reattach without resending the draft.
    await leave(first)
    first.stalled = true
    await input.focus()
    await expect.poll(() => connections[1]?.drafting, { timeout: 15000 }).toBe(true)
    expect(connections[1].start).toBe('0')
    await expect(input).toHaveValue(draft)
    expect(output).not.toContain('OUTPOST_KEYBOARD_COMPLETE')

    await waitForButton(344, 515)
    await tap(353, 516)
    await expect.poll(() => output.includes('OUTPOST_KEYBOARD_COMPLETE:1!')).toBe(true)

    // Hold the next handshake while the user clears a second draft. A stale
    // draft flag on reconnect would keep incoming agent messages waiting.
    await waitForButton(311, 796)
    await tap(320, 807)
    await expect(input).toBeVisible()
    await expect.poll(() => connections[1].drafting).toBe(false)
    await page.keyboard.type('x')
    await expect.poll(() => connections[1].drafting).toBe(true)
    handshake = Promise.withResolvers()
    await connections[1].disconnect()
    await expect.poll(() => connections.length).toBe(3)
    await page.keyboard.press('Backspace')
    await expect(input).toHaveValue('')
    handshake.resolve()
    await expect.poll(() => connections[2].focused).toBe(true)
    await leave(connections[2])
    expect(connections[2].drafting).toBe(false)

    // Only Restart may launch a new tool.
    await input.focus()
    await page.keyboard.type('exit')
    await waitForButton(344, 515)
    await tap(353, 516)
    await expect.poll(() => output.includes('"reason":"ended"'), { timeout: 15000 }).toBe(true)
    await waitForButton(224, 454)
    expect(connections.slice(1).every(link => link.start === '0')).toBe(true)
    output = ''
    await tap(272, 462)
    await expect.poll(rows, { timeout: 15000 }).toBeGreaterThan(0)
    expect(connections.at(-1).start).toBe('1')
    expect(errors).toEqual([])
  },
)
