import assert from 'node:assert/strict'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer as createHttpServer } from 'node:http'
import { createServer, type AddressInfo, type Socket } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { createApp } from '../../backend/app'
import { HostedDeployment } from '../../backend/hosted/deployment'
import { accountEmail, accountMailer } from '../../backend/hosted/email'
import { AppError } from '../../backend/errors'
import { FakeSessions, fakeSoftware } from './fakes'

const message = accountEmail('Ada', 'ada@example.com', 'https://outpost.example.com/verify-email?token=abc', 'verify')
const quiet = { log: () => {}, warn: () => {} }

/** Collects log and warning lines instead of printing them. */
function capture() {
  const lines: string[] = [],
    warnings: string[] = []
  return { lines, warnings, log: (line: string) => lines.push(line), warn: (line: string) => warnings.push(line) }
}

test('OUTPOST_EMAIL chooses a provider; none leaves the mailer unset and anything else stops startup', () => {
  assert.equal(accountMailer({}, quiet), null)
  assert.equal(accountMailer({ OUTPOST_EMAIL: ' ' }, quiet), null)
  assert.throws(() => accountMailer({ OUTPOST_EMAIL: 'sendgrid' }, quiet), /must be engagelab, smtp, webhook, log/)
  assert.throws(
    () => accountMailer({ OUTPOST_EMAIL: 'engagelab', ENGAGE_LAB_USERNAME: 'me' }, quiet),
    /engagelab requires ENGAGE_LAB_API_KEY and OUTPOST_EMAIL_FROM\./,
  )
  assert.throws(
    () => accountMailer({ OUTPOST_EMAIL: 'smtp' }, quiet),
    /requires OUTPOST_SMTP_HOST and OUTPOST_EMAIL_FROM/,
  )
  const smtp = { OUTPOST_EMAIL: 'smtp', OUTPOST_SMTP_HOST: 'mail.example.com', OUTPOST_EMAIL_FROM: 'a@example.com' }
  assert.throws(() => accountMailer({ ...smtp, OUTPOST_SMTP_SECURITY: 'ssl' }, quiet), /tls, starttls or none/)
  assert.throws(() => accountMailer({ ...smtp, OUTPOST_SMTP_PORT: '70000' }, quiet), /between 1 and 65535/)
  assert.throws(() => accountMailer({ ...smtp, OUTPOST_SMTP_USERNAME: 'me' }, quiet), /both .* or neither/)
  assert.throws(() => accountMailer({ OUTPOST_EMAIL: 'webhook' }, quiet), /requires OUTPOST_EMAIL_WEBHOOK_URL/)
  for (const url of ['http://mail-relay.example.com/send', 'ftp://127.0.0.1/send', 'not a url'])
    assert.throws(() => accountMailer({ OUTPOST_EMAIL: 'webhook', OUTPOST_EMAIL_WEBHOOK_URL: url }, quiet))
  assert.throws(
    () =>
      accountMailer({ OUTPOST_EMAIL: 'webhook', OUTPOST_EMAIL_WEBHOOK_URL: 'https://me:pw@relay.example.com' }, quiet),
    /must not contain credentials/,
  )
})

test('hosted production refuses to start without an email provider', async t => {
  const directory = await mkdtemp(join(tmpdir(), 'outpost-email-production-'))
  t.after(() => rm(directory, { recursive: true, force: true }))
  await assert.rejects(
    HostedDeployment.open({ directory, publicUrl: 'https://outpost.example.com', mailer: null }),
    /requires OUTPOST_EMAIL: engagelab, smtp, webhook, log/,
  )
})

test('engagelab posts the email with the account credentials and reports failures briefly', async () => {
  const requests: { url: string; init: RequestInit }[] = []
  let status = 200
  const fetcher = (async (url: string, init: RequestInit) => {
    requests.push({ url, init })
    return new Response('{}', { status })
  }) as unknown as typeof fetch
  const output = capture()
  const send = accountMailer(
    {
      OUTPOST_EMAIL: 'engagelab',
      ENGAGE_LAB_USERNAME: 'user',
      ENGAGE_LAB_API_KEY: 'key',
      OUTPOST_EMAIL_FROM: 'Outpost <no-reply@example.com>',
    },
    { fetch: fetcher, ...output },
  )!
  await send(message)
  assert.equal(requests[0].url, 'https://email.api.engagelab.cc/v1/mail/send')
  assert.equal(
    (requests[0].init.headers as Record<string, string>).Authorization,
    'Basic ' + Buffer.from('user:key').toString('base64'),
  )
  const body = JSON.parse(String(requests[0].init.body))
  assert.equal(body.from, 'Outpost <no-reply@example.com>')
  assert.deepEqual(body.to, ['ada@example.com'])
  assert.equal(body.body.subject, 'Verify your Outpost email')
  assert.match(body.body.content.text, /verify-email\?token=abc/)
  status = 401
  await assert.rejects(send(message), (error: unknown) => error instanceof AppError && error.statusCode === 502)
  assert.match(output.warnings[0], /verification email through engagelab: EngageLab answered HTTP 401/)
})

test('webhook posts the email as JSON with a bearer secret, and a failed answer is a delivery failure', async t => {
  const received: { authorization?: string; body: Record<string, string> }[] = []
  let status = 204
  const server = createHttpServer((request, response) => {
    let data = ''
    request.on('data', chunk => (data += chunk))
    request.on('end', () => {
      received.push({ authorization: request.headers.authorization, body: JSON.parse(data) })
      response.writeHead(status).end()
    })
  })
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve))
  t.after(() => server.close())
  const output = capture()
  const send = accountMailer(
    {
      OUTPOST_EMAIL: 'webhook',
      OUTPOST_EMAIL_WEBHOOK_URL: `http://127.0.0.1:${(server.address() as AddressInfo).port}/email`,
      OUTPOST_EMAIL_WEBHOOK_SECRET: 'shared secret',
      OUTPOST_EMAIL_FROM: 'Outpost <no-reply@example.com>',
    },
    output,
  )!
  await send(accountEmail('Ada', 'ada@example.com', 'https://outpost.example.com/reset-password?token=r', 'reset'))
  assert.equal(received[0].authorization, 'Bearer shared secret')
  assert.deepEqual(
    { ...received[0].body, html: undefined, text: undefined },
    {
      from: 'Outpost <no-reply@example.com>',
      to: 'ada@example.com',
      subject: 'Reset your Outpost password',
      purpose: 'reset',
      link: 'https://outpost.example.com/reset-password?token=r',
      html: undefined,
      text: undefined,
    },
  )
  assert.match(received[0].body.text, /^Hello Ada,\n/)
  assert.match(received[0].body.html, /reset-password\?token=r/)
  status = 500
  await assert.rejects(send(message), /Email delivery failed/)
  assert.match(output.warnings[0], /through webhook: the webhook answered HTTP 500/)
})

/** A minimal SMTP server that records one session's commands and message. */
async function smtpServer(options: { auth: boolean }) {
  const commands: string[] = []
  const messages: string[] = []
  const server = createServer((socket: Socket) => {
    let buffer = '',
      data: string | null = null
    const reply = (line: string) => socket.write(line + '\r\n')
    reply('220 fixture ESMTP')
    socket.on('data', chunk => {
      buffer += chunk.toString()
      let end
      while ((end = buffer.indexOf('\r\n')) >= 0) {
        const line = buffer.slice(0, end)
        buffer = buffer.slice(end + 2)
        if (data !== null) {
          if (line === '.') {
            messages.push(data)
            data = null
            reply('250 queued')
          } else data += line + '\n'
          continue
        }
        commands.push(line)
        const verb = line.split(' ')[0].toUpperCase()
        if (verb === 'EHLO') reply(options.auth ? '250-fixture\r\n250 AUTH PLAIN' : '250 fixture')
        else if (verb === 'AUTH') reply('235 accepted')
        // As a server without TLS answers.
        else if (verb === 'STARTTLS') reply('502 5.5.1 STARTTLS not available')
        else if (verb === 'DATA') {
          data = ''
          reply('354 go ahead')
        } else if (verb === 'QUIT') {
          reply('221 bye')
          socket.end()
        } else reply('250 ok')
      }
    })
  })
  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve))
  return { server, commands, messages, port: (server.address() as AddressInfo).port }
}

test('smtp sends a text and HTML message, signs in, and will not send in the clear unless told to', async t => {
  const fixture = await smtpServer({ auth: true })
  t.after(() => fixture.server.close())
  const smtp = {
    OUTPOST_EMAIL: 'smtp',
    OUTPOST_SMTP_HOST: '127.0.0.1',
    OUTPOST_SMTP_PORT: String(fixture.port),
    OUTPOST_EMAIL_FROM: 'Outpost <no-reply@example.com>',
  }
  const output = capture()
  // The fixture offers no STARTTLS, so the default refuses to send.
  await assert.rejects(accountMailer(smtp, output)!(message), /Email delivery failed/)
  assert.match(output.warnings[0], /through smtp: .*STARTTLS/)
  assert.ok(!fixture.commands.some(command => command.startsWith('MAIL FROM')), 'nothing is sent in the clear')
  assert.equal(fixture.messages.length, 0)

  await accountMailer(
    { ...smtp, OUTPOST_SMTP_SECURITY: 'none', OUTPOST_SMTP_USERNAME: 'mailer', OUTPOST_SMTP_PASSWORD: 'p@ss word' },
    quiet,
  )!(message)
  const auth = fixture.commands.find(command => command.startsWith('AUTH PLAIN'))!
  assert.equal(Buffer.from(auth.split(' ').at(-1)!, 'base64').toString(), '\0mailer\0p@ss word')
  assert.ok(fixture.commands.includes('MAIL FROM:<no-reply@example.com>'))
  assert.ok(fixture.commands.includes('RCPT TO:<ada@example.com>'))
  const sent = fixture.messages[0]
  assert.match(sent, /^Subject: Verify your Outpost email$/m)
  assert.match(sent, /^To: ada@example\.com$/m)
  assert.match(sent, /text\/plain/)
  assert.match(sent, /text\/html/)
  assert.match(sent.replace(/=\n/g, ''), /verify-email\?token=3Dabc|verify-email\?token=abc/)
})

test('log prints each link with a warning at startup, and a hosted sign-up can be verified from it', async t => {
  const output = capture()
  const mailer = accountMailer({ OUTPOST_EMAIL: 'log' }, output)!
  assert.match(output.warnings[0], /Anyone who can read the log can verify any account/)
  const directory = await mkdtemp(join(tmpdir(), 'outpost-email-log-'))
  const deployment = await HostedDeployment.open({ directory, publicUrl: 'http://127.0.0.1:5173', mailer })
  const app = await createApp({
    history: false,
    deployment,
    sessions: new FakeSessions(),
    software: fakeSoftware,
    multiplex: false,
  })
  t.after(async () => {
    await app.close()
    await rm(directory, { recursive: true, force: true })
  })
  const call = (url: string, payload: object) =>
    app.inject({
      method: 'POST',
      url: `/api${url}`,
      payload,
      headers: { host: '127.0.0.1:5173', 'x-outpost-request': '1' },
    })
  const signup = await call('/auth/signup', { email: 'ada@example.com', name: 'Ada', password: 'a long password' })
  assert.equal(signup.statusCode, 201)
  // A configured mailer delivers the link itself; it is never handed back to the browser.
  assert.equal(signup.json().devUrl, undefined)
  assert.match(output.lines[0], /^Outpost email to ada@example\.com: Verify your Outpost email\n/)
  const link = new URL(output.lines[0].split('\n')[1])
  assert.equal(link.pathname, '/verify-email')
  const verified = await call('/auth/verify-email', { token: link.searchParams.get('token')! })
  assert.equal(verified.statusCode, 200)
})
