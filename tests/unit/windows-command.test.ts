import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { platformCommand } from '../../machine/windows.ts'

test('Windows preserves MCP overrides through an npm-installed CLI', { skip: process.platform !== 'win32' }, t => {
  const prefix = mkdtempSync(join(tmpdir(), 'Outpost test '))
  t.after(() => rmSync(prefix, { recursive: true, force: true }))
  const bin = join(prefix, 'node_modules', 'fixture', 'bin')
  mkdirSync(bin, { recursive: true })
  writeFileSync(join(bin, 'args.js'), 'console.log(JSON.stringify(process.argv.slice(2)))')
  const shim = join(prefix, 'fixture.cmd')
  writeFileSync(shim, 'SET "_prog=node"\r\n"%_prog%"  "%dp0%\\node_modules\\fixture\\bin\\args.js" %*\r\n')
  const args = ['-c', 'mcp_servers.outpost={"command"="C:\\\\Program Files\\\\Outpost","args"=["mcp"]}', '', 'tail\\']
  for (const extra of ['', "'user argument with spaces'"]) {
    const [program, argv] = platformCommand(shim, args, extra)
    const found = JSON.parse(execFileSync(program, argv, { encoding: 'utf8' }))
    assert.deepEqual(found, extra ? [...args, 'user argument with spaces'] : args)
  }
})
