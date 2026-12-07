import { createTransport } from 'nodemailer'
import { AppError } from '../errors'
import { isLoopbackName } from '../loopback'

/** A verification or password reset email for one account. */
export interface AccountEmail {
  to: string
  subject: string
  html: string
  text: string
  purpose: 'verify' | 'reset'
  /** The single-use link the email carries. */
  link: string
}
export type AccountMailer = (message: AccountEmail) => Promise<void>

/** How a hosted server sends account email, chosen with `OUTPOST_EMAIL`. */
export const emailProviders = ['engagelab', 'smtp', 'webhook', 'log'] as const
type EmailProvider = (typeof emailProviders)[number]

interface MailerDependencies {
  fetch?: typeof fetch
  log?: (line: string) => void
  warn?: (line: string) => void
}

const escape = (value: string) =>
  value.replace(/[&<>"']/g, char => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[char]!)

export function accountEmail(name: string, email: string, url: string, purpose: 'verify' | 'reset'): AccountEmail {
  const verify = purpose === 'verify'
  const title = verify ? 'Verify your Outpost email' : 'Reset your Outpost password'
  const intro = verify
    ? 'Confirm your email to open your private coding workspace.'
    : 'Use this link to choose a new password. Your existing sign-ins will be revoked.'
  const expiry = `This link expires in ${verify ? '24 hours' : 'one hour'} and can be used once.`
  const ignore = 'If you did not request this, you can ignore this email.'
  return {
    to: email,
    subject: title,
    purpose,
    link: url,
    text: [`Hello ${name},`, '', intro, '', url, '', expiry, ignore].join('\n'),
    html: `<div style="font:16px/1.6 Arial,sans-serif;max-width:600px;margin:auto;color:#17253b"><h1 style="font-size:24px">${title}</h1><p>Hello ${escape(name)},</p><p>${intro}</p><p><a style="display:inline-block;padding:12px 20px;background:#2563eb;color:white;border-radius:8px;text-decoration:none" href="${escape(url)}">${verify ? 'Verify email' : 'Reset password'}</a></p><p>${expiry}</p><p>${ignore}</p><p style="font-size:13px;word-break:break-all">${escape(url)}</p></div>`,
  }
}

/** Settings the chosen provider needs and does not have. */
function missing(env: NodeJS.ProcessEnv, names: string[]) {
  return names.filter(name => !env[name]?.trim())
}
function requireSettings(env: NodeJS.ProcessEnv, provider: EmailProvider, names: string[]) {
  const absent = missing(env, names)
  if (absent.length) throw new Error(`OUTPOST_EMAIL=${provider} requires ${list(absent)}.`)
}
const list = (names: string[]) =>
  names.length === 1 ? names[0] : `${names.slice(0, -1).join(', ')} and ${names[names.length - 1]}`

/**
 * The mailer that `OUTPOST_EMAIL` selects, or null when it is unset. Incomplete or
 * invalid settings throw, so a misconfigured server stops at startup instead of
 * failing at its first sign-up.
 */
export function accountMailer(env: NodeJS.ProcessEnv = process.env, dependencies: MailerDependencies = {}) {
  const { fetch: request = fetch, log = console.log, warn = console.warn } = dependencies
  const provider = env.OUTPOST_EMAIL?.trim()
  if (!provider) return null
  if (!(emailProviders as readonly string[]).includes(provider))
    throw new Error(`OUTPOST_EMAIL must be ${emailProviders.join(', ')}, not ${JSON.stringify(provider)}.`)
  const send = senders[provider as EmailProvider](env, { request, log, warn })
  // The provider's own error stays in the server log; the person signing up sees a short message.
  return async (message: AccountEmail) => {
    try {
      await send(message)
    } catch (error) {
      warn(
        `Could not send the ${message.purpose === 'verify' ? 'verification' : 'password reset'} email through ` +
          `${provider}: ${error instanceof Error ? error.message : String(error)}`,
      )
      throw new AppError('Email delivery failed. Please try resending the link later.', 502)
    }
  }
}

interface Context {
  request: typeof fetch
  log: (line: string) => void
  warn: (line: string) => void
}

const senders: Record<EmailProvider, (env: NodeJS.ProcessEnv, context: Context) => AccountMailer> = {
  engagelab(env, { request }) {
    requireSettings(env, 'engagelab', ['ENGAGE_LAB_USERNAME', 'ENGAGE_LAB_API_KEY', 'OUTPOST_EMAIL_FROM'])
    const authorization = Buffer.from(`${env.ENGAGE_LAB_USERNAME}:${env.ENGAGE_LAB_API_KEY}`).toString('base64')
    return async message => {
      const response = await request('https://email.api.engagelab.cc/v1/mail/send', {
        method: 'POST',
        signal: AbortSignal.timeout(15_000),
        redirect: 'error',
        headers: { 'Content-Type': 'application/json', Authorization: `Basic ${authorization}` },
        body: JSON.stringify({
          from: env.OUTPOST_EMAIL_FROM,
          to: [message.to],
          body: { subject: message.subject, content: { html: message.html, text: message.text } },
        }),
      })
      await response.body?.cancel()
      if (!response.ok) throw new Error(`EngageLab answered HTTP ${response.status}`)
    }
  },

  smtp(env) {
    requireSettings(env, 'smtp', ['OUTPOST_SMTP_HOST', 'OUTPOST_EMAIL_FROM'])
    const security = env.OUTPOST_SMTP_SECURITY?.trim() || (env.OUTPOST_SMTP_PORT?.trim() === '465' ? 'tls' : 'starttls')
    if (!['tls', 'starttls', 'none'].includes(security))
      throw new Error('OUTPOST_SMTP_SECURITY must be tls, starttls or none.')
    const port = Number(env.OUTPOST_SMTP_PORT?.trim() || { tls: 465, starttls: 587, none: 25 }[security])
    if (!Number.isInteger(port) || port < 1 || port > 65535)
      throw new Error('OUTPOST_SMTP_PORT must be an integer between 1 and 65535.')
    const user = env.OUTPOST_SMTP_USERNAME?.trim()
    const pass = env.OUTPOST_SMTP_PASSWORD
    if (Boolean(user) !== Boolean(pass))
      throw new Error('Set both OUTPOST_SMTP_USERNAME and OUTPOST_SMTP_PASSWORD, or neither.')
    const transport = createTransport({
      host: env.OUTPOST_SMTP_HOST!.trim(),
      port,
      // tls: TLS from the first byte. starttls: refuse to send unless the server upgrades.
      secure: security === 'tls',
      requireTLS: security === 'starttls',
      ignoreTLS: security === 'none',
      ...(user ? { auth: { user, pass } } : {}),
      connectionTimeout: 15_000,
      greetingTimeout: 15_000,
      socketTimeout: 30_000,
    })
    return async message => {
      await transport.sendMail({
        from: env.OUTPOST_EMAIL_FROM,
        to: message.to,
        subject: message.subject,
        text: message.text,
        html: message.html,
      })
    }
  },

  webhook(env, { request }) {
    requireSettings(env, 'webhook', ['OUTPOST_EMAIL_WEBHOOK_URL'])
    let url: URL
    try {
      url = new URL(env.OUTPOST_EMAIL_WEBHOOK_URL!.trim())
    } catch {
      throw new Error('OUTPOST_EMAIL_WEBHOOK_URL must be a URL.')
    }
    if (url.username || url.password) throw new Error('OUTPOST_EMAIL_WEBHOOK_URL must not contain credentials.')
    // Links in these emails sign people in, so they travel encrypted unless they stay on this host.
    if (url.protocol !== 'https:' && !(url.protocol === 'http:' && isLoopbackName(url.hostname)))
      throw new Error('OUTPOST_EMAIL_WEBHOOK_URL must use HTTPS, or HTTP to this host only.')
    const secret = env.OUTPOST_EMAIL_WEBHOOK_SECRET?.trim()
    const from = env.OUTPOST_EMAIL_FROM?.trim()
    return async message => {
      const response = await request(url, {
        method: 'POST',
        signal: AbortSignal.timeout(15_000),
        redirect: 'error',
        headers: { 'Content-Type': 'application/json', ...(secret ? { Authorization: `Bearer ${secret}` } : {}) },
        body: JSON.stringify({ ...(from ? { from } : {}), ...message }),
      })
      await response.body?.cancel()
      if (!response.ok) throw new Error(`the webhook answered HTTP ${response.status}`)
    }
  },

  log(_env, { log, warn }) {
    warn(
      'OUTPOST_EMAIL=log writes verification and password reset links to the server log instead of sending them. ' +
        'Anyone who can read the log can verify any account and reset any password.',
    )
    return async message => {
      log(`Outpost email to ${message.to}: ${message.subject}\n${message.link}`)
    }
  },
}
