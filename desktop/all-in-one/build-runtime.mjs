// Build on the same OS and architecture as the packaged server.
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { createReadStream } from 'node:fs'
import { chmod, copyFile, cp, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join, resolve, toNamespacedPath } from 'node:path'
import process from 'node:process'
import { URL, fileURLToPath } from 'node:url'
import { outpostReleaseAssets } from '../../shared/outpostRelease.ts'

const root = fileURLToPath(new URL('../../', import.meta.url))
const output = resolve(process.argv[2])
const stage = await mkdtemp(join(tmpdir(), 'outpost-runtime-'))
const machine = join(stage, 'machine')
const windows = process.platform === 'win32'
const nodeDir = dirname(process.execPath)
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
  if (!windows) await copyFile(join(root, 'desktop/all-in-one/supervise.sh'), join(stage, 'supervise.sh'))
  await copyFile(process.execPath, join(stage, windows ? 'node.exe' : 'node'))
  if (!windows) await chmod(join(stage, 'node'), 0o755)
  await copyFile(resolve(nodeDir, windows ? 'LICENSE' : '../LICENSE'), join(stage, 'NODE-LICENSE'))
  const npmDir = join(nodeDir, 'node_modules/npm')
  run(
    windows ? process.execPath : 'npm',
    [...(windows ? [join(npmDir, 'bin/npm-cli.js')] : []), 'ci', '--omit=dev', '--no-audit', '--no-fund'],
    {
      cwd: stage,
      env: { ...process.env, ONNXRUNTIME_NODE_INSTALL: 'skip' },
    },
  )
  if (windows) {
    // Native Windows tool setup uses npm. Its command shim must find our bundled node.exe.
    await cp(npmDir, join(stage, 'node_modules/npm'), { recursive: true })
    await copyFile(join(nodeDir, 'npm.cmd'), join(stage, 'npm.cmd'))
  }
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
          outpostReleaseAssets + '/' + name,
        ])
  await fetchAsset('SHA256SUMS')
  const sums = await readFile(join(machine, 'SHA256SUMS'), 'utf8')
  const verified = []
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
    verified.push(expected + '  ' + file)
  }
  // The public manifest covers all downloads. The runtime carries only its own files.
  await writeFile(join(machine, 'SHA256SUMS'), verified.join('\n') + '\n')
  const archive = join(output, windows ? 'runtime.zip' : 'runtime.tar.gz')
  if (windows) {
    await rm(archive, { force: true })
    run(
      join(process.env.SystemRoot, 'System32/WindowsPowerShell/v1.0/powershell.exe'),
      [
        '-NoProfile',
        '-NonInteractive',
        '-Command',
        "$ErrorActionPreference='Stop'; Add-Type -AssemblyName System.IO.Compression.FileSystem; " +
          '[IO.Compression.ZipFile]::CreateFromDirectory($env:OUTPOST_ARCHIVE_SOURCE,$env:OUTPOST_ARCHIVE_PATH)',
      ],
      {
        env: {
          ...process.env,
          OUTPOST_ARCHIVE_SOURCE: toNamespacedPath(stage),
          OUTPOST_ARCHIVE_PATH: toNamespacedPath(archive),
        },
      },
    )
  } else {
    run('tar', ['-czf', archive, '-C', stage, '.'], { env: { ...process.env, COPYFILE_DISABLE: '1' } })
  }
  await writeFile(join(output, 'runtime.sha256'), (await sha256(archive)) + '\n')
  const launcher = windows ? 'start-server.ps1' : 'start-server.sh'
  await copyFile(join(root, 'desktop/all-in-one', launcher), join(output, launcher))
} finally {
  await rm(stage, { recursive: true, force: true })
}
