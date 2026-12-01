import assert from 'node:assert/strict'
import { randomUUID } from 'node:crypto'
import { mkdir, readFile, readdir, stat, symlink, writeFile, utimes } from 'node:fs/promises'
import { join } from 'node:path'
import test, { type TestContext } from 'node:test'
import type { Session, Target } from '../../shared/model.ts'
import { SessionClient } from '../../backend/sessions.ts'
import { localMachine } from './helpers.ts'

// Native conversation identity and allocation, run by the machine's node on a local target.
const settings: Target = {
  kind: 'local',
  id: 'coding',
  name: 'Coding',
  createdAt: '2026-09-30T00:00:00Z',
}
const jsonl = (records: unknown[]) => records.map(record => JSON.stringify(record)).join('\n') + '\n'
async function fixture(t: TestContext) {
  const { home, env, context: target } = await localMachine(t, 'outpost-coding-', settings)
  const root = join(home, "project 'quotes' é")
  await mkdir(root)
  const service = new SessionClient()
  const put = async (path: string, content: string) => {
    await mkdir(join(path, '..'), { recursive: true })
    await writeFile(path, content)
  }
  return { home, root, env: env as Record<string, string>, service, put, target }
}

test(
  'new sessions have native IDs and pin their store on the machine',
  { skip: process.platform !== 'linux' },
  async t => {
    const { home, root, env, service, target } = await fixture(t)
    for (const tool of ['codex', 'kimi', 'claude', 'antigravity'] as const) {
      const created = await service.create(target, { name: tool, tool, rootDir: root })
      assert.notEqual(created.conversation, created.id)
      assert.equal(created.status, 'ready')
      assert.ok(Object.values(created.storage).every(path => path.startsWith(home)))
    }
    assert.equal(
      (await stat(join(env.CODEX_HOME, 'sessions', ...new Date().toISOString().slice(0, 10).split('-')))).isDirectory(),
      true,
    )
  },
)

test(
  'fresh Codex allocation resolves a real provider and template selection isolates the new conversation',
  { skip: process.platform !== 'linux' },
  async t => {
    const { root, env, service, put, home, target } = await fixture(t)
    const readMeta = async (session: Session) => {
      const date = new Date().toISOString().slice(0, 10).split('-')
      const directory = join(env.CODEX_HOME, 'sessions', ...date)
      const name = (await readdir(directory)).find(name => name.endsWith(session.conversation + '.jsonl'))!
      const records = (await readFile(join(directory, name), 'utf8'))
        .trim()
        .split('\n')
        .map(line => JSON.parse(line))
      assert.equal(records.length, 1, 'allocation does not copy conversation turns')
      return records[0].payload
    }
    const fresh = await service.create(target, { name: 'Fresh', tool: 'codex', rootDir: root })
    assert.equal((await readMeta(fresh)).model_provider, 'fixture', 'a fresh store never reserves an empty provider')
    const templateId = randomUUID()
    const metadata = {
      id: templateId,
      source: 'cli',
      cwd: '/old-project',
      originator: 'codex_cli',
      cli_version: 'old-build',
      model_provider: 'fixture',
      runtime_workspace_roots: ['/old-project'],
      context_window: { window_id: randomUUID(), window_ordinal: 0 },
      build_specific: 'native-shape',
      base_instructions: { text: 'PRIVATE_OLD_INSTRUCTIONS' },
      git: { commit_hash: 'old-checkout' },
      history_base: { thread_id: templateId },
      parent_thread_id: templateId,
      forked_from_id: templateId,
      agent_role: 'old-subagent',
    }
    const template = join(env.CODEX_HOME, 'sessions', `rollout-template-${templateId}.jsonl`)
    await put(
      template,
      jsonl([
        { type: 'session_meta', payload: metadata },
        { type: 'response_item', payload: { content: 'PRIVATE_OLD_CONVERSATION' } },
      ]),
    )
    await utimes(template, new Date('2026-01-01'), new Date('2026-01-01'))
    for (let index = 0; index < 22; index++) {
      await put(
        join(env.CODEX_HOME, 'sessions', `rollout-manager-${index}.jsonl`),
        jsonl([{ type: 'session_meta', payload: { ...metadata, id: randomUUID(), originator: 'outpost' } }]),
      )
    }
    await put(join(env.CODEX_HOME, 'sessions', 'rollout-malformed.jsonl'), '[]\n')
    await put(join(env.CODEX_HOME, 'sessions', 'rollout-null.jsonl'), 'null\n')
    await put(join(env.CODEX_HOME, 'sessions', 'rollout-payload.jsonl'), jsonl([{ type: 'session_meta', payload: [] }]))
    await put(join(env.CODEX_HOME, 'sessions', 'rollout-deep.jsonl'), '['.repeat(1200) + '0' + ']'.repeat(1200) + '\n')
    await put(join(env.CODEX_HOME, 'sessions', 'rollout-partial.jsonl'), '{"type":"session_meta"')
    await put(join(env.CODEX_HOME, 'sessions', 'rollout-oversized.jsonl'), 'x'.repeat(128 * 1024 + 1) + '\n')
    await put(
      join(env.CODEX_HOME, 'sessions', 'rollout-obsolete.jsonl'),
      jsonl([
        {
          type: 'session_meta',
          payload: { ...metadata, model_provider: 'deleted-provider', build_specific: 'wrong-provider' },
        },
      ]),
    )
    await put(
      join(env.CODEX_HOME, 'sessions', 'rollout-subagent.jsonl'),
      jsonl([
        {
          type: 'session_meta',
          payload: { ...metadata, source: { subagent: 'spawn' }, build_specific: 'wrong-agent' },
        },
      ]),
    )
    const outside = join(home, 'outside.jsonl')
    await put(outside, jsonl([{ type: 'session_meta', payload: { ...metadata, build_specific: 'outside-store' } }]))
    await symlink(outside, join(env.CODEX_HOME, 'sessions', 'rollout-escape.jsonl'))
    await symlink(join(home, 'missing'), join(env.CODEX_HOME, 'sessions', 'rollout-broken.jsonl'))
    const next = await service.create(target, { name: 'Template', tool: 'codex', rootDir: root })
    const meta = await readMeta(next)
    assert.equal(
      meta.build_specific,
      'native-shape',
      'manager-created or malformed neighbors do not crowd out a real template',
    )
    assert.equal(meta.id, next.conversation)
    assert.equal(meta.session_id, next.conversation)
    assert.equal(meta.model_provider, 'fixture')
    assert.equal(meta.cli_version, '0.159.2-fixture')
    assert.equal(meta.cwd, root)
    assert.deepEqual(meta.runtime_workspace_roots, [root])
    assert.notEqual(meta.context_window.window_id, metadata.context_window.window_id)
    assert.equal(meta.base_instructions, null)
    for (const field of ['git', 'history_base', 'parent_thread_id', 'forked_from_id', 'agent_role'])
      assert.equal(meta[field], undefined)
    assert.equal(JSON.stringify(meta).includes('PRIVATE_OLD_'), false)
    assert.equal((await readFile(join(home, '.outpost/registry.json'), 'utf8')).includes('PRIVATE_OLD_'), false)
  },
)
