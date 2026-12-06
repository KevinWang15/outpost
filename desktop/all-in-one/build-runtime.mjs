// Run on the target OS and architecture (Linux x64 for the Windows/WSL edition).
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { createReadStream } from 'node:fs'
import { chmod, copyFile, cp, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import process from 'node:process'
import { URL, fileURLToPath } from 'node:url'
import { terminalService } from '../../shared/terminalService.ts'

const root = fileURLToPath(new URL('../../', import.meta.url))
const output = resolve(process.argv[2])
const stage = await mkdtemp(join(tmpdir(), 'outpost-runtime-'))
const machine = join(stage, 'machine')
const run = (cmd, args, opts = {}) => execFileSync(cmd, args, { stdio: 'inherit', ...opts })
async function sha256(file) {
  const hash = createHash('sha256')
  for await (const chunk of createReadStream(file)) hash.update(chunk)
  return hash.digest('hex')
}
try {
  await mkdir(output, { recursive: true })
  await cp(join(root, 'dist/server'), join(stage, 'dist/server'), { recursive: true })
  await cp(join(root, 'dist/client'), join(stage, 'dist/client'), { recursive: true })
  for (const file of ['package.json', 'package-lock.json', 'LICENSE', 'THIRD_PARTY_NOTICES.md'])
    await copyFile(join(root, file), join(stage, file))
  await copyFile(join(root, 'desktop/all-in-one/supervise.sh'), join(stage, 'supervise.sh'))
  await copyFile(process.execPath, join(stage, 'node'))
  await chmod(join(stage, 'node'), 0o755)
  await copyFile(resolve(dirname(process.execPath), '../LICENSE'), join(stage, 'NODE-LICENSE'))
  run('npm', ['ci', '--omit=dev', '--no-audit', '--no-fund'], {
    cwd: stage,
    env: { ...process.env, ONNXRUNTIME_NODE_INSTALL: 'skip' },
  })
  // ONNX ships native binaries for several operating systems in the same package.
  const onnx = join(stage, 'node_modules/onnxruntime-node/bin')
  for (const api of await readdir(onnx)) {
    const binaries = join(onnx, api)
    for (const os of await readdir(binaries)) {
      if (os !== process.platform) await rm(join(binaries, os), { recursive: true })
      else
        for (const cpu of await readdir(join(binaries, os)))
          if (cpu !== process.arch) await rm(join(binaries, os, cpu), { recursive: true })
    }
  }
  await mkdir(machine)
  const release =
    'https://github.com/' + terminalService.repository + '/releases/download/terminal-v' + terminalService.version
  const fetchAsset = name =>
    process.env.OUTPOST_TERMINAL_ASSET_DIR
      ? copyFile(join(process.env.OUTPOST_TERMINAL_ASSET_DIR, name), join(machine, name))
      : run('curl', [
          '--fail',
          '--silent',
          '--show-error',
          '--location',
          '--retry',
          '3',
          '--retry-all-errors',
          '--output',
          join(machine, name),
          release + '/' + name,
        ])
  await fetchAsset('SHA256SUMS')
  const sums = await readFile(join(machine, 'SHA256SUMS'), 'utf8')
  for (const platform of [
    'darwin-arm64',
    'darwin-x64',
    'linux-arm64-glibc',
    'linux-arm64-musl',
    'linux-x64-glibc',
    'linux-x64-musl',
    'windows-arm64.exe',
    'windows-x64.exe',
  ]) {
    const file = 'outpost-terminal-' + platform
    await fetchAsset(file)
    const expected = sums
      .split(/\r?\n/)
      .find(line => line.endsWith('  ' + file))
      ?.slice(0, 64)
    if ((await sha256(join(machine, file))) !== expected) throw Error('Invalid release checksum for ' + file)
  }
  const archive = join(output, 'runtime.tar.gz')
  run('tar', ['-czf', archive, '-C', stage, '.'], { env: { ...process.env, COPYFILE_DISABLE: '1' } })
  await writeFile(join(output, 'runtime.sha256'), (await sha256(archive)) + '\n')
  await copyFile(join(root, 'desktop/all-in-one/start-server.sh'), join(output, 'start-server.sh'))
} finally {
  await rm(stage, { recursive: true, force: true })
}
