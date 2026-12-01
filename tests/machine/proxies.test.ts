// A machine's proxies: stored on the machine, shown without passwords, and used by
// sessions that name them.
import assert from 'node:assert/strict'
import { existsSync, mkdirSync, readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'
import test from 'node:test'
import type { ProxyInput } from '../../shared/proxies'
import { bypassesProxy } from '../../shared/proxies'
import { listProxies, readProxies, removeProxy, saveProxy, sessionProxy } from '../../machine/proxies'
import { createSession, updateSession } from '../../machine/sessions'
import { statePath } from '../../machine/state'
import { ChatHost } from '../../machine/chat'
import { machine, tools, uuid } from './fixtures'

const office: ProxyInput = {
  name: 'Office',
  type: 'http',
  host: 'proxy.example.com',
  port: 3128,
  username: 'me',
  password: 'secret',
  tls: false,
  skipTlsVerify: false,
  noProxy: ['localhost'],
}

test('proxies are stored on the machine, owner-only, and shown without their passwords', async t => {
  machine(t)
  const saved = await saveProxy(office)
  assert.equal(saved.hasPassword, true)
  assert.equal('password' in saved, false)
  assert.deepEqual(listProxies(), [saved])
  assert.equal(statSync(statePath('proxies.json')).mode & 0o777, 0o600)
  assert.equal(JSON.parse(readFileSync(statePath('proxies.json'), 'utf8'))[0].password, 'secret')
  // Editing without a password keeps it; null removes it; a new one replaces it.
  await saveProxy({ ...office, port: 8080, password: undefined }, saved.id)
  assert.equal(readProxies()[0].password, 'secret')
  assert.equal(readProxies()[0].port, 8080)
  await saveProxy({ ...office, password: null }, saved.id)
  assert.equal(readProxies()[0].password, null)
  await saveProxy({ ...office, password: 'new' }, saved.id)
  assert.equal(readProxies()[0].password, 'new')
  // Without a username there is no password to keep.
  await saveProxy({ ...office, username: null, password: undefined }, saved.id)
  assert.equal(readProxies()[0].password, null)
})

test('proxy settings are checked, and names are unique on the machine', async t => {
  machine(t)
  await saveProxy(office)
  await assert.rejects(saveProxy({ ...office, name: 'office' }), /already exists/)
  await assert.rejects(saveProxy({ ...office, name: 'Other', host: 'http://proxy' }), /without a scheme/)
  await assert.rejects(saveProxy({ ...office, name: 'Other', port: 0 }), /port from 1 to 65535/)
  await assert.rejects(saveProxy({ ...office, name: 'Other', type: 'socks5', tls: true }), /HTTP proxies only/)
  await assert.rejects(saveProxy({ ...office, name: 'Other', skipTlsVerify: true }), /over TLS/)
  await assert.rejects(saveProxy({ ...office, name: 'Other', username: null, password: 'x' }), /username/)
})

test('a session names one of the machine proxies; a proxy in use cannot be removed', async t => {
  const home = machine(t)
  tools(t, home)
  const proxy = await saveProxy(office)
  await assert.rejects(
    createSession({ name: 'Nowhere', rootDir: home, tool: 'claude', proxy: 'f'.repeat(32) }),
    (error: Error & { field?: string }) => error.field === 'proxy' && /proxy was removed/.test(error.message),
  )
  const session = await createSession({ name: 'Behind proxy', rootDir: home, tool: 'claude', proxy: proxy.id })
  assert.equal(session.config.proxy, proxy.id)
  assert.equal(sessionProxy(proxy.id).host, 'proxy.example.com')
  await assert.rejects(removeProxy(proxy.id), /used by Behind proxy/)
  const direct = await updateSession(session.id, { revision: session.config.revision, proxy: null })
  assert.equal(direct.config.proxy, null)
  await removeProxy(proxy.id)
  assert.deepEqual(listProxies(), [])
  // A session created without naming one connects directly.
  const plain = await createSession({ name: 'Direct', rootDir: home, tool: 'claude' })
  assert.equal(plain.config.proxy, null)
})

test('No proxy matches names, domains, addresses and IPv4 ranges', () => {
  const list = ['localhost', '.corp.example', 'example.org', '10.0.0.0/8', '::1']
  assert.ok(bypassesProxy('localhost', list))
  assert.ok(bypassesProxy('git.corp.example', list))
  assert.ok(bypassesProxy('example.org', list))
  assert.ok(bypassesProxy('api.example.org', list))
  assert.ok(bypassesProxy('10.20.30.40', list))
  assert.ok(bypassesProxy('[::1]', list))
  assert.ok(!bypassesProxy('notexample.org', list))
  assert.ok(!bypassesProxy('11.0.0.1', list))
  assert.ok(!bypassesProxy('api.anthropic.com', list))
  assert.ok(bypassesProxy('anything', ['*']))
})

test("a Chat session's coding tool gets the same CONNECT listener as a terminal's", async t => {
  const home = machine(t)
  const proxy = await saveProxy(office)
  const out = join(home, 'env.json')
  mkdirSync(statePath('chats'), { recursive: true, mode: 0o700 })
  const host = new ChatHost(
    {
      socket: `chats/${uuid}.sock`,
      session: uuid,
      revision: 1,
      // Not an ACP agent: it records its environment and leaves.
      command: [
        process.execPath,
        '-e',
        `require('fs').writeFileSync(${JSON.stringify(out)}, JSON.stringify(process.env))`,
      ],
      cwd: home,
      env: { PATH: process.env.PATH ?? '' },
      resume: null,
      mcpServers: [],
      instructions: null,
      model: null,
      mode: null,
      proxy: proxy.id,
    },
    { onExit: () => {} },
  )
  t.after(() => host.stop())
  void host.start()
  let env: Record<string, string> | null = null
  for (let i = 0; i < 200 && !env; i++) {
    await new Promise(resolve => setTimeout(resolve, 25))
    env = existsSync(out) ? JSON.parse(readFileSync(out, 'utf8')) : null
  }
  assert.ok(env, 'the coding tool started')
  const url = new URL(env.HTTPS_PROXY)
  assert.equal(url.username, 'outpost')
  assert.equal(url.hostname, '127.0.0.1')
  assert.equal(env.NO_PROXY, 'localhost,127.0.0.1,::1')
})
