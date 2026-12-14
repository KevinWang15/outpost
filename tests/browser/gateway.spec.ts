import type { WebSocketRoute } from '@playwright/test'
import { expect, test } from './fixtures'
import { encodeOpenSessionOsc } from '../../shared/openSessionSignal'
import { outpostVersion } from '../../shared/outpostRelease'
import { terminalConnectionPolicy } from '../../shared/protocol'

const user = { id: 'demo', name: 'Alex', email: 'test@example.org' }
const target = { id: '13d1ef49-7424-4576-a04f-b1cf4c17a29b', name: 'Build machine', kind: 'local' }
const status = { machines: [], coverage: { searchableChunks: 0, embeddedChunks: 0, pendingChunks: 0 } }
function sessions(name: string) {
  return {
    sessions: [
      {
        id: 'same-id',
        name,
        tool: 'codex',
        rootDir: '/work',
        config: { revision: 1 },
        runningRevision: 1,
        pendingPrompts: 1,
        status: 'detached',
        driver: 'terminal',
        activity: { state: 'finished', completionId: null, updatedAt: null },
      },
    ],
  }
}

function machineData(path: string) {
  const base = '/api/targets/' + target.id
  if (path === base + '/proxies' || path === base + '/providers') return []
  if (path === base + '/installations') return { installations: [] }
  if (path === base + '/software') return { software: [], warnings: [] }
  return null
}

for (const audited of [true, false]) {
  test(`Gateway exposes the standard workspace with auditing ${audited ? 'required' : 'off'}`, async ({ page }) => {
    await page.setViewportSize({ width: 390, height: 800 })
    const server = { id: 'lab', name: 'Work PC', revision: 'current', acknowledged: false, online: true }
    const access = {
      signupOpen: false,
      recovery: false,
      servers: [server],
      notice: audited ? 'IT reviews these records for 30 days.' : null,
    }
    const hits: string[] = []
    await page.route('**/api/**', async route => {
      const request = route.request()
      const path = new URL(request.url()).pathname
      if (path.startsWith('/api/targets') || path.startsWith('/api/history')) {
        expect(server.acknowledged).toBe(true)
        expect(request.headers()['x-outpost-server']).toBe(server.id)
        expect(request.headers()['x-outpost-revision']).toBe(server.revision)
        expect(request.headers()['x-outpost-version']).toBe(outpostVersion)
        expect(request.method()).toBe(path === '/api/history/refresh' ? 'POST' : 'GET')
      } else {
        expect(request.headers()['x-outpost-server']).toBeUndefined()
        expect(request.headers()['x-outpost-revision']).toBeUndefined()
      }
      if (machineData(path)) return route.fulfill({ json: machineData(path) })
      switch (path) {
        case '/api/auth/session':
          return route.fulfill({
            json: { mode: 'hosted', user, gateway: access },
          })
        case '/api/gateway/servers/lab/acknowledge':
          expect(request.postDataJSON()).toEqual({ revision: server.revision })
          server.acknowledged = true
          return route.fulfill({ status: 204 })
        case '/api/targets':
          return route.fulfill({ json: [target] })
        case '/api/targets/' + target.id + '/sessions':
          return route.fulfill({ json: sessions('Release review') })
        case '/api/history/refresh':
        case '/api/history/status':
          return route.fulfill({ json: status })
        default:
          hits.push(path)
          return route.fulfill({ status: 404 })
      }
    })
    await page.goto('/')
    await page.getByRole('button', { name: 'Open', exact: true }).click()
    await expect(page.getByRole('heading', { name: 'Remote access' })).toBeVisible()
    await expect(page.getByText(audited ? 'Auditing required' : 'Auditing off', { exact: true })).toBeVisible()
    await expect(page.getByText(/records your acknowledgement/)).toHaveCount(audited ? 1 : 0)
    if (audited) await expect(page.getByText(access.notice!)).toBeVisible()
    await expect(page.getByRole('searchbox')).toHaveCount(0)
    await page.getByRole('button', { name: 'I understand, continue' }).click()
    await expect(page.getByRole('navigation', { name: 'Machines' })).toContainText('Build machine')
    const table = page.getByRole('table', { name: 'Sessions' })
    await expect(table).toContainText('Release review')
    expect(new URL(page.url()).searchParams.get('target')).toEqual(target.id)
    await expect(table.getByRole('button', { name: 'Connect' })).toBeVisible()
    await expect(page.getByRole('link', { name: 'Chat' })).toBeVisible()
    await expect(page.getByRole('link', { name: 'Logs and webhooks' })).toBeVisible()
    await expect(page.getByRole('button', { name: /New session|Add a machine|Connection preferences/ })).toHaveCount(3)
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(390)
    const back = page.getByRole('button', { name: 'Servers · Work PC', exact: true })
    await expect(back).toBeVisible()
    await page.getByRole('button', { name: 'History search' }).click()
    const dialog = page.getByRole('dialog', { name: 'History search' })
    await expect(dialog.getByRole('searchbox')).toBeVisible()
    await dialog.getByRole('button', { name: 'Index & settings', exact: true }).click()
    await expect(dialog.getByRole('button', { name: 'Download settings' })).toHaveCount(0)
    await dialog.getByRole('button', { name: 'Refresh history index' }).click()
    await dialog.getByRole('button', { name: 'Close dialog' }).click()
    await page.getByRole('button', { name: 'Account' }).click()
    await page.getByText('Account settings', { exact: true }).click()
    await expect(page.getByRole('dialog')).not.toContainText('SSH')
    await page.getByRole('button', { name: 'Done' }).click()
    await back.click()
    await expect(page.getByRole('heading', { name: 'Your servers' })).toBeVisible()
    expect(hits).toEqual([])
  })
}

test('a stale workspace stops, refreshes the audit notice and never replays a search', async ({ page }) => {
  const server = { id: 'lab', name: 'Work PC', revision: 'old', acknowledged: true, online: true }
  let notice: string | null = null
  const searches: string[] = []
  await page.route('**/api/**', async route => {
    const req = route.request()
    const path = new URL(req.url()).pathname
    if (path === '/api/auth/session') {
      const gateway = { servers: [server], notice, signupOpen: false, recovery: false }
      return route.fulfill({ json: { mode: 'hosted', user, gateway } })
    }
    if (path === '/api/gateway/servers/lab/acknowledge') {
      expect(req.postDataJSON()).toEqual({ revision: 'new' })
      server.acknowledged = true
      return route.fulfill({ status: 204 })
    }
    const revision = req.headers()['x-outpost-revision']
    if (path === '/api/history/search') {
      searches.push(req.postDataJSON().query)
      expect(revision).toBe('old')
      notice = 'Auditors review records for 30 days.'
      server.revision = 'new'
      server.acknowledged = false
      return route.fulfill({ status: 412, json: { message: 'Gateway policy changed.' } })
    }
    expect(revision).toBe(server.revision)
    expect(server.acknowledged).toBe(true)
    expect(req.method()).toBe('GET')
    if (path === '/api/targets') return route.fulfill({ json: [target] })
    if (path === '/api/history/status') {
      return route.fulfill({ json: { ...status, embeddingError: 'Check indexing on your Outpost server.' } })
    }
    if (machineData(path)) return route.fulfill({ json: machineData(path) })
    expect(path).toBe('/api/targets/' + target.id + '/sessions')
    return route.fulfill({ json: sessions(revision + ' session') })
  })
  await page.goto('/')
  await page.getByRole('button', { name: 'Open', exact: true }).click()
  await expect(page.getByRole('table')).toContainText('old session')
  await expect(page.getByRole('button', { name: 'Retry download' })).toBeVisible()
  const history = page.getByRole('complementary').getByRole('button', { name: 'History search' })
  await history.click()
  await page.getByRole('searchbox').fill('old private query')
  await page.getByRole('searchbox').press('Enter')
  await expect(page.getByRole('heading', { name: 'Remote access' })).toBeVisible()
  await expect(page.getByText('Auditing required', { exact: true })).toBeVisible()
  await expect(page.getByText('Auditors review records for 30 days.')).toBeVisible()
  await expect(page.getByRole('table')).toHaveCount(0)
  await page.getByRole('button', { name: 'I understand, continue' }).click()
  await expect(page.getByRole('table')).toContainText('new session')
  await history.click()
  await expect(page.getByRole('searchbox')).toHaveValue('')
  expect(searches).toEqual(['old private query'])
})

test('switching servers clears the workspace even when machine and session IDs match', async ({ page }) => {
  const servers = ['East', 'West'].map(name => ({ id: name, name, revision: '1', acknowledged: true, online: true }))
  const gateway = { servers, notice: null, signupOpen: false, recovery: false }
  let offline = true
  let release!: () => void
  const paused = new Promise<void>(resolve => {
    release = resolve
  })
  await page.route('**/api/**', async route => {
    const req = route.request()
    const path = new URL(req.url()).pathname
    if (path === '/api/auth/session') return route.fulfill({ json: { mode: 'hosted', user, gateway } })
    const id = req.headers()['x-outpost-server']
    expect(['East', 'West']).toContain(id)
    if (path === '/api/history/status') return route.fulfill({ json: status })
    if (path === '/api/targets') {
      if (offline) return route.fulfill({ status: 503, json: { message: 'Server offline.' } })
      return route.fulfill({ json: [{ ...target, name: id + ' machine' }] })
    }
    if (path === '/api/history/search') {
      expect(req.postDataJSON().query).toBe('构建')
      return route.fulfill({
        json: {
          results: [
            {
              cursor: 'a',
              title: 'Build',
              machine: target,
              tool: 'codex',
              role: 'user',
              text: '构建',
              outpostSessionId: 'same-id',
              snippetOffset: 0,
              matchingMessages: 1,
              matchType: 'text',
            },
          ],
          nextOffset: null,
        },
      })
    }
    if (path === '/api/history/context') {
      expect(req.postDataJSON().cursor).toBe('a')
      return route.fulfill({
        json: {
          messages: [
            { cursor: 'a', role: 'user', text: '构建' },
            { cursor: 'b', role: 'assistant', text: id + ' result' },
          ],
        },
      })
    }
    if (machineData(path)) return route.fulfill({ json: machineData(path) })
    expect(path).toBe('/api/targets/' + target.id + '/sessions')
    if (id === 'West') await paused
    return route.fulfill({ json: sessions(id + ' session') })
  })
  await page.goto('/')
  await page.getByRole('button', { name: 'Open', exact: true }).first().click()
  await expect(page.getByRole('alert')).toContainText('Server offline.')
  offline = false
  await page.getByRole('button', { name: 'Retry' }).click()
  await expect(page.getByRole('table')).toContainText('East session')
  const openHistory = page.getByRole('button', { name: 'History search' })
  await openHistory.click()
  await page.getByRole('searchbox').fill('构建')
  await page.getByRole('searchbox').press('Enter')
  await expect(page.getByText('East result')).toBeVisible()
  await expect(page.getByRole('link', { name: /Open in Chat/i })).toBeVisible()
  await page.getByRole('button', { name: 'Close dialog' }).click()
  await page.getByRole('button', { name: /Servers/ }).click()
  await page.getByRole('button', { name: 'Open', exact: true }).last().click()
  await expect(page.getByRole('heading', { name: 'West machine' })).toBeVisible()
  await expect(page.getByText('East session')).toHaveCount(0)
  release()
  await expect(page.getByRole('table')).toContainText('West session')
  await openHistory.click()
  await expect(page.getByRole('searchbox')).toHaveValue('')
  await expect(page.getByText('East result')).toHaveCount(0)
})

test('closed Gateway issues a copyable token only after first password change', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 })
  const user = { id: 'u', email: 'alex@example.org' }
  const gateway = { servers: [], notice: null, signupOpen: false, recovery: false }
  let loggedIn = false
  await page.route('**/api/**', async route => {
    const req = route.request()
    const path = new URL(req.url()).pathname
    if (path === '/api/auth/session')
      return route.fulfill({ json: { mode: 'hosted', user: loggedIn ? user : null, gateway } })
    if (path === '/api/auth/login') {
      const { password, newPassword } = req.postDataJSON()
      expect(password).toBe('temporary')
      if (!newPassword) return route.fulfill({ json: { passwordChangeRequired: true } })
      expect(newPassword).toBe('changed-password')
      loggedIn = true
      return route.fulfill({ json: { user } })
    }
    expect(path).toBe('/api/gateway/token')
    expect(loggedIn).toBe(true)
    return route.fulfill({ json: { token: 'sample-one-time-token' } })
  })
  await page.goto('/signup')
  await expect(page.getByRole('heading', { name: 'Sign in to Outpost Gateway' })).toBeVisible()
  await expect(page.getByText('Create an account')).toHaveCount(0)
  await page.locator('input[name=email]').fill(user.email)
  await page.locator('input[name=password]').fill('temporary')
  await page.getByRole('button', { name: 'Sign in', exact: true }).click()
  await expect(page.getByRole('heading', { name: 'Choose a new password.' })).toBeVisible()
  await page.locator('input[name=password]').fill('changed-password')
  await page.locator('input[name=confirmation]').fill('changed-password')
  await page.getByRole('button', { name: 'Save password and sign in' }).click()
  await page.getByRole('button', { name: 'Generate pairing token' }).click()
  await expect(page.getByLabel('Pairing token')).toBeVisible()
  await expect(page.getByRole('list')).toContainText('Open the Outpost server you want to connect')
  await expect(page.getByRole('list')).toContainText('Connection preferences')
  await expect(page.getByText('/gateway/connect', { exact: true })).toBeVisible()
  await expect(page.getByRole('link')).toHaveCount(0)
  await expect(page.locator('main')).not.toContainText(/localhost|127\.0\.0\.1|local server/i)
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(390)
  expect(page.url()).not.toContain('sample-one-time-token')
})

test('Gateway connection opens on the selected server from connection preferences', async ({ page }) => {
  await page.goto('/')
  await page.getByRole('button', { name: 'Connection preferences' }).click()
  const destination = new URL('/gateway/connect', page.url())
  const popup = page.waitForEvent('popup')
  await page.getByRole('link', { name: 'Gateway connection' }).click()
  const server = await popup
  await expect(server).toHaveURL(destination.href)
  await expect(server.getByText(destination.host, { exact: true }).last()).toBeVisible()
  await expect(server.getByLabel('Pairing token')).toHaveValue('')
})

test('hosted pairing returns to the chosen workspace after sign-in and identifies both accounts', async ({ page }) => {
  const user = { id: 'chosen', email: 'server@example.org' }
  let loggedIn = false
  await page.route('**/api/**', async route => {
    const req = route.request()
    switch (new URL(req.url()).pathname) {
      case '/api/auth/session':
        return route.fulfill({ json: { mode: 'hosted', user: loggedIn ? user : null } })
      case '/api/auth/login':
        loggedIn = true
        return route.fulfill({ json: { user } })
      case '/api/gateway/connection':
        expect(loggedIn).toBe(true)
        return route.fulfill({ json: { state: 'disconnected' } })
      case '/api/gateway/preview':
        expect(req.postDataJSON()).toEqual({ token: 'one-time-token' })
        return route.fulfill({
          json: { reviewId: 'review', address: 'gateway.example.org', email: 'remote@example.org', notice: null },
        })
      default:
        throw new Error('Unexpected request ' + req.url())
    }
  })
  await page.goto('/gateway/connect')
  await page.locator('input[name=email]').fill(user.email)
  await page.locator('input[name=password]').fill('example-password')
  await page.getByRole('button', { name: 'Sign in', exact: true }).click()
  await page.getByLabel('Pairing token').fill('one-time-token')
  await page.getByRole('button', { name: 'Review connection' }).click()
  await expect(page).toHaveURL(/\/gateway\/connect$/)
  const review = page.locator('form')
  await expect(review).toContainText(new URL(page.url()).host)
  await expect(review).toContainText(user.email)
  await expect(review).toContainText('remote@example.org')
  await expect(review).toContainText('gateway.example.org')
  await expect(review).toContainText('the same access as you')
  await expect(review).toContainText('Auditing off')
  await expect(review).not.toContainText('records the restored screen')
  await expect(review.getByRole('checkbox')).toHaveCount(0)
  await expect(review).not.toContainText(/local server|all indexed conversations on this server/i)
})

test('a transient status failure retries without repeating the pairing operation', async ({ page }) => {
  await page.clock.install()
  let offline = true
  await page.route('**/api/gateway/connection', route => {
    expect(route.request().method()).toBe('GET')
    if (offline) return route.fulfill({ status: 503, json: { message: 'Status unavailable' } })
    return route.fulfill({ json: { state: 'disconnected' } })
  })
  await page.goto('/gateway/connect')
  await expect(page.getByText('Status unavailable')).toBeVisible()
  offline = false
  await page.clock.fastForward(5000)
  await expect(page.getByLabel('Pairing token')).toBeVisible()
  await expect(page.getByText('Status unavailable')).toHaveCount(0)
})

test('local pairing requires explicit review and can be cancelled or disconnected', async ({ page }) => {
  let active = false
  const token = 'test-pairing-token'
  const name = 'Work PC'
  const info = {
    reviewId: 'preview-1',
    address: 'gateway.example.org:7443',
    email: 'alex@example.org',
    notice: 'IT reviews remote access.',
  }
  await page.route('**/api/gateway/**', async route => {
    const req = route.request()
    expect(req.url()).not.toContain(token)
    if (req.url().endsWith('/preview')) {
      expect(req.postDataJSON()).toEqual({ token })
      return route.fulfill({ json: info })
    }
    if (req.method() === 'GET')
      return route.fulfill({
        json: active ? { state: 'connected', name, ...info } : { state: 'disconnected' },
      })
    if (req.method() === 'POST') {
      expect(req.postDataJSON()).toEqual({ reviewId: info.reviewId, name, workspace: true })
      active = true
    } else {
      expect(req.method()).toBe('DELETE')
      active = false
    }
    return route.fulfill({ status: 204 })
  })
  await page.goto('/gateway/connect?token=ignored')
  for (const cancel of [true, false]) {
    await expect(page.getByLabel('Pairing token')).toHaveValue('')
    await page.getByLabel('Pairing token').fill(token)
    await page.getByRole('button', { name: 'Review connection' }).click()
    await expect(page.getByText(info.notice)).toBeVisible()
    await expect(page.getByText(info.email, { exact: true })).toBeVisible()
    expect(active).toBe(false)
    await expect(page.getByRole('checkbox')).toHaveCount(0)
    await expect(page.getByText('the same access as you')).toBeVisible()
    await expect(page.getByText(/including any visible secrets/)).toBeVisible()
    if (cancel) await page.getByRole('button', { name: 'Cancel' }).click()
  }
  await page.getByLabel('Server name').fill(name)
  await page.getByRole('button', { name: 'Connect server' }).click()
  await expect(page.getByRole('heading', { name: 'Connected to Gateway' })).toBeVisible()
  await page.getByRole('button', { name: 'Disconnect' }).click()
  await expect(page.getByLabel('Pairing token')).toHaveValue('')
  expect(active).toBe(false)
})

function startTerminal(socket: WebSocketRoute, sessionId: string) {
  socket.send(
    JSON.stringify({
      type: 'hello',
      resume: 'resume',
      target,
      session: { id: sessionId, name: 'Release review', tool: 'codex' },
    }),
  )
  for (const checkpoint of [
    { phase: 'begin', version: 1, cols: 80, rows: 12, altScreen: false },
    { phase: 'data', buffer: 'normal', data: 'Screen restored\r\n' },
    { phase: 'end', footer: '' },
  ])
    socket.send(JSON.stringify({ type: 'restore', checkpoint }))
  socket.send(JSON.stringify({ type: 'ready' }))
}

test('a CLI signal from this machine opens the new session through the selected Gateway server', async ({
  page,
  context,
}) => {
  const server = { id: 'lab', name: 'Work PC', revision: 'current', acknowledged: true, online: true }
  const gateway = { servers: [server], notice: null, signupOpen: false, recovery: false }
  const sessionId = '054b1030-539d-491b-bce8-aa55532af7fd'
  const origin = 'https://direct.example.org'
  const connections: string[] = []
  await context.route('**/api/**', route => {
    const req = route.request()
    const path = new URL(req.url()).pathname
    if (path === '/api/auth/session') return route.fulfill({ json: { mode: 'hosted', user, gateway } })
    expect(req.headers()['x-outpost-server']).toBe(server.id)
    if (path.endsWith('/todo')) return route.fulfill({ json: { scratchpad: '', prompts: [] } })
    connections.push(path)
    return route.fulfill({ json: { token: 'launch' } })
  })
  let send!: (machine: string, session: string) => void
  await context.routeWebSocket('**/api/terminal?*', socket => {
    startTerminal(socket, connections.length === 1 ? 'current' : sessionId)
    send = (targetId, sessionId) => socket.send(Buffer.from(encodeOpenSessionOsc({ targetId, sessionId, origin })))
  })
  await page.goto('/terminal?server=lab&target=' + target.id + '&session=current')
  await expect(page.locator('.xterm-rows')).toContainText('Screen restored')
  send('other-machine', '134b1030-539d-491b-bce8-aa55532af7fd')
  await expect(page.getByText(/created on another Outpost server/)).toBeVisible()
  const popup = page.waitForEvent('popup')
  send(target.id, sessionId)
  const opened = await popup
  await expect(opened.locator('.xterm-rows')).toContainText('Screen restored')
  expect(new URL(opened.url()).origin).toBe(new URL(page.url()).origin)
  expect(connections).toEqual(['current', sessionId].map(id => `/api/targets/${target.id}/sessions/${id}/connect`))
})

test('a Gateway terminal recovers without replaying input and stops on a recording failure', async ({ page }) => {
  await page.clock.install()
  const server = { id: 'lab', name: 'Work PC', revision: 'current', acknowledged: true, online: true }
  const gateway = { servers: [server], notice: 'IT records remote access.', signupOpen: false, recovery: false }
  await page.route('**/api/**', route => {
    const req = route.request()
    const path = new URL(req.url()).pathname
    if (path === '/api/auth/session') return route.fulfill({ json: { mode: 'hosted', user, gateway } })
    expect(req.headers()['x-outpost-server']).toBe('lab')
    if (path.endsWith('/todo')) return route.fulfill({ json: { scratchpad: '', prompts: [] } })
    expect(path).toBe('/api/targets/' + target.id + '/sessions/same-id/connect')
    return route.fulfill({ json: { token: 'launch' } })
  })
  const input: Buffer[] = []
  let opens = 0
  await page.routeWebSocket('**/api/terminal?*', socket => {
    const query = new URL(socket.url()).searchParams
    expect(query.get('_outpost')).toBe('lab.current.' + outpostVersion)
    expect(query.get('token')).toBe(opens ? 'resume' : 'launch')
    expect(query.get('start')).toBe(opens ? '0' : '1')
    opens++
    startTerminal(socket, 'same-id')
    socket.send(Buffer.from('\x1b[32m发布准备完成\x1b[0m'))
    socket.onMessage(message => {
      if (typeof message === 'string') {
        const packet = JSON.parse(message)
        if (packet.type === 'ping' && opens > 1)
          socket.send(JSON.stringify({ type: 'result', id: packet.id, ok: true }))
      } else {
        input.push(message)
        if (opens === 1) return
        socket.send(
          JSON.stringify({ type: 'closed', reason: 'unavailable', message: 'Gateway recording unavailable.' }),
        )
      }
    })
  })
  await page.goto('/terminal?target=' + target.id + '&session=same-id')
  await page.getByRole('button', { name: 'Open', exact: true }).click()
  await expect(page.locator('.xterm-rows')).toContainText('Screen restored')
  await expect(page.locator('.xterm-rows')).toContainText('发布准备完成')
  const recording = page.getByRole('img', { name: 'Gateway recording enabled' })
  await expect(recording).toBeVisible()
  await expect(recording).toHaveText('')
  await page.keyboard.insertText('once')
  await expect.poll(() => Buffer.concat(input).toString()).toBe('once')
  await page.evaluate(() => window.dispatchEvent(new Event('pageshow')))
  await page.clock.fastForward(terminalConnectionPolicy.wakeProbeMs + 1)
  await expect.poll(() => opens).toBe(2)
  await expect(page.getByRole('status', { name: 'Connected' })).toBeVisible()
  await expect(page.locator('.xterm')).toHaveCount(1)
  await page.keyboard.insertText('test input')
  await expect(page.getByText('Gateway recording unavailable.')).toBeVisible()
  await page.clock.fastForward(terminalConnectionPolicy.heartbeatMs * 2)
  expect(opens).toBe(2)
  await page.keyboard.insertText('must not be sent')
  expect(Buffer.concat(input).toString()).toBe('oncetest input')
})
