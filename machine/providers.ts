// The 3rd-party model providers this machine defines for its sessions' coding
// tools, in `~/.outpost/providers.json`, owner-only. Clients never see API tokens.
import { createHash, randomBytes } from 'node:crypto'
import { existsSync, mkdirSync, readFileSync } from 'node:fs'
import { isIP } from 'node:net'
import { join } from 'node:path'
import { connect as tlsConnect, rootCertificates, type DetailedPeerCertificate } from 'node:tls'
import { Value } from 'typebox/value'
import {
  maxProviders,
  providerProblem,
  providerSchema,
  providerView,
  type Provider,
  type ProviderInput,
  type ProviderView,
} from '../shared/providers'
import { readRegistry, RegistryError } from './registry'
import { locked, readJson, statePath, writeFile, writeJson } from './state'

const path = () => statePath('providers.json')

export function readProviders(): Provider[] {
  const stored = readJson<unknown>(path(), [])
  if (!Array.isArray(stored) || !stored.every(item => Value.Check(providerSchema, item)))
    throw new RegistryError(`${path()} is not a valid provider list. Fix or remove it.`, 500)
  return (stored as Provider[]).map(item => ({ ...item, skipTlsVerify: Boolean(item.skipTlsVerify) }))
}

export const listProviders = (): ProviderView[] => readProviders().map(providerView)

function findProvider(id: unknown, providers = readProviders()) {
  const provider = providers.find(item => item.id === id)
  if (!provider) throw new RegistryError('Provider not found.', 404)
  return provider
}

/** The 3rd-party provider a session names, or an error a person can act on. */
export function sessionProvider(id: string) {
  const provider = readProviders().find(item => item.id === id)
  if (!provider)
    throw new RegistryError(
      "This session's provider was removed from the machine. Edit the session to choose another provider, or Default.",
      409,
      { field: 'provider' },
    )
  return provider
}

/** Add a 3rd-party provider, or change the one with `id`. */
export async function saveProvider(input: unknown, id?: unknown): Promise<ProviderView> {
  const editing = id !== undefined
  const problem = providerProblem(input, editing)
  if (problem) throw new RegistryError(problem, 400)
  const fields = input as ProviderInput
  return locked('providers', () => {
    const providers = readProviders()
    const index = editing ? providers.indexOf(findProvider(id, providers)) : -1
    if (providers.some((item, i) => i !== index && item.name.toLowerCase() === fields.name.trim().toLowerCase()))
      throw new RegistryError('A provider with this name already exists on this machine. Choose another name.', 409)
    if (index < 0 && providers.length >= maxProviders)
      throw new RegistryError(`A machine holds at most ${maxProviders} providers.`, 409)
    const previous = index >= 0 ? providers[index] : null
    const apiKey = fields.apiKey !== undefined ? fields.apiKey : previous?.apiKey
    if (!apiKey) throw new RegistryError('Enter an API token.', 400)
    const provider: Provider = {
      id: previous?.id ?? randomBytes(16).toString('hex'),
      name: fields.name.trim(),
      api: fields.api,
      baseUrl: fields.baseUrl.trim(),
      model: fields.model?.trim() || null,
      skipTlsVerify: Boolean(fields.skipTlsVerify),
      apiKey,
    }
    if (index < 0) providers.push(provider)
    else providers[index] = provider
    writeJson(path(), providers)
    return providerView(provider)
  })
}

/** Remove a 3rd-party provider no session uses. */
export async function removeProvider(id: unknown) {
  return locked('providers', () => {
    const providers = readProviders()
    const provider = findProvider(id, providers)
    const users = readRegistry().sessions.filter(session => session.config.provider === provider.id)
    if (users.length)
      throw new RegistryError(
        `${provider.name} is used by ${users.map(session => session.name).join(', ')}. Choose another provider for them first.`,
        409,
      )
    writeJson(
      path(),
      providers.filter(item => item !== provider),
    )
  })
}

/** Write a content-addressed provider config file (`<prefix>.<hash>.<ext>`),
 * avoiding duplicate generated files across repeated launches with identical config. */
export function writeHashedProviderFile(harnessId: string, prefix: string, extension: string, content: string): string {
  const dir = statePath('providers', harnessId)
  mkdirSync(dir, { recursive: true, mode: 0o700 })
  const hash = createHash('sha256').update(content).digest('hex').slice(0, 16)
  const file = join(dir, `${prefix}.${hash}.${extension}`)
  if (!existsSync(file) || readFileSync(file, 'utf8') !== content) writeFile(file, content, 0o600)
  return file
}

function derToPem(raw: Buffer): string {
  const body = raw.toString('base64').replace(/.{1,64}/g, '$&\n')
  return `-----BEGIN CERTIFICATE-----\n${body}-----END CERTIFICATE-----\n`
}

/** Collect the peer's presented TLS certificate chain so Rust/Go/Python/OpenSSL
 * harnesses can trust internal corporate or self-signed gateways via CA bundle env vars. */
function fetchPeerCertPems(host: string, port: number, timeoutMs = 4000): Promise<string[]> {
  return new Promise(resolve => {
    let settled = false
    const finish = (pems: string[]) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      socket.destroy()
      resolve(pems)
    }
    const socket = tlsConnect({
      host,
      port,
      servername: isIP(host) ? undefined : host,
      rejectUnauthorized: false,
    })
    const timer = setTimeout(() => finish([]), timeoutMs)
    timer.unref()
    socket.once('secureConnect', () => {
      try {
        const pems: string[] = []
        const seen = new Set<string>()
        let cert: DetailedPeerCertificate | undefined = socket.getPeerCertificate(true)
        while (cert && cert.raw && cert.raw.length > 0) {
          const key = cert.fingerprint256 || createHash('sha256').update(cert.raw).digest('hex')
          if (seen.has(key)) break
          seen.add(key)
          pems.push(derToPem(cert.raw))
          const next: DetailedPeerCertificate | undefined = cert.issuerCertificate
          if (!next || next === cert) break
          cert = next
        }
        finish(pems)
      } catch {
        finish([])
      }
    })
    socket.once('error', () => finish([]))
  })
}

function systemCaPem(): string {
  const candidates = ['/etc/ssl/certs/ca-certificates.crt', '/etc/pki/tls/certs/ca-bundle.crt', '/etc/ssl/cert.pem']
  for (const candidate of candidates) {
    try {
      if (existsSync(candidate)) {
        const data = readFileSync(candidate, 'utf8')
        if (data.includes('BEGIN CERTIFICATE')) return data.endsWith('\n') ? data : `${data}\n`
      }
    } catch {
      /* Try next candidate or fall back to runtime roots. */
    }
  }
  return rootCertificates.map(cert => (cert.endsWith('\n') ? cert : `${cert}\n`)).join('')
}

/** Environment overrides enabling TLS skip / internal-CA trust across Node, Bun,
 * Rust (Codex), Go (Antigravity/Nex), Python (DeepSeek), and curl. */
export async function resolveProviderTlsEnv(provider: Provider): Promise<Record<string, string>> {
  if (!provider.skipTlsVerify) return {}
  const env: Record<string, string> = {
    NODE_TLS_REJECT_UNAUTHORIZED: '0',
  }
  try {
    const parsed = new URL(provider.baseUrl)
    if (parsed.protocol === 'https:' && parsed.hostname) {
      const port = parsed.port ? Number(parsed.port) : 443
      const peerPems = await fetchPeerCertPems(parsed.hostname, port)
      if (peerPems.length > 0) {
        const bundle = `${systemCaPem()}${peerPems.join('')}`
        const caPath = writeHashedProviderFile('tls', 'ca-bundle', 'pem', bundle)
        env.NODE_EXTRA_CA_CERTS = caPath
        env.SSL_CERT_FILE = caPath
        env.CODEX_CA_CERTIFICATE = caPath
        env.AGY_CA_CERT = caPath
        env.AGY_LLM_GATEWAY_CA_CERT = caPath
        env.REQUESTS_CA_BUNDLE = caPath
        env.CURL_CA_BUNDLE = caPath
      }
    }
  } catch {
    /* Fall back to NODE_TLS_REJECT_UNAUTHORIZED=0 when the endpoint cannot be probed. */
  }
  return env
}
