import assert from 'node:assert/strict'
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { parseWslDistroFromPath, startWslKeepalive, type WslKeepaliveStatus } from '../../shared/node/wslKeepalive'

test('parseWslDistroFromPath extracts distro names and rejects unsafe paths', () => {
  assert.equal(parseWslDistroFromPath('\\\\wsl.localhost\\Ubuntu\\\n'), 'Ubuntu')
  assert.equal(parseWslDistroFromPath('\\\\wsl$\\Ubuntu-24.04\\'), 'Ubuntu-24.04')
  assert.equal(parseWslDistroFromPath('\\\\wsl.localhost\\My Distro\\'), 'My Distro')
  assert.equal(parseWslDistroFromPath('C:\\Users\\dev'), null)
  assert.equal(parseWslDistroFromPath('\\\\wsl.localhost\\bad;cmd\\'), null)
})

test('startWslKeepalive holds FIFO until stop() and deduplicates nested calls', async () => {
  if (process.platform === 'win32') return
  const dir = mkdtempSync(join(tmpdir(), 'outpost-wsl-ka-'))
  try {
    // Mock wsl.exe: skips `-d <distro> -u <user> --exec` and execs the target command directly.
    const mockWsl = join(dir, 'mock-wsl.sh')
    writeFileSync(
      mockWsl,
      '#!/bin/sh\nwhile [ "$#" -gt 0 ]; do\n  if [ "$1" = "--exec" ]; then shift; exec "$@"; fi\n  shift\ndone\nexit 2\n',
      { mode: 0o700 },
    )
    const stateDir = join(dir, 'state')
    const prevEnv = process.env.OUTPOST_WSL_KEEPALIVE
    delete process.env.OUTPOST_WSL_KEEPALIVE
    try {
      const handle = startWslKeepalive({
        stateDir,
        label: 'test',
        forceWsl: true,
        distro: 'Ubuntu',
        interopSocket: '/dev/null',
        wslExe: mockWsl,
        cDrive: dir,
        readyTimeoutMs: 3000,
      })
      assert.equal(handle.started, true)
      assert.equal(await handle.ready, true)
      assert.equal(process.env.OUTPOST_WSL_KEEPALIVE, '1')

      // A nested call inherits OUTPOST_WSL_KEEPALIVE=1 and does not spawn a second holder.
      const nested = startWslKeepalive({
        stateDir,
        label: 'nested',
        forceWsl: true,
        distro: 'Ubuntu',
        interopSocket: '/dev/null',
        wslExe: mockWsl,
        cDrive: dir,
      })
      assert.equal(nested.started, false)
      assert.equal(nested.reason, 'already-held')

      const statusPath = join(stateDir, 'run', 'wsl-keepalive.json')
      const status = JSON.parse(readFileSync(statusPath, 'utf8')) as WslKeepaliveStatus
      assert.equal(status.ok, true)
      assert.equal(status.distro, 'Ubuntu')
      assert.equal(status.pid, process.pid)
      assert.ok(status.holderPid && status.holderPid > 0)

      // Holder is alive before stop().
      process.kill(status.holderPid, 0)

      // Stopping closes the FIFO write end, causing the holder to exit immediately.
      handle.stop()
      const deadline = Date.now() + 2000
      let alive = true
      while (Date.now() < deadline) {
        try {
          process.kill(status.holderPid, 0)
        } catch {
          alive = false
          break
        }
        await new Promise(resolve => setTimeout(resolve, 25))
      }
      assert.equal(alive, false)
      assert.equal(existsSync(statusPath), false)
      assert.equal(process.env.OUTPOST_WSL_KEEPALIVE, undefined)
    } finally {
      if (prevEnv === undefined) delete process.env.OUTPOST_WSL_KEEPALIVE
      else process.env.OUTPOST_WSL_KEEPALIVE = prevEnv
    }
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('startWslKeepalive records warning status when the holder fails to start', async () => {
  if (process.platform === 'win32') return
  const dir = mkdtempSync(join(tmpdir(), 'outpost-wsl-ka-fail-'))
  try {
    const failingWsl = join(dir, 'fail-wsl.sh')
    writeFileSync(failingWsl, '#!/bin/sh\nexit 1\n', { mode: 0o700 })
    const stateDir = join(dir, 'state')
    const warnings: string[] = []
    const handle = startWslKeepalive({
      stateDir,
      label: 'failtest',
      forceWsl: true,
      respectParentHold: false,
      distro: 'Ubuntu',
      interopSocket: '/dev/null',
      wslExe: failingWsl,
      cDrive: dir,
      readyTimeoutMs: 2000,
      onWarning: msg => warnings.push(msg),
    })
    assert.equal(await handle.ready, false)
    assert.equal(warnings.length, 1)
    assert.match(warnings[0], /WSL keepalive/)
    const status = JSON.parse(readFileSync(join(stateDir, 'run', 'wsl-keepalive.json'), 'utf8')) as WslKeepaliveStatus
    assert.equal(status.ok, false)
    handle.stop()
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})
