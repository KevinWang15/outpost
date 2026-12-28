import assert from 'node:assert/strict'
import test from 'node:test'
import { previewStartCommand } from '../../shared/harnesses'
import {
  formatContextWindow,
  launchDraft,
  parseContextWindow,
  parseOptContextWindow,
  parseSource,
  readDraft,
  settingsChange,
} from '../../shared/sessionSettings'
import type { Session } from '../../shared/model'

test('parseContextWindow parses shorthand and numeric token counts', () => {
  assert.equal(parseContextWindow('200k'), 200_000)
  assert.equal(parseContextWindow('500K'), 500_000)
  assert.equal(parseContextWindow('1m'), 1_000_000)
  assert.equal(parseContextWindow('1M'), 1_000_000)
  assert.equal(parseContextWindow('1.5M'), 1_500_000)
  assert.equal(parseContextWindow('1.25m'), 1_250_000)
  assert.equal(parseContextWindow('200 k'), 200_000)
  assert.equal(parseContextWindow('128000'), 128_000)
  assert.equal(parseContextWindow('1,000,000'), 1_000_000)
  assert.equal(parseContextWindow('262_144'), 262_144)
  assert.equal(parseOptContextWindow('   '), null)
  assert.equal(parseOptContextWindow('500K'), 500_000)

  for (const bad of [
    '',
    'abc',
    '200kb',
    '200.5',
    '1.',
    '.',
    ',1000',
    '1000,',
    '1,,000',
    '-200k',
    '500',
    '0k',
    '101M',
  ]) {
    assert.throws(
      () => parseContextWindow(bad),
      (err: unknown) => err instanceof Error && (err as { field?: string }).field === 'contextWindow',
      `expected contextWindow FieldError for ${JSON.stringify(bad)}`,
    )
  }
})

test('formatContextWindow round-trips cleanly', () => {
  assert.equal(formatContextWindow(200_000), '200k')
  assert.equal(formatContextWindow(500_000), '500k')
  assert.equal(formatContextWindow(1_000_000), '1M')
  assert.equal(formatContextWindow(1_500_000), '1.5M')
  assert.equal(formatContextWindow(262_144), '262144')
  for (const tokens of [1_000, 128_000, 200_000, 262_144, 500_000, 1_000_000, 1_500_000, 2_000_000]) {
    assert.equal(parseContextWindow(formatContextWindow(tokens)), tokens)
  }
})

test('draft, Edit source, restart detection, and Codex preview handle contextWindow', () => {
  const draft = launchDraft({
    instructions: null,
    model: 'o3',
    contextWindow: 500_000,
    reasoningEffort: null,
    mode: null,
    mcpServers: {},
    args: '',
    env: {},
    proxy: null,
    provider: null,
  })
  assert.equal(draft.contextWindow, '500k')
  assert.equal(readDraft({ ...draft, contextWindow: '1M' }).contextWindow, 1_000_000)

  const parsed = parseSource(
    JSON.stringify({
      name: 'dev',
      tool: 'codex',
      rootDir: '/work',
      conversation: null,
      delivery: 'auto',
      instructions: null,
      model: 'o3',
      contextWindow: '500K',
      mode: null,
      mcpServers: {},
      args: '',
      env: {},
      proxy: null,
      provider: null,
    }),
  )
  assert.equal(parsed.contextWindow, 500_000)

  const session: Session = {
    id: '550e8400-e29b-41d4-a716-446655440000',
    name: 'dev',
    tool: 'codex',
    rootDir: '/work',
    createdAt: '2026-12-25T00:00:00Z',
    lastConnectedAt: null,
    storage: { CODEX_HOME: '/root/.codex' },
    delivery: 'auto',
    config: {
      revision: 1,
      instructions: null,
      model: 'o3',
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
  assert.deepEqual(change.update, { revision: 1, contextWindow: 500_000 })
  assert.equal(change.restart, true)

  const preview = previewStartCommand(
    'codex',
    { instructions: null, model: 'o3', contextWindow: 500_000, args: '' },
    null,
  )
  assert.ok(preview.command.includes('model_context_window=500000'), preview.command)
})
