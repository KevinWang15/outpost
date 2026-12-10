import assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import {
  effectiveProviderModel,
  providerCompatibilityWarning,
  providerModelWarning,
  providerRequiresModel,
} from '../../shared/providers'

describe('provider rules and model resolution', () => {
  it('requires an explicit model for Kimi 3rd-party providers and resolves session over provider default', () => {
    assert.equal(providerRequiresModel('openai-completions', 'kimi'), true)
    assert.equal(providerRequiresModel('anthropic', 'kimi'), true)
    assert.equal(providerRequiresModel('anthropic', 'claude'), false)
    assert.equal(providerRequiresModel('openai-responses', 'codex'), false)

    assert.equal(effectiveProviderModel({ model: 'gateway/default' }, 'gateway/override'), 'gateway/override')
    assert.equal(effectiveProviderModel({ model: 'gateway/default' }, '   '), 'gateway/default')
    assert.equal(effectiveProviderModel({ model: null }, 'gateway/override'), 'gateway/override')
    assert.equal(effectiveProviderModel({ model: null }, ''), null)
  })

  it('warns when Kimi uses a 3rd-party provider without a model on either provider or session', () => {
    const gateway = { id: 'a'.repeat(32), name: 'Company Gateway', api: 'openai-completions' as const, model: null }
    assert.match(providerModelWarning(gateway, 'kimi', '') ?? '', /requires a model ID/)
    assert.equal(providerModelWarning(gateway, 'kimi', 'moonshot/k3.1-pro'), null)
    assert.equal(providerModelWarning({ ...gateway, model: 'moonshot/k3.1-pro' }, 'kimi', ''), null)
    assert.equal(providerModelWarning(gateway, 'antigravity', ''), null)
    assert.match(providerCompatibilityWarning(gateway, 'claude') ?? '', /Claude Code uses Anthropic/)
  })
})
