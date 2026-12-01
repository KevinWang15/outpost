import assert from 'node:assert/strict'
import { createHash, randomBytes, randomUUID } from 'node:crypto'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { createApp } from '../../backend/app'
import { LocalDeployment } from '../../backend/deployment'
import { HostedDeployment } from '../../backend/hosted/deployment'
import { parseDesktopLoginCallback } from '../fixtures/desktop-login'
import { FakeSessions, fakeSoftware } from './fakes'

for (const mode of ['local', 'hosted'] as const) {
  test(`${mode} desktop creation requires a request identity, returns catalogue metadata, and scopes retries`, async t => {
    const directory = await mkdtemp(join(tmpdir(), 'outpost-create-api-'))
    const deployment =
      mode === 'local'
        ? await LocalDeployment.open(directory)
        : await HostedDeployment.open({ directory, publicUrl: 'http://127.0.0.1:5173', mailer: null })
    const sessions = new FakeSessions()
    const keys: (string | undefined)[] = []
    const create = sessions.create.bind(sessions)
    // HTTP contract and capability boundary; durable replay and concurrency
    // are tested on the machine in tests/machine/sessions.test.ts.
    sessions.create = async (context, input, key?: string) => {
      keys.push(key)
      return create(context, input)
    }
    const app = await createApp({ history: false, deployment, sessions, software: fakeSoftware, multiplex: false })
    await app.listen({ host: '127.0.0.1', port: 0 })
    const port = (app.server.address() as { port: number }).port
    t.after(async () => {
      await app.close()
      await rm(directory, { recursive: true, force: true })
    })
    let cookie = ''
    const call = async (method: 'GET' | 'POST' | 'PATCH', path: string, payload?: object, token?: string) => {
      const response = await app.inject({
        method,
        url: '/api' + path,
        payload,
        headers: {
          host: `127.0.0.1:${port}`,
          'x-outpost-request': '1',
          ...(token ? { authorization: `Bearer ${token}` } : cookie ? { cookie } : {}),
        },
      })
      return {
        status: response.statusCode,
        body: response.body ? JSON.parse(response.body) : undefined,
        cookie: [response.headers['set-cookie']].flat()[0]?.split(';')[0] ?? '',
      }
    }
    let accountId = 'local'
    if (mode === 'hosted') {
      const signup = await call('POST', '/auth/signup', {
        email: 'creator@example.com',
        name: 'Creator',
        password: 'fixture password long enough',
      })
      const verified = await call('POST', '/auth/verify-email', {
        token: new URL(signup.body.devUrl).searchParams.get('token'),
      })
      assert.equal(verified.status, 200)
      cookie = verified.cookie
      accountId = (await call('GET', '/auth/session')).body.user.id
    }
    const targetInput = { kind: 'ssh', name: 'Target', host: 'fixture.example', user: 'dev' }
    const target = (await call('POST', '/targets', targetInput)).body
    const draft = { instructions: '', model: '', mode: '', servers: '', args: '', env: [], proxy: '' }
    // The form as typed: the server trims and checks it with the web's code.
    const input = { name: ' Created ', rootDir: '/tmp/project ', tool: 'codex', createDirectory: false, draft }
    const path = `/desktop/targets/${target.id}/sessions`
    const requestId = randomUUID()
    assert.equal((await call('POST', path, { requestId, form: input })).status, 401)
    assert.equal(keys.length, 0)
    async function login() {
      const verifier = randomBytes(32).toString('base64url')
      const start = await call('POST', '/desktop/authorizations', {
        state: randomBytes(32).toString('base64url'),
        challenge: createHash('sha256').update(verifier).digest('base64url'),
      })
      const approval = await call('POST', `/desktop/authorizations/${start.body.requestId}`, { allow: true, accountId })
      const { code } = parseDesktopLoginCallback(approval.body.callback)
      return (await call('POST', '/desktop/token', { code, verifier })).body.token as string
    }
    const token = await login()
    const dirsUrl = `/desktop/targets/${target.id}/directories?path=${encodeURIComponent('~/')}`
    assert.equal((await call('GET', dirsUrl)).status, 401)
    assert.equal(
      (await call('GET', `/desktop/targets/${target.id}/directories?path=relative`, undefined, token)).status,
      400,
    )
    const dirs = await call('GET', dirsUrl, undefined, token)
    assert.equal(dirs.status, 200)
    assert.deepEqual(dirs.body, { directories: [], truncated: false })
    for (const invalid of [
      input,
      { form: input },
      { requestId: '../bad', form: input },
      { requestId, form: input, extra: true },
    ])
      assert.equal((await call('POST', path, invalid, token)).status, 400)
    const result = await call('POST', path, { requestId, form: input }, token)
    assert.equal(result.status, 201)
    assert.equal(result.body.title, 'Created · Target')
    assert.equal(result.body.targetId, target.id)
    assert.equal(result.body.detail, 'codex · /tmp/project · ready')
    assert.equal(result.body.token, undefined)
    assert.deepEqual((await call('GET', path, undefined, token)).body[0], result.body)
    assert.match(keys[0]!, /^[0-9a-f]{64}$/)
    // The same account can recover a request after signing in again.
    await call('POST', path, { requestId, form: input }, await login())
    assert.equal(keys[0], keys[1])
    const otherTarget = (await call('POST', '/targets', { ...targetInput, name: 'Other' })).body
    await call('POST', `/desktop/targets/${otherTarget.id}/sessions`, { requestId, form: input }, token)
    assert.notEqual(keys[0], keys[2])
    await call('POST', path, { requestId: randomUUID(), form: input }, token)
    assert.notEqual(keys[0], keys[3])
    // A form the web would refuse is refused with its field, before anything is created.
    const unnamed = await call('POST', path, { requestId: randomUUID(), form: { ...input, name: ' ' } }, token)
    assert.equal(unnamed.status, 400)
    assert.equal(unnamed.body.field, 'name')
    // Edit session loads its form, saves it or its source, and stops the session with
    // the app's sign-in; the server checks the form as the web does.
    const sessionUrl = `${path}/${result.body.sessionId}`
    assert.equal((await call('GET', `${sessionUrl}/form`)).status, 401)
    const loaded = await call('GET', `${sessionUrl}/form`, undefined, token)
    assert.equal(loaded.status, 200)
    assert.equal(loaded.body.form.name, 'Created')
    assert.equal(loaded.body.form.rootDir, '/tmp/project')
    assert.deepEqual(loaded.body.form.draft.env, [])
    const revision = loaded.body.revision
    const form = loaded.body.form
    for (const invalid of [{ revision }, { form }, { revision, form, extra: true }])
      assert.equal((await call('PATCH', sessionUrl, invalid, token)).status, 400)
    assert.equal((await call('PATCH', sessionUrl, { revision, form })).status, 401)
    const renamed = await call(
      'PATCH',
      sessionUrl,
      { revision, form: { ...form, name: 'Renamed ', draft: { ...form.draft, model: 'opus' } } },
      token,
    )
    assert.equal(renamed.status, 200)
    assert.equal(renamed.body.name, 'Renamed')
    assert.equal(renamed.body.toolLabel, 'Codex')
    assert.equal(renamed.body.restart, false, 'a session that is not running starts with it')
    assert.match(renamed.body.command, /^codex /)
    assert.equal((await call('PATCH', sessionUrl, { revision, form: { ...form, name: 'Stale' } }, token)).status, 409)
    const again = (await call('GET', `${sessionUrl}/form`, undefined, token)).body
    assert.equal(again.form.draft.model, 'opus')
    const badMcp = await call(
      'PATCH',
      sessionUrl,
      { revision: again.revision, form: { ...again.form, draft: { ...again.form.draft, servers: '{' } } },
      token,
    )
    assert.equal(badMcp.status, 400)
    assert.equal(badMcp.body.field, 'mcpServers')
    // Edit source both ways, and saving a source.
    const source = await call('POST', '/desktop/session-form/source', { form: again.form }, token)
    assert.equal(source.status, 200)
    const document = JSON.parse(source.body.source)
    assert.deepEqual(Object.keys(document).slice(0, 5), ['name', 'tool', 'rootDir', 'conversation', 'delivery'])
    assert.equal((await call('POST', '/desktop/session-form/source', { form: again.form })).status, 401)
    const read = await call(
      'POST',
      '/desktop/session-form/read',
      { source: JSON.stringify({ ...document, model: 'sonnet' }) },
      token,
    )
    assert.equal(read.body.form.draft.model, 'sonnet')
    const unread = await call('POST', '/desktop/session-form/read', { source: '{ nope' }, token)
    assert.equal(unread.status, 400)
    assert.match(unread.body.message, /not valid JSON/)
    const fromSource = await call(
      'PATCH',
      sessionUrl,
      { revision: again.revision, source: JSON.stringify({ ...document, name: 'From source' }) },
      token,
    )
    assert.equal(fromSource.status, 200)
    assert.equal(fromSource.body.name, 'From source')
    const started = await call(
      'POST',
      '/desktop/session-form/start-command',
      { tool: 'codex', conversation: ' ', draft: { instructions: '', model: 'gpt-5', args: '--verbose' } },
      token,
    )
    assert.equal(started.status, 200)
    assert.match(started.body.command, /--verbose$/)
    assert.equal(typeof started.body.note, 'string')
    assert.equal((await call('POST', `${sessionUrl}/terminate`)).status, 401)
    const stopped = await call('POST', `${sessionUrl}/terminate`, undefined, token)
    assert.equal(stopped.status, 200)
    assert.equal(stopped.body.status, 'stopped')
    await call('POST', '/desktop/logout', undefined, token)
    assert.equal((await call('GET', `${sessionUrl}/form`, undefined, token)).status, 401)
    assert.equal((await call('POST', path, { requestId, form: input }, token)).status, 401)
    assert.equal(keys.length, 4)
  })
}
