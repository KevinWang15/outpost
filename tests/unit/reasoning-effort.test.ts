import assert from 'node:assert/strict'
import test from 'node:test'
import { previewStartCommand } from '../../shared/harnesses'
import {
  launchDraft,
  parseOptReasoningEffort,
  parseReasoningEffort,
  parseSource,
  readDraft,
  settingsChange,
} from '../../shared/sessionSettings'
import type { Session } from '../../shared/model'

test('parseReasoningEffort normalizes and validates effort strings', () => {
  assert.equal(parseReasoningEffort('low'), 'low')
  assert.equal(parseReasoningEffort('  XHIGH  '), 'xhigh')
  assert.equal(parseReasoningEffort('Max'), 'max')
  assert.equal(parseReasoningEffort('none'), 'none')
  assert.equal(parseReasoningEffort('off'), 'off')
  assert.equal(parseOptReasoningEffort('   '), null)
  assert.equal(parseOptReasoningEffort('Medium'), 'medium')

  for (const bad of ['', '   ', 'very high', 'high\nlow', 'a'.repeat(65)]) {
    assert.throws(
      () => parseReasoningEffort(bad),
      (err: unknown) => err instanceof Error && (err as { field?: string }).field === 'reasoningEffort',
      `expected reasoningEffort FieldError for ${JSON.stringify(bad)}`,
    )
  }
})

test('draft, Edit source, restart detection, and command previews handle reasoningEffort', () => {
  const draft = launchDraft({
    instructions: null,
    model: 'opus',
    contextWindow: null,
    reasoningEffort: 'high',
    mode: null,
    mcpServers: {},
    args: '',
    env: {},
    proxy: null,
    provider: null,
  })
  assert.equal(draft.reasoningEffort, 'high')
  assert.equal(readDraft({ ...draft, reasoningEffort: '  MAX ' }).reasoningEffort, 'max')

  const parsed = parseSource(
    JSON.stringify({
      name: 'dev',
      tool: 'claude',
      rootDir: '/work',
      conversation: null,
      delivery: 'auto',
      instructions: null,
      model: 'opus',
      contextWindow: null,
      reasoningEffort: 'XHigh',
      mode: null,
      mcpServers: {},
      args: '',
      env: {},
      proxy: null,
      provider: null,
    }),
  )
  assert.equal(parsed.reasoningEffort, 'xhigh')

  // Legacy Edit source JSON without reasoningEffort still parses cleanly with null.
  const legacy = parseSource(
    JSON.stringify({
      name: 'dev',
      tool: 'claude',
      rootDir: '/work',
      conversation: null,
      delivery: 'auto',
      instructions: null,
      model: 'opus',
      mode: null,
      mcpServers: {},
      args: '',
      env: {},
      proxy: null,
      provider: null,
    }),
  )
  assert.equal(legacy.reasoningEffort, null)

  const session: Session = {
    id: '550e8400-e29b-41d4-a716-446655440000',
    name: 'dev',
    tool: 'claude',
    rootDir: '/work',
    createdAt: '2026-12-28T00:00:00Z',
    lastConnectedAt: null,
    storage: { CLAUDE_CONFIG_DIR: '/root/.claude' },
    delivery: 'auto',
    config: {
      revision: 1,
      instructions: null,
      model: 'opus',
      contextWindow: null,
      reasoningEffort: null,
      mode: null,
      mcpServers: {},
      args: '',
      env: {},
      proxy: null,
      provider: null,
    },
    conversation: null,
    conversations: [],
    status: 'attached',
    driver: 'terminal',
    runningRevision: 1,
    activity: {
      state: 'idle',
      blockedKind: null,
      progress: null,
      updatedAt: null,
      completionId: null,
      detail: null,
      observation: 'current',
      observedAt: null,
    },
  }
  const change = settingsChange(session, parsed)
  assert.deepEqual(change.update, { revision: 1, reasoningEffort: 'xhigh' })
  assert.equal(change.restart, true)

  const claudePrev = previewStartCommand(
    'claude',
    { instructions: null, model: 'opus', reasoningEffort: 'max', args: '' },
    null,
  )
  assert.ok(claudePrev.command.includes('--effort max'), claudePrev.command)

  const codexPrev = previewStartCommand(
    'codex',
    { instructions: null, model: 'o3', reasoningEffort: 'off', args: '' },
    null,
  )
  assert.ok(codexPrev.command.includes('model_reasoning_effort="none"'), codexPrev.command)

  const agyPrev = previewStartCommand(
    'antigravity',
    { instructions: null, model: null, reasoningEffort: 'xhigh', args: '' },
    null,
  )
  assert.ok(agyPrev.command.includes('--effort xhigh'), agyPrev.command)

  const piPrev = previewStartCommand('pi', { instructions: null, model: null, reasoningEffort: 'none', args: '' }, null)
  assert.ok(piPrev.command.includes('--thinking off'), piPrev.command)

  const ompPrev = previewStartCommand(
    'omp',
    { instructions: null, model: null, reasoningEffort: 'high', args: '' },
    null,
  )
  assert.ok(ompPrev.command.includes('--thinking high'), ompPrev.command)
})
