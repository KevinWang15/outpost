import assert from 'node:assert/strict'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { harnessSoftware, setupTargets, type SoftwareId, type SoftwareStatus, type Target } from '../../shared/model'
import { sessionCreationOptions } from '../../shared/sessionCreation'
import { softwareReport } from '../../shared/node/softwareInspection'
import { Installations } from '../../backend/installations'
import { LocalDeployment } from '../../backend/deployment'
import type { TargetContext } from '../../backend/sessions'
import type { SoftwareService } from '../../backend/software'
import { Workspace } from '../../backend/workspace'

const target = (fields: Partial<Target> = {}) =>
  ({
    id: crypto.randomUUID(),
    createdAt: new Date().toISOString(),
    kind: 'ssh',
    name: 'dev',
    host: 'dev.example.com',
    user: 'dev',
    ...fields,
  }) as Target

test('workspace stores targets atomically with a strict schema', async t => {
  const directory = await mkdtemp(join(tmpdir(), 'outpost-workspace-'))
  t.after(() => rm(directory, { recursive: true, force: true }))
  const workspace = new Workspace(directory)
  const added = await workspace.add(target())
  await assert.rejects(workspace.add(target({ name: 'DEV' })), /name already exists/)
  const invalid = { ...target(), extra: true }
  await assert.rejects(workspace.add(invalid), /Invalid machine/)
  assert.equal((await workspace.edit(added.id, { name: 'dev-box' })).name, 'dev-box')
  await assert.rejects(workspace.edit(added.id, { name: '   ' }), /Invalid machine/)
  await workspace.setEnvironment(added.id, { home: '/root', username: 'root', uid: 0, shell: '/bin/bash' })
  const saved = JSON.parse(await readFile(join(directory, 'workspace.json'), 'utf8'))
  assert.equal(saved.version, 3)
  assert.equal(saved.targets[0].environment.home, '/root')
  await workspace.remove(added.id)
  assert.deepEqual(await workspace.list(), [])
  await writeFile(join(directory, 'workspace.json'), JSON.stringify({ ...saved, unknown: 1 }))
  await assert.rejects(workspace.list(), /no data was modified/)
})

test('one co-located machine per workspace and outbound machines rename cleanly', async t => {
  const directory = await mkdtemp(join(tmpdir(), 'outpost-setup-'))
  t.after(() => rm(directory, { recursive: true, force: true }))
  const workspace = new Workspace(directory)
  const base = { createdAt: new Date().toISOString() }
  const local = await Promise.allSettled(
    ['A', 'B'].map(name => workspace.add({ ...base, id: crypto.randomUUID(), kind: 'local', name })),
  )
  assert.equal(local.filter(item => item.status === 'fulfilled').length, 1)
  const [saved] = await workspace.list()
  assert.equal(await workspace.localNodeId(saved.id), saved.id)
  await workspace.remove(saved.id)
  const reopened = new Workspace(directory)
  const replacement = await reopened.add({ ...base, id: crypto.randomUUID(), name: 'Replacement', kind: 'local' })
  assert.notEqual(replacement.id, saved.id)
  assert.equal(await reopened.localNodeId(replacement.id), saved.id)
  const remote = await workspace.add({ ...base, id: crypto.randomUUID(), name: 'Remote', kind: 'outbound' })
  assert.equal((await workspace.edit(remote.id, { name: 'Build box' })).name, 'Build box')
})

test('seedLocalIfNew adds this computer once on fresh local workspaces and respects removal', async t => {
  const directory = await mkdtemp(join(tmpdir(), 'outpost-seed-local-'))
  t.after(() => rm(directory, { recursive: true, force: true }))
  const workspace = new Workspace(directory)

  const seeded = await workspace.seedLocalIfNew('  dev-workstation\n')
  assert.ok(seeded)
  assert.equal(seeded.kind, 'local')
  assert.equal(seeded.name, 'dev-workstation')
  assert.equal((await workspace.list()).length, 1)

  // Subsequent startups do not duplicate or alter an existing workspace.json.
  assert.equal(await workspace.seedLocalIfNew('other-host'), null)

  // Removing the seeded machine persists an empty workspace.json and never resurrects it.
  await workspace.remove(seeded.id)
  assert.deepEqual(await workspace.list(), [])
  assert.equal(await workspace.seedLocalIfNew('dev-workstation'), null)
  assert.deepEqual(await workspace.list(), [])

  // Blank hostnames fall back to "This computer".
  const fallbackDir = await mkdtemp(join(tmpdir(), 'outpost-seed-fallback-'))
  t.after(() => rm(fallbackDir, { recursive: true, force: true }))
  const fallback = await new Workspace(fallbackDir).seedLocalIfNew('   \x00 ')
  assert.equal(fallback?.name, 'This computer')

  // LocalDeployment.open seeds automatically when enabled and respects removal on reopen.
  const deployDir = await mkdtemp(join(tmpdir(), 'outpost-seed-deploy-'))
  t.after(() => rm(deployDir, { recursive: true, force: true }))
  const first = await LocalDeployment.open(deployDir, undefined, { seedLocal: true, hostname: 'my-linux-box' })
  const initialTargets = await first.workspace().list()
  assert.equal(first.localTargets, true)
  assert.equal(initialTargets.length, 1)
  assert.equal(initialTargets[0].kind, 'local')
  assert.equal(initialTargets[0].name, 'my-linux-box')
  await first.workspace().remove(initialTargets[0].id)
  const reopened = await LocalDeployment.open(deployDir, undefined, { seedLocal: true, hostname: 'my-linux-box' })
  assert.deepEqual(await reopened.workspace().list(), [])
})

test('sessionCreationOptions auto-detects installed harnesses and separates core software requirements', () => {
  const item = (id: SoftwareStatus['id'], status: SoftwareStatus['status']): SoftwareStatus => ({
    id,
    status,
    path: status === 'installed' ? `/usr/bin/${id}` : null,
    version: status === 'installed' ? '1.0.0' : null,
    detail: null,
  })
  // Core software ready + two detected harnesses.
  assert.deepEqual(
    sessionCreationOptions([
      item('bash', 'installed'),
      item('outpost-terminal', 'installed'),
      item('claude', 'missing'),
      item('codex', 'installed'),
      item('kimi', 'missing'),
      item('deepseek', 'broken'),
      item('antigravity', 'installed'),
    ]),
    { tools: ['codex', 'antigravity'], missing: [] },
  )
  // Core software ready, zero harnesses installed yet.
  assert.deepEqual(sessionCreationOptions([item('bash', 'installed'), item('outpost-terminal', 'installed')]), {
    tools: [],
    missing: [],
  })
  // Core software missing even when a harness is installed.
  assert.deepEqual(
    sessionCreationOptions([
      item('bash', 'installed'),
      item('outpost-terminal', 'missing'),
      item('claude', 'installed'),
    ]),
    { tools: ['claude'], missing: ['outpost-terminal'] },
  )
  // Windows reports omit bash; only outpost-terminal is required there.
  assert.deepEqual(sessionCreationOptions([item('outpost-terminal', 'installed'), item('claude', 'installed')]), {
    tools: ['claude'],
    missing: [],
  })
  assert.deepEqual(sessionCreationOptions([]), { tools: [], missing: ['bash', 'outpost-terminal'] })
  // Auto-setup requirements include Claude's chat adapter and always ensure core machine software.
  assert.deepEqual(harnessSoftware('claude'), ['claude', 'claude-agent-acp'])
  assert.deepEqual(harnessSoftware('codex'), ['codex'])
  assert.deepEqual(setupTargets(), ['bash', 'outpost-terminal'])
  assert.deepEqual(setupTargets(harnessSoftware('claude')), ['bash', 'outpost-terminal', 'claude', 'claude-agent-acp'])
})

test('installations run disjoint tool setups concurrently, dedupe retries, and reject overlapping or core conflicts', async t => {
  const directory = await mkdtemp(join(tmpdir(), 'outpost-install-'))
  t.after(() => rm(directory, { recursive: true, force: true }))
  const workspace = new Workspace(directory)
  const machine = await workspace.add(target())
  const calls: (readonly SoftwareId[] | undefined)[] = []
  const gates = new Map<string, () => void>()
  const keyFor = (requested?: readonly SoftwareId[]) => (requested?.length ? requested.join(',') : 'core')
  const software: SoftwareService = {
    async inspect() {
      return {
        environment: { home: '/home/dev', username: 'dev', uid: 1000, shell: '/bin/bash' },
        checkedAt: new Date().toISOString(),
        software: [],
      }
    },
    async setup(_context, output, signal, requested) {
      calls.push(requested)
      const label = keyFor(requested)
      output(`installing ${label}\n`)
      await new Promise<void>(resolve => {
        if (signal.aborted) {
          resolve()
          return
        }
        const onAbort = () => resolve()
        signal.addEventListener('abort', onAbort, { once: true })
        gates.set(label, () => {
          signal.removeEventListener('abort', onAbort)
          resolve()
        })
      })
    },
  }
  const installations = new Installations(software)
  t.after(() => installations.close())
  const owner = { userId: 'local', loginId: 'local' }
  const context = { owner, target: machine, workspace } as TargetContext

  // Disjoint tool setups run concurrently.
  const codex = await installations.start(context, ['codex'])
  const claude = await installations.start(context, ['claude', 'claude-agent-acp'])
  assert.deepEqual(codex.software, ['codex'])
  assert.deepEqual(claude.software, ['claude', 'claude-agent-acp'])
  assert.notEqual(codex.id, claude.id)
  assert.equal(installations.list(owner, machine.id).length, 2)
  assert.equal(installations.hasRunning(owner, machine.id), true)

  // Identical request while running is idempotent.
  const retry = await installations.start(context, ['codex'])
  assert.equal(retry.id, codex.id)

  // Overlapping software or core setup while tools are running returns 409 conflict.
  await assert.rejects(
    installations.start(context, ['claude-agent-acp']),
    (error: unknown) => (error as { statusCode?: number }).statusCode === 409,
  )
  await assert.rejects(
    installations.start(context),
    (error: unknown) => (error as { statusCode?: number }).statusCode === 409,
  )

  // Each concurrent job exposes its own event stream.
  const codexStream = installations.events(owner, machine.id, codex.id)
  const claudeStream = installations.events(owner, machine.id, claude.id)
  let codexText = ''
  let claudeText = ''
  codexStream.on('data', chunk => {
    codexText += String(chunk)
  })
  claudeStream.on('data', chunk => {
    claudeText += String(chunk)
  })

  // Finish codex while claude stays running.
  gates.get('codex')?.()
  await new Promise<void>(resolve => codexStream.once('end', resolve))
  assert.match(codexText, /installing codex/)
  assert.equal(installations.hasRunning(owner, machine.id), true)
  assert.equal(installations.list(owner, machine.id).find(item => item.id === codex.id)?.status, 'succeeded')
  assert.equal(installations.list(owner, machine.id).find(item => item.id === claude.id)?.status, 'running')

  // Finish claude, then verify core setup blocks concurrent tool setups.
  gates.get('claude,claude-agent-acp')?.()
  await new Promise<void>(resolve => claudeStream.once('end', resolve))
  assert.match(claudeText, /installing claude,claude-agent-acp/)
  assert.equal(installations.hasRunning(owner, machine.id), false)

  const core = await installations.start(context)
  assert.deepEqual(core.software, ['bash', 'outpost-terminal'])
  const closedForm = new AbortController()
  const cancelled = installations.waitForCore(owner, machine.id, closedForm.signal)
  closedForm.abort()
  await assert.rejects(cancelled, { name: 'AbortError' })
  assert.equal(core.status, 'running')
  const ready = installations.waitForCore(owner, machine.id, AbortSignal.timeout(5000))
  await assert.rejects(
    installations.start(context, ['kimi']),
    (error: unknown) => (error as { statusCode?: number }).statusCode === 409,
  )
  gates.get('core')?.()
  await ready
  assert.equal(core.status, 'succeeded')
  await installations.close()
  assert.deepEqual(calls, [['codex'], ['claude', 'claude-agent-acp'], undefined])
})

test('installations dismiss finished or failed setups without disturbing running ones', async t => {
  const directory = await mkdtemp(join(tmpdir(), 'outpost-install-dismiss-'))
  t.after(() => rm(directory, { recursive: true, force: true }))
  const workspace = new Workspace(directory)
  const machine = await workspace.add(target())
  let releaseRunning!: () => void
  const software: SoftwareService = {
    async inspect() {
      return {
        environment: { home: '/home/dev', username: 'dev', uid: 1000, shell: '/bin/bash' },
        checkedAt: new Date().toISOString(),
        software: [],
      }
    },
    async setup(_context, _output, signal, requested) {
      if (requested?.[0] === 'codex') {
        await new Promise<void>(resolve => {
          signal.addEventListener('abort', () => resolve(), { once: true })
          releaseRunning = resolve
        })
        return
      }
      throw new Error(`failed ${requested?.[0]}`)
    },
  }
  const installations = new Installations(software)
  t.after(() => installations.close())
  const owner = { userId: 'local', loginId: 'local' }
  const context = { owner, target: machine, workspace } as TargetContext

  const running = await installations.start(context, ['codex'])
  const failedPi = await installations.start(context, ['pi'])
  const failedOmp = await installations.start(context, ['omp'])
  // Wait for the two failing setups to settle.
  await new Promise<void>(resolve => installations.events(owner, machine.id, failedPi.id).resume().once('end', resolve))
  await new Promise<void>(resolve =>
    installations.events(owner, machine.id, failedOmp.id).resume().once('end', resolve),
  )

  // Cannot dismiss a running job.
  await assert.rejects(
    installations.dismiss(owner, machine.id, running.id),
    (error: unknown) => (error as { statusCode?: number }).statusCode === 409,
  )

  // Dismissing a single failed job removes only that job.
  await installations.dismiss(owner, machine.id, failedPi.id)
  assert.deepEqual(
    installations.list(owner, machine.id).map(item => item.id),
    [failedOmp.id, running.id],
  )

  // Bulk dismiss clears remaining failed jobs while leaving running jobs intact.
  await installations.dismiss(owner, machine.id)
  assert.deepEqual(
    installations.list(owner, machine.id).map(item => item.id),
    [running.id],
  )

  releaseRunning()
  await installations.close()
})

test('softwareReport surfaces missing Linux clipboard packages as non-blocking warnings', () => {
  const marker = 'OUTPOST_SOFTWARE_test'
  const base = ['', marker, '/home/dev', '1000', 'dev', '/bin/bash', 'bash', '/usr/bin/bash', '0', '5.2.0', 'END']

  const missing = softwareReport(['bash'], marker, {
    code: 0,
    stdout: [...base, 'CLIPBOARD', 'missing:xvfb,gir1.2-gtk-3.0', ''].join('\0'),
    stderr: '',
  })
  assert.equal(missing.warnings?.length, 1)
  assert.match(missing.warnings![0], /missing xvfb, gir1\.2-gtk-3\.0/)
  assert.match(missing.warnings![0], /fall back to file paths/)

  const ok = softwareReport(['bash'], marker, {
    code: 0,
    stdout: [...base, 'CLIPBOARD', 'ok', ''].join('\0'),
    stderr: '',
  })
  assert.equal(ok.warnings, undefined)

  // Older machine binaries that stop right after END\0 remain valid without warnings.
  const legacy = softwareReport(['bash'], marker, {
    code: 0,
    stdout: [...base, ''].join('\0'),
    stderr: '',
  })
  assert.equal(legacy.warnings, undefined)

  // WSL keepalive warnings are surfaced alongside clipboard warnings without breaking existing fields.
  const wslDisabled = softwareReport(['bash'], marker, {
    code: 0,
    stdout: [...base, 'CLIPBOARD', 'ok', 'WSL_KEEPALIVE', 'interop-disabled', ''].join('\0'),
    stderr: '',
  })
  assert.equal(wslDisabled.warnings?.length, 1)
  assert.match(wslDisabled.warnings![0], /WSL interop is disabled/)

  const wslOk = softwareReport(['bash'], marker, {
    code: 0,
    stdout: [...base, 'CLIPBOARD', 'ok', 'WSL_KEEPALIVE', 'ok', ''].join('\0'),
    stderr: '',
  })
  assert.equal(wslOk.warnings, undefined)
})
