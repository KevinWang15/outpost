import assert from 'node:assert/strict'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { isInternalWslDistro, parseWslListOutput } from '../../backend/wsl'
import { availableMachineMethods } from '../../backend/machineMethods'
import { Workspace } from '../../backend/workspace'
import { machineNodeCommand, transportFor } from '../../backend/transport'

test('parseWslListOutput parses UTF-16LE and UTF-8 wsl -l -q output and filters container distros', () => {
  const utf16 = Buffer.concat([
    Buffer.from([0xff, 0xfe]),
    Buffer.from(
      'Ubuntu\r\ndocker-desktop\r\ndocker-desktop-data\r\nDebian\r\nrancher-desktop\r\npodman-machine-default\r\n\r\n',
      'utf16le',
    ),
  ])
  assert.deepEqual(parseWslListOutput(utf16), ['Ubuntu', 'Debian'])

  // UTF-16LE without BOM (common on Windows `wsl.exe -l -q`)
  const utf16NoBom = Buffer.from('Ubuntu-24.04\r\ndocker-desktop\r\n', 'utf16le')
  assert.deepEqual(parseWslListOutput(utf16NoBom), ['Ubuntu-24.04'])

  // UTF-8 fallback with duplicate casing
  assert.deepEqual(parseWslListOutput(Buffer.from('Ubuntu\nubuntu\nKali-Linux\n', 'utf8')), ['Ubuntu', 'Kali-Linux'])

  assert.equal(isInternalWslDistro('docker-desktop'), true)
  assert.equal(isInternalWslDistro('docker-desktop-data'), true)
  assert.equal(isInternalWslDistro('Ubuntu'), false)
})

test('seedLocalIfNew seeds both native local and WSL machines on fresh Windows workspaces', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'outpost-wsl-seed-'))
  try {
    const workspace = new Workspace(dir)
    const seeded = await workspace.seedLocalIfNew('MY-PC', { wslDistro: 'Ubuntu' })
    assert.equal(seeded?.kind, 'local')
    assert.equal(seeded?.name, 'MY-PC')

    const targets = await workspace.list()
    assert.equal(targets.length, 2)
    assert.equal(targets[0].kind, 'local')
    assert.equal(targets[0].name, 'MY-PC')
    assert.equal(targets[1].kind, 'wsl')
    assert.equal(targets[1].name, 'Ubuntu (WSL)')
    assert.equal(targets[1].distro, 'Ubuntu')

    // Reject duplicate WSL distro (case-insensitive).
    await assert.rejects(
      workspace.add({
        kind: 'wsl',
        id: 'dup-wsl',
        name: 'Ubuntu 2',
        distro: 'ubuntu',
        createdAt: new Date().toISOString(),
      }),
      /already in this workspace/,
    )

    // Removing the WSL machine is respected — re-seeding is a no-op once workspace.json exists.
    await workspace.remove(targets[1].id)
    assert.equal(await workspace.seedLocalIfNew('MY-PC', { wslDistro: 'Ubuntu' }), null)
    const remaining = await workspace.list()
    assert.equal(remaining.length, 1)
    assert.equal(remaining[0].kind, 'local')
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('WslTransport launches commands via wsl.exe -d <distro> and sets OUTPOST_WSL_KEEPALIVE=1', () => {
  const transport = transportFor(
    {
      kind: 'wsl',
      id: 'wsl-1',
      name: 'Ubuntu (WSL)',
      distro: 'Ubuntu',
      createdAt: new Date().toISOString(),
    },
    null,
    { scope: 'local' },
  )
  const cmd = machineNodeCommand(transport, 'run/node-wsl.sock')
  assert.match(cmd.executable, /wsl\.exe$/i)
  assert.equal(cmd.args[0], '-d')
  assert.equal(cmd.args[1], 'Ubuntu')
  assert.equal(cmd.args[2], '--exec')
  assert.equal(cmd.args[3], 'sh')
  assert.equal(cmd.args[4], '-c')
  assert.match(cmd.args[5], /OUTPOST_WSL_KEEPALIVE=1/)
  assert.match(cmd.args[5], /outpost-terminal/)
  assert.match(cmd.args[5], /run\/node-wsl\.sock/)
})

test('availableMachineMethods orders local, WSL, SSH, and outbound methods and filters added machines', async () => {
  const now = new Date().toISOString()

  // Hosted mode never exposes local or WSL methods.
  assert.deepEqual(
    await availableMachineMethods({ localTargets: false }, [], { listWslDistros: async () => ['Ubuntu'] }),
    [{ kind: 'ssh' }, { kind: 'outbound' }],
  )

  // Local mode without WSL distros (e.g. Linux/macOS or Windows without WSL).
  assert.deepEqual(await availableMachineMethods({ localTargets: true }, [], { listWslDistros: async () => [] }), [
    { kind: 'local' },
    { kind: 'ssh' },
    { kind: 'outbound' },
  ])

  // Local mode on Windows with two unadded WSL distros.
  assert.deepEqual(
    await availableMachineMethods({ localTargets: true }, [], { listWslDistros: async () => ['Ubuntu', 'Debian'] }),
    [{ kind: 'local' }, { kind: 'wsl', distros: ['Ubuntu', 'Debian'] }, { kind: 'ssh' }, { kind: 'outbound' }],
  )

  // Once local and one WSL distro are added, only remaining WSL distros are offered (case-insensitive).
  assert.deepEqual(
    await availableMachineMethods(
      { localTargets: true },
      [
        { kind: 'local', id: 'local-1', name: 'MY-PC', createdAt: now },
        { kind: 'wsl', id: 'wsl-1', name: 'Ubuntu (WSL)', distro: 'ubuntu', createdAt: now },
      ],
      { listWslDistros: async () => ['Ubuntu', 'Debian'] },
    ),
    [{ kind: 'wsl', distros: ['Debian'] }, { kind: 'ssh' }, { kind: 'outbound' }],
  )

  // Once every WSL distro is added, Local WSL hides just like Local machine.
  assert.deepEqual(
    await availableMachineMethods(
      { localTargets: true },
      [
        { kind: 'local', id: 'local-1', name: 'MY-PC', createdAt: now },
        { kind: 'wsl', id: 'wsl-1', name: 'Ubuntu (WSL)', distro: 'Ubuntu', createdAt: now },
      ],
      { listWslDistros: async () => ['Ubuntu'] },
    ),
    [{ kind: 'ssh' }, { kind: 'outbound' }],
  )
})
