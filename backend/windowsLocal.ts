import { createHash } from 'node:crypto'
import { createReadStream } from 'node:fs'
import { copyFile, mkdir, mkdtemp, rm } from 'node:fs/promises'
import { homedir } from 'node:os'
import { dirname, join } from 'node:path'
import { runCommand } from '../shared/node/process'
import { machineServiceFilename, terminalService } from '../shared/terminalService'
import type { MachineAssets } from './machineAssets'

export const windowsMachineExecutable = () => join(homedir(), '.outpost', 'bin', machineServiceFilename('win32'))

/** Use the same verified asset and ownership check as an SSH enrollment, without a shell. */
export async function ensureWindowsLocalService(assets: MachineAssets, socket: string, signal: AbortSignal) {
  const executable = windowsMachineExecutable()
  const options = { signal, timeoutMs: 30_000 }
  const version = `outpost-terminal ${terminalService.version} protocol ${terminalService.protocol}`
  const current = await runCommand(
    { executable, args: ['--version', '--socket', socket], label: 'Machine service' },
    '',
    options,
  ).catch(error => {
    signal.throwIfAborted()
    return { code: 1, stdout: '', stderr: String(error) }
  })
  if (current.code === 0 && current.stdout.trim() === version) return false
  const asset = await assets.service('windows-' + process.arch)
  const bin = dirname(executable)
  await mkdir(bin, { recursive: true })
  const stage = await mkdtemp(join(bin, '.setup.'))
  try {
    const source = join(stage, 'machine.exe')
    await copyFile(asset.path, source)
    const hash = createHash('sha256')
    for await (const bytes of createReadStream(source)) hash.update(bytes)
    if (hash.digest('hex') !== asset.sha256) throw Error('Windows machine service checksum mismatch.')
    const command = { executable: source, label: 'Machine service setup' }
    const probe = await runCommand({ ...command, args: ['--version'] }, '', options)
    if (probe.code !== 0 || probe.stdout.trim() !== version) throw Error('Unexpected Windows machine service build.')
    const enrolled = await runCommand({ ...command, args: ['enroll', '--install', 'ssh', socket] }, '', options)
    if (enrolled.code !== 0) throw Error(enrolled.stderr.trim() || 'Local machine enrollment failed.')
    return true
  } finally {
    await rm(stage, { recursive: true, force: true })
  }
}
