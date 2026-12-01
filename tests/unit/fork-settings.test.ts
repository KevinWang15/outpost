// A fork's suggested name and worktree, which Outpost Desktop computes the same way
// (fork_name and worktree_path in desktop/native/workspace/session_form.rs).
import assert from 'node:assert/strict'
import test from 'node:test'
import { forkName, worktreePath } from '../../shared/sessionSettings'

test('a fork is named after its source, numbered past names the machine has', () => {
  assert.equal(forkName('Billing', []), 'Billing (fork)')
  assert.equal(forkName('Billing', ['billing (FORK)']), 'Billing (fork 2)')
  assert.equal(forkName('Billing', ['Billing (fork)', 'Billing (fork 2)']), 'Billing (fork 3)')
  const long = forkName('x'.repeat(80), [])
  assert.equal([...long].length, 80)
  assert.ok(long.endsWith('x (fork)'))
})

test('a worktree sits beside the source directory, named after the branch in dash case', () => {
  assert.equal(worktreePath('~/app', 'feature/NewLogin_API'), '~/app-feature-new-login-api')
  assert.equal(worktreePath('~/app/', 'fix/HTTPError'), '~/app-fix-http-error')
  assert.equal(worktreePath('/', 'main'), '/-main')
  assert.equal(worktreePath('~/app', '  '), '')
  assert.equal(worktreePath('~/app', 'Ünïcode/Zweig'), '~/app-ünïcode-zweig')
})
