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

test('workspace seeds only the local machine and deduplicates WSL targets by (distro, user)', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'outpost-wsl-seed-'))
  try {
    const workspace = new Workspace(dir)
    const seeded = await workspace.seedLocalIfNew('MY-PC')
    assert.equal(seeded?.kind, 'local')
    assert.equal(seeded?.name, 'MY-PC')
    assert.equal((await workspace.list()).length, 1)

    const now = new Date().toISOString()
    await workspace.add({ kind: 'wsl', id: 'wsl-default', name: 'Ubuntu (WSL)', distro: 'Ubuntu', createdAt: now })
    // Same distro with an explicit user (e.g. root) is allowed alongside the default user.
    await workspace.add({
      kind: 'wsl',
      id: 'wsl-root',
      name: 'Ubuntu (WSL · root)',
      distro: 'Ubuntu',
      user: 'root',
      createdAt: now,
    })

    // Reject duplicate (distro, default user) and duplicate (distro, explicit user).
    await assert.rejects(
      workspace.add({ kind: 'wsl', id: 'dup-default', name: 'Ubuntu 2', distro: 'ubuntu', createdAt: now }),
      /already in this workspace/,
    )
    await assert.rejects(
      workspace.add({
        kind: 'wsl',
        id: 'dup-root',
        name: 'Ubuntu root 2',
        distro: 'ubuntu',
        user: 'root',
        createdAt: now,
      }),
      /as "root" is already in this workspace/,
    )
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('WslTransport launches commands via wsl.exe -d <distro> (and optional -u <user>) with OUTPOST_WSL_KEEPALIVE=1', () => {
  const now = new Date().toISOString()
  const defaultTransport = transportFor(
    { kind: 'wsl', id: 'wsl-1', name: 'Ubuntu (WSL)', distro: 'Ubuntu', createdAt: now },
    null,
    { scope: 'local' },
  )
  const cmd = machineNodeCommand(defaultTransport, 'run/node-wsl.sock')
  assert.match(cmd.executable, /wsl\.exe$/i)
  assert.deepEqual(cmd.args.slice(0, 5), ['-d', 'Ubuntu', '--exec', 'sh', '-c'])
  assert.match(cmd.args[5], /OUTPOST_WSL_KEEPALIVE=1/)
  assert.match(cmd.args[5], /outpost-terminal/)
  assert.match(cmd.args[5], /run\/node-wsl\.sock/)

  const rootTransport = transportFor(
    { kind: 'wsl', id: 'wsl-root', name: 'Ubuntu (WSL · root)', distro: 'Ubuntu', user: 'root', createdAt: now },
    null,
    { scope: 'local' },
  )
  const rootCmd = machineNodeCommand(rootTransport, 'run/node-wsl-root.sock')
  assert.match(rootCmd.executable, /wsl\.exe$/i)
  assert.deepEqual(rootCmd.args.slice(0, 7), ['-d', 'Ubuntu', '-u', 'root', '--exec', 'sh', '-c'])
  assert.match(rootCmd.args[7], /OUTPOST_WSL_KEEPALIVE=1/)
})

test('availableMachineMethods always keeps Local WSL available when distros exist so users can add different Linux users', async () => {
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

  // Local mode on Windows always offers all discovered WSL distros even after one is added.
  assert.deepEqual(
    await availableMachineMethods(
      { localTargets: true },
      [
        { kind: 'local', id: 'local-1', name: 'MY-PC', createdAt: now },
        { kind: 'wsl', id: 'wsl-1', name: 'Ubuntu (WSL)', distro: 'Ubuntu', createdAt: now },
      ],
      { listWslDistros: async () => ['Ubuntu', 'Debian'] },
    ),
    [{ kind: 'wsl', distros: ['Ubuntu', 'Debian'] }, { kind: 'ssh' }, { kind: 'outbound' }],
  )
})
