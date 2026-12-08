// A machine's 3rd-party providers: stored owner-only on the machine, shown without
// tokens, validated on session create/update, and applied across every coding harness.
import assert from 'node:assert/strict'
import { lstatSync, mkdirSync, readFileSync, readlinkSync, statSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import test from 'node:test'
import {
  providerCompatibilityWarning,
  providerSummary,
  providerSupportsTool,
  type Provider,
  type ProviderInput,
} from '../../shared/providers'
import { harness } from '../../machine/harnesses'
import { approveClaudeApiKey } from '../../machine/harnesses/claude'
import type { Launch } from '../../machine/harnesses/harness'
import {
  listProviders,
  readProviders,
  removeProvider,
  resolveProviderTlsEnv,
  saveProvider,
  sessionProvider,
} from '../../machine/providers'
import { readRegistry } from '../../machine/registry'
import { createSession, updateSession } from '../../machine/sessions'
import { statePath } from '../../machine/state'
import { machine, record, tools, uuid } from './fixtures'

const anthropicInput: ProviderInput = {
  name: 'Bifrost Anthropic',
  api: 'anthropic',
  baseUrl: 'https://gateway.example.com/anthropic',
  apiKey: 'sk-ant-1234567890abcdefghij1234567890',
  model: 'claude-sonnet-4-6',
}

function makeLaunch(
  tool: Launch['session']['tool'],
  home: string,
  provider: Provider | null,
  model: string | null = null,
): Launch {
  const adapter = harness(tool)
  const conversation = tool === 'kimi' ? 'session_test123' : tool === 'nex' ? '0e90f078' : uuid
  const base = record(home, tool, conversation)
  const session = {
    ...base,
    storage: adapter.storage(home),
    config: { ...base.config, model, provider: provider?.id ?? null },
  }
  return {
    session,
    conversation: '',
    executable: `/usr/local/bin/${adapter.command}`,
    environment: { ...adapter.storage(home), PATH: '/usr/local/bin:/usr/bin' },
    outpost: { name: 'outpost', command: '/usr/local/bin/outpost-terminal', args: ['mcp'], env: {} },
    servers: [],
    hook: ['/usr/local/bin/outpost-terminal', 'hook'],
    provider,
  }
}

test('providers are stored owner-only on the machine, and tokens stay on the machine', async t => {
  machine(t)
  const saved = await saveProvider(anthropicInput)
  assert.equal(saved.name, 'Bifrost Anthropic')
  assert.equal(saved.api, 'anthropic')
  assert.equal(saved.baseUrl, 'https://gateway.example.com/anthropic')
  assert.equal(saved.model, 'claude-sonnet-4-6')
  assert.equal(saved.hasApiKey, true)
  assert.equal('apiKey' in saved, false)
  assert.deepEqual(listProviders(), [saved])
  if (process.platform !== 'win32') assert.equal(statSync(statePath('providers.json')).mode & 0o777, 0o600)

  // Editing without apiKey keeps the stored token; supplying a new one replaces it.
  const { apiKey: _, ...withoutKey } = anthropicInput
  await saveProvider({ ...withoutKey, name: 'Bifrost Main' }, saved.id)
  assert.equal(readProviders()[0]!.apiKey, anthropicInput.apiKey)
  await saveProvider({ ...anthropicInput, name: 'Bifrost Main', apiKey: 'sk-new-token-value' }, saved.id)
  assert.equal(readProviders()[0]!.apiKey, 'sk-new-token-value')
})

test('provider settings are validated and names are unique per machine', async t => {
  machine(t)
  await saveProvider(anthropicInput)
  await assert.rejects(saveProvider({ ...anthropicInput, name: 'bifrost anthropic' }), /already exists/)
  await assert.rejects(saveProvider({ ...anthropicInput, name: 'Bad URL', baseUrl: 'ftp://example.com' }), /base URL/)
  const { apiKey: _, ...missingKey } = anthropicInput
  await assert.rejects(saveProvider({ ...missingKey, name: 'No Key' }), /API token/)
})

test('sessions reference machine providers; an in-use provider cannot be removed', async t => {
  const home = machine(t)
  tools(t, home)
  const provider = await saveProvider(anthropicInput)
  await assert.rejects(
    createSession({ name: 'Missing', rootDir: home, tool: 'claude', provider: 'f'.repeat(32) }),
    (error: Error & { field?: string }) => error.field === 'provider' && /provider was removed/.test(error.message),
  )
  const session = await createSession({ name: 'Gateway Session', rootDir: home, tool: 'claude', provider: provider.id })
  assert.equal(session.config.provider, provider.id)
  assert.equal(sessionProvider(provider.id).baseUrl, anthropicInput.baseUrl)
  await assert.rejects(removeProvider(provider.id), /used by Gateway Session/)

  const cleared = await updateSession(session.id, { revision: session.config.revision, provider: null })
  assert.equal(cleared.config.provider, null)
  await removeProvider(provider.id)
  assert.deepEqual(listProviders(), [])
})

test('existing schema v4 registry sessions without config.provider upgrade cleanly to null', async t => {
  const home = machine(t)
  tools(t, home)
  await createSession({ name: 'Legacy', rootDir: home, tool: 'claude' })
  const registryPath = statePath('registry.json')
  const raw = JSON.parse(readFileSync(registryPath, 'utf8'))
  delete raw.sessions[0].config.provider
  writeFileSync(registryPath, JSON.stringify(raw, null, 2))
  const loaded = readRegistry()
  assert.equal(loaded.sessions[0]!.config.provider, null)
})

test('Claude Code approves last 20 chars in .claude.json and configures env vars', async t => {
  const home = machine(t)
  const claudeDir = join(home, '.claude')
  mkdirSync(claudeDir, { recursive: true })
  const token = 'sk-ant-prefix-12345678901234567890'
  const suffix = token.slice(-20)
  writeFileSync(
    join(claudeDir, '.claude.json'),
    JSON.stringify({ theme: 'dark', customApiKeyResponses: { approved: ['old'], rejected: [suffix, 'other'] } }),
  )
  const provider: Provider = {
    id: 'a'.repeat(32),
    name: 'Claude GW',
    api: 'anthropic',
    baseUrl: 'https://gw.example.com/anthropic',
    apiKey: token,
    model: 'claude-sonnet-4-6',
    skipTlsVerify: false,
  }
  const launch = makeLaunch('claude', claudeDir, provider)
  const result = await harness('claude').provider(launch, provider)
  assert.equal(result.env?.ANTHROPIC_BASE_URL, provider.baseUrl)
  assert.equal(result.env?.ANTHROPIC_API_KEY, token)
  assert.equal(result.env?.ANTHROPIC_MODEL, 'claude-sonnet-4-6')
  assert.deepEqual(result.unset, ['ANTHROPIC_AUTH_TOKEN', 'CLAUDE_CODE_OAUTH_TOKEN'])
  assert.deepEqual(result.args, ['--model', 'claude-sonnet-4-6'])

  const updated = JSON.parse(readFileSync(join(claudeDir, '.claude.json'), 'utf8'))
  assert.equal(updated.theme, 'dark')
  assert.deepEqual(updated.customApiKeyResponses.approved, ['old', suffix])
  assert.deepEqual(updated.customApiKeyResponses.rejected, ['other'])

  // Idempotent on repeat approval.
  await approveClaudeApiKey(claudeDir, token)
  const again = JSON.parse(readFileSync(join(claudeDir, '.claude.json'), 'utf8'))
  assert.deepEqual(again.customApiKeyResponses.approved, ['old', suffix])
})

test('Codex configures -c model_provider for terminal and CODEX_CONFIG for chat without leaking token in argv', async t => {
  const home = machine(t)
  const provider: Provider = {
    id: 'b'.repeat(32),
    name: 'OpenAI GW',
    api: 'openai-responses',
    baseUrl: 'https://gw.example.com/v1',
    apiKey: 'sk-secret-codex',
    model: 'gpt-5.4',
    skipTlsVerify: false,
  }
  const launch = makeLaunch('codex', join(home, '.codex'), provider)
  const result = await harness('codex').provider(launch, provider)
  assert.equal(result.env?.OUTPOST_PROVIDER_API_KEY, 'sk-secret-codex')
  assert.ok(!result.args?.some(arg => arg.includes('sk-secret-codex')))
  assert.ok(result.args?.includes('model_provider="outpost"'))
  assert.ok(
    result.args?.some(
      arg =>
        arg.includes('"base_url"="https://gw.example.com/v1"') && arg.includes('"env_key"="OUTPOST_PROVIDER_API_KEY"'),
    ),
  )
  assert.equal(result.chatEnv?.MODEL_PROVIDER, 'outpost')
  const chatCfg = JSON.parse(result.chatEnv!.CODEX_CONFIG)
  assert.equal(chatCfg.model_providers.outpost.base_url, 'https://gw.example.com/v1')
  assert.equal(chatCfg.model_providers.outpost.env_key, 'OUTPOST_PROVIDER_API_KEY')
  assert.equal(chatCfg.model, 'gpt-5.4')
})

test('Kimi Code uses KIMI_MODEL_* env overlay and skips --model CLI flag', async t => {
  const home = machine(t)
  const kimiDir = join(home, '.kimi-code')
  mkdirSync(kimiDir, { recursive: true })
  writeFileSync(
    join(kimiDir, 'config.toml'),
    'default_model = "kimi-code/k3"\n\n[models."kimi-code/k3"]\nmodel = "k3"\n',
  )
  const provider: Provider = {
    id: 'c'.repeat(32),
    name: 'Kimi GW',
    api: 'anthropic',
    baseUrl: 'https://gw.example.com/anthropic',
    apiKey: 'sk-kimi-secret',
    model: null,
    skipTlsVerify: false,
  }
  const launch = makeLaunch('kimi', kimiDir, provider, 'custom-k3')
  const adapter = harness('kimi')
  const result = await adapter.provider(launch, provider)
  assert.equal(result.env?.KIMI_MODEL_NAME, 'custom-k3')
  assert.equal(result.env?.KIMI_MODEL_API_KEY, 'sk-kimi-secret')
  assert.equal(result.env?.KIMI_MODEL_BASE_URL, 'https://gw.example.com/anthropic')
  assert.equal(result.env?.KIMI_MODEL_PROVIDER_TYPE, 'anthropic')
  assert.equal(result.chatModel, null)
  assert.deepEqual(adapter.settings(launch), [])

  // Falls back to config.toml default model when neither session nor provider specifies one.
  const noModelLaunch = makeLaunch('kimi', kimiDir, provider, null)
  const fallback = await adapter.provider(noModelLaunch, provider)
  assert.equal(fallback.env?.KIMI_MODEL_NAME, 'k3')
})

test('DeepSeek Harness writes a content-hashed Cordis patch YAML without secrets on disk', async t => {
  const home = machine(t)
  const provider: Provider = {
    id: 'd'.repeat(32),
    name: 'DSH GW',
    api: 'openai-completions',
    baseUrl: 'https://gw.example.com/v1',
    apiKey: 'sk-dsh-secret',
    model: 'qwen3-coder',
    skipTlsVerify: false,
  }
  const launch = makeLaunch('deepseek', join(home, '.dsh'), provider)
  const first = await harness('deepseek').provider(launch, provider)
  const second = await harness('deepseek').provider(launch, provider)
  assert.equal(first.env?.OUTPOST_PROVIDER_API_KEY, 'sk-dsh-secret')
  assert.ok(first.chatEnv?.OUTPOST_DSH_PATCH)
  assert.equal(first.chatEnv?.OUTPOST_DSH_PATCH, second.chatEnv?.OUTPOST_DSH_PATCH)
  const yaml = readFileSync(first.chatEnv!.OUTPOST_DSH_PATCH, 'utf8')
  assert.match(yaml, /apiKeyEnv: OUTPOST_PROVIDER_API_KEY/)
  assert.match(yaml, /api: "openai-completions"/)
  assert.match(yaml, /baseURL: "https:\/\/gw\.example\.com\/v1"/)
  assert.ok(!yaml.includes('sk-dsh-secret'))
})

test('Antigravity CLI uses content-hashed --settings for Gemini and gateway env for other APIs', async t => {
  const home = machine(t)
  const gemini: Provider = {
    id: 'e'.repeat(32),
    name: 'Gemini GW',
    api: 'gemini',
    baseUrl: 'https://gemini-gw.example.com',
    apiKey: 'sk-gemini-secret',
    model: 'gemini-3-flash',
    skipTlsVerify: false,
  }
  const geminiResult = await harness('antigravity').provider(
    makeLaunch('antigravity', join(home, '.gemini'), gemini),
    gemini,
  )
  assert.equal(geminiResult.env?.GEMINI_API_KEY, 'sk-gemini-secret')
  assert.equal(geminiResult.env?.GOOGLE_GEMINI_BASE_URL, 'https://gemini-gw.example.com')
  assert.ok(geminiResult.unset?.includes('GOOGLE_API_KEY'))
  const settingsIndex = geminiResult.args?.indexOf('--settings') ?? -1
  assert.ok(settingsIndex >= 0)
  const settingsFile = geminiResult.args![settingsIndex + 1]!
  assert.deepEqual(JSON.parse(readFileSync(settingsFile, 'utf8')), { modelProvider: 'gemini' })
  assert.ok(!readFileSync(settingsFile, 'utf8').includes('sk-gemini-secret'))

  const gateway: Provider = { ...gemini, api: 'openai-completions', name: 'Enterprise GW' }
  const gwResult = await harness('antigravity').provider(
    makeLaunch('antigravity', join(home, '.gemini'), gateway),
    gateway,
  )
  assert.equal(gwResult.env?.AGY_LLM_GATEWAY_URL, gateway.baseUrl)
  assert.equal(gwResult.env?.AGY_LLM_GATEWAY_API_KEY, gateway.apiKey)
  assert.equal(gwResult.env?.AGY_LLM_GATEWAY_WIRE_PROTOCOL, 'openai')
  assert.equal(gwResult.env?.AGY_LLM_GATEWAY_MODELS, 'gemini-3-flash')
})

test('Pi and omp configure extension env vars and omp chat switches to --mode acp -e', async t => {
  const home = machine(t)
  const provider: Provider = {
    id: 'f'.repeat(32),
    name: 'Local vLLM',
    api: 'openai-completions',
    baseUrl: 'http://127.0.0.1:8000/v1',
    apiKey: 'sk-vllm',
    model: 'qwen3-8b',
    skipTlsVerify: false,
  }
  const piLaunch = makeLaunch('pi', join(home, '.pi', 'agent'), provider)
  const piResult = await harness('pi').provider(piLaunch, provider)
  assert.equal(piResult.env?.OUTPOST_PROVIDER_API_KEY, 'sk-vllm')
  assert.deepEqual(JSON.parse(piResult.env!.OUTPOST_PI_PROVIDER), {
    baseUrl: 'http://127.0.0.1:8000/v1',
    api: 'openai-completions',
    builtin: 'openai',
    model: 'qwen3-8b',
  })
  assert.deepEqual(piResult.args, ['--provider', 'outpost', '--model', 'qwen3-8b'])
  assert.deepEqual(harness('pi').settings(piLaunch), [])

  const ompLaunch = makeLaunch('omp', join(home, '.omp', 'agent'), provider)
  const ompResult = await harness('omp').provider(ompLaunch, provider)
  assert.deepEqual(ompResult.args, ['--model', 'outpost/qwen3-8b'])
  const ompChatWithProvider = harness('omp').chat('/usr/local/bin/omp', ompLaunch)
  assert.equal(ompChatWithProvider.command[1], '--mode')
  assert.equal(ompChatWithProvider.command[2], 'acp')
  assert.equal(ompChatWithProvider.command[3], '-e')
  const ompChatDefault = harness('omp').chat('/usr/local/bin/omp', makeLaunch('omp', join(home, '.omp', 'agent'), null))
  assert.deepEqual(ompChatDefault.command, ['/usr/local/bin/omp', 'acp'])
})

test('Nex generates a content-hashed overlay HOME with patched config.json and symlinked sessions', async t => {
  const home = machine(t)
  const nexDir = join(home, '.config', 'nex')
  mkdirSync(nexDir, { recursive: true })
  writeFileSync(
    join(nexDir, 'config.json'),
    JSON.stringify({
      provider: { base_url: 'https://old.example.com', api_key: 'old', model: 'old-model' },
      tools: { bash_timeout: 300 },
    }),
  )
  const provider: Provider = {
    id: '1'.repeat(32),
    name: 'Nex GW',
    api: 'openai-completions',
    baseUrl: 'https://new.example.com/v1',
    apiKey: 'sk-nex-secret',
    model: 'kimi-k3[max]',
    skipTlsVerify: false,
  }
  const launch = makeLaunch('nex', home, provider)
  const first = await harness('nex').provider(launch, provider)
  const second = await harness('nex').provider(launch, provider)
  assert.equal(first.env?.OUTPOST_PROVIDER_API_KEY, 'sk-nex-secret')
  assert.ok(first.env?.HOME && first.env.HOME !== home)
  assert.equal(first.env.HOME, second.env?.HOME)

  const overlayConfig = JSON.parse(readFileSync(join(first.env.HOME, '.config', 'nex', 'config.json'), 'utf8'))
  assert.equal(overlayConfig.provider.base_url, 'https://new.example.com/v1')
  assert.equal(overlayConfig.provider.api_key, '${OUTPOST_PROVIDER_API_KEY}')
  assert.equal(overlayConfig.provider.model, 'kimi-k3[max]')
  assert.deepEqual(overlayConfig.tools, { bash_timeout: 300 })

  const sessionsLink = join(first.env.HOME, '.config', 'nex', 'sessions')
  assert.equal(lstatSync(sessionsLink).isSymbolicLink(), true)
  assert.equal(readlinkSync(sessionsLink), join(home, '.config', 'nex', 'sessions'))
  // Real user config.json was never modified.
  const original = JSON.parse(readFileSync(join(nexDir, 'config.json'), 'utf8'))
  assert.equal(original.provider.base_url, 'https://old.example.com')
})

test('skipTlsVerify persists, summarizes, defaults on legacy records, and sets TLS env', async t => {
  machine(t)
  const saved = await saveProvider({ ...anthropicInput, skipTlsVerify: true })
  assert.equal(saved.skipTlsVerify, true)
  assert.match(providerSummary(saved), /skip TLS/)

  // Legacy providers.json entries without skipTlsVerify upgrade cleanly to false.
  const providersFile = statePath('providers.json')
  const raw = JSON.parse(readFileSync(providersFile, 'utf8'))
  delete raw[0].skipTlsVerify
  writeFileSync(providersFile, JSON.stringify(raw, null, 2))
  assert.equal(readProviders()[0]!.skipTlsVerify, false)

  const disabledEnv = await resolveProviderTlsEnv(readProviders()[0]!)
  assert.deepEqual(disabledEnv, {})

  const httpSkipEnv = await resolveProviderTlsEnv({
    ...readProviders()[0]!,
    baseUrl: 'http://127.0.0.1:8000/v1',
    skipTlsVerify: true,
  })
  assert.equal(httpSkipEnv.NODE_TLS_REJECT_UNAUTHORIZED, '0')
})

test('harness protocol compatibility helpers match single- and multi-protocol tools', () => {
  assert.equal(providerSupportsTool('anthropic', 'claude'), true)
  assert.equal(providerSupportsTool('openai-responses', 'claude'), false)
  assert.equal(providerSupportsTool('openai-responses', 'codex'), true)
  assert.equal(providerSupportsTool('anthropic', 'codex'), false)
  assert.equal(providerSupportsTool('openai-completions', 'kimi'), true)
  assert.equal(providerSupportsTool('anthropic', 'kimi'), true)
  assert.equal(providerSupportsTool('gemini', 'antigravity'), true)
  assert.equal(providerSupportsTool('openai-completions', 'antigravity'), true)
  assert.match(
    providerCompatibilityWarning({ name: 'Anthropic GW', api: 'anthropic' }, 'codex') ?? '',
    /Codex uses OpenAI \(Responses\), not Anthropic \(Messages\)/,
  )
  assert.equal(providerCompatibilityWarning({ name: 'OpenAI GW', api: 'openai-responses' }, 'codex'), null)
})

test('createSession and updateSession reject incompatible provider protocols', async t => {
  const home = machine(t)
  tools(t, home)
  const anthropic = await saveProvider(anthropicInput)
  await assert.rejects(
    createSession({ name: 'Wrong Protocol', rootDir: home, tool: 'codex', provider: anthropic.id }),
    (error: Error & { field?: string }) =>
      error.field === 'provider' && /Codex uses OpenAI \(Responses\), not Anthropic/.test(error.message),
  )

  const claudeSession = await createSession({
    name: 'Claude OK',
    rootDir: home,
    tool: 'claude',
    provider: anthropic.id,
  })
  await assert.rejects(
    updateSession(claudeSession.id, { revision: claudeSession.config.revision, tool: 'codex' }),
    (error: Error & { field?: string }) =>
      error.field === 'provider' && /Codex uses OpenAI \(Responses\), not Anthropic/.test(error.message),
  )
})
