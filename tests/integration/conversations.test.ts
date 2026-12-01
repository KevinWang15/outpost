import assert from 'node:assert/strict'
import { mkdir, stat } from 'node:fs/promises'
import { join } from 'node:path'
import test, { type TestContext } from 'node:test'
import type { Target } from '../../shared/model.ts'
import { SessionClient } from '../../backend/sessions.ts'
import { localMachine } from './helpers.ts'

// Native conversation identity for new sessions, run by the machine's node on a local target.
const settings: Target = {
  kind: 'local',
  id: 'coding',
  name: 'Coding',
  createdAt: '2026-09-30T00:00:00Z',
}
async function fixture(t: TestContext) {
  const { home, env, context: target } = await localMachine(t, 'outpost-coding-', settings)
  const root = join(home, "project 'quotes' é")
  await mkdir(root)
  const service = new SessionClient()
  return { home, root, env: env as Record<string, string>, service, target }
}

test(
  'new sessions have native IDs and pin their store on the machine',
  { skip: process.platform !== 'linux' },
  async t => {
    const { home, root, env, service, target } = await fixture(t)
    for (const tool of ['kimi', 'claude', 'antigravity'] as const) {
      const created = await service.create(target, { name: tool, tool, rootDir: root })
      assert.ok(created.conversation)
      assert.notEqual(created.conversation, created.id)
      assert.equal(created.status, 'ready')
      assert.ok(Object.values(created.storage).every(path => path.startsWith(home)))
    }
    // Codex names a new conversation itself and reports it with the first turn;
    // Outpost writes nothing into its store.
    const codex = await service.create(target, { name: 'codex', tool: 'codex', rootDir: root })
    assert.equal(codex.conversation, null)
    assert.ok(Object.values(codex.storage).every(path => path.startsWith(home)))
    await assert.rejects(stat(join(env.CODEX_HOME, 'sessions')))
  },
)
