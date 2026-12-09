// Package the host architecture. CI uses a matching Rust target for each installer.
import { outpostVersion } from '../../shared/outpostRelease.ts'
import { rustNotices } from './rust-notices.mjs'
import { execFileSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { chmod, copyFile, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const desktop = fileURLToPath(new URL('../', import.meta.url))
const root = dirname(desktop.replace(/\/$/, ''))
const allInOne = process.argv.includes('--all-in-one')
const product = 'Outpost'
const assetName = allInOne ? product : 'Outpost-Desktop'
const executable = allInOne ? 'outpost-all-in-one' : 'outpost'
const profile = process.argv.includes('--debug') ? 'debug' : 'release'
const cargo = JSON.parse(
  execFileSync('cargo', ['metadata', '--no-deps', '--format-version', '1'], { cwd: desktop, encoding: 'utf8' }),
)
const version = allInOne ? outpostVersion : cargo.packages.find(pkg => pkg.name === 'outpost-desktop').version
const exeSuffix = process.platform === 'win32' ? '.exe' : ''
const bin = join(cargo.target_directory, profile, executable + exeSuffix)
const output = join(desktop, 'release', ...(allInOne ? ['all-in-one'] : []))
const staging = await mkdtemp(join(tmpdir(), 'outpost-package-'))
await mkdir(output, { recursive: true })
const run = (command, args) => execFileSync(command, args, { stdio: 'inherit' })
const copy = async (src, dest) => {
  await mkdir(dirname(dest), { recursive: true })
  await copyFile(src, dest)
}

const machineAssetNames = [
  'outpost-terminal-linux-x64',
  'outpost-terminal-linux-arm64',
  'outpost-terminal-darwin-x64',
  'outpost-terminal-darwin-arm64',
  'outpost-terminal-windows-x64.exe',
  'outpost-terminal-windows-arm64.exe',
]

async function sha256File(path) {
  return createHash('sha256')
    .update(await readFile(path))
    .digest('hex')
}

async function resources(dir) {
  if (allInOne) {
    const serverName = 'outpost-server' + exeSuffix
    const serverSrc = process.env.OUTPOST_BUNDLE_SERVER || join(cargo.target_directory, profile, serverName)
    await copy(serverSrc, join(dir, serverName))
    if (process.platform !== 'win32') await chmod(join(dir, serverName), 0o755)
    if (process.platform === 'win32') {
      // `outpost-server.exe` links ONNX Runtime (`/MD`). Ship Microsoft's app-local VC++ CRT DLLs
      // right beside it so the per-user installer starts on fresh Windows installs without VC++ Redist.
      const redistDir = process.env.OUTPOST_VC_REDIST_DIR
      if (redistDir) {
        for (const dll of ['vcruntime140.dll', 'vcruntime140_1.dll', 'msvcp140.dll', 'msvcp140_1.dll']) {
          await copy(join(redistDir, dll), join(dir, dll))
        }
      }
    }

    const assetsDir = process.env.OUTPOST_TERMINAL_ASSET_DIR
    if (!assetsDir) throw Error('Set OUTPOST_TERMINAL_ASSET_DIR to the 6-target machine binaries directory.')
    const manifestPath = join(assetsDir, 'SHA256SUMS')
    const manifest = await readFile(manifestPath, 'utf8')
    const expected = new Map()
    for (const line of manifest.split(/\r?\n/)) {
      const trimmed = line.trim()
      if (!trimmed) continue
      const match = /^([a-f0-9]{64})\s{2}(.+)$/.exec(trimmed)
      if (!match) throw Error(`Invalid SHA256SUMS entry: ${line}`)
      expected.set(match[2], match[1])
    }
    for (const name of machineAssetNames) {
      const want = expected.get(name)
      if (!want) throw Error(`Missing ${name} in ${manifestPath}`)
      const src = join(assetsDir, name)
      const actual = await sha256File(src)
      if (actual !== want) throw Error(`Checksum mismatch for ${name}: expected ${want}, got ${actual}`)
      const dest = join(dir, 'machine-assets', name)
      await copy(src, dest)
      if (process.platform !== 'win32' && !name.endsWith('.exe')) await chmod(dest, 0o755)
    }
    await copy(manifestPath, join(dir, 'machine-assets', 'SHA256SUMS'))
  }
  await copy(join(root, 'THIRD_PARTY_NOTICES.md'), join(dir, 'licenses', 'Outpost notices.md'))
  await copy(join(root, 'LICENSE'), join(dir, 'licenses', 'Outpost.txt'))
  await rustNotices(allInOne ? root : desktop, join(dir, 'licenses', 'rust'))
}

try {
  if (process.platform === 'darwin') {
    const app = join(staging, product + '.app'),
      contents = join(app, 'Contents'),
      res = join(contents, 'Resources')
    await resources(res)
    await copy(bin, join(contents, 'MacOS', 'Outpost'))
    await chmod(join(contents, 'MacOS', 'Outpost'), 0o755)
    const png = await readFile(join(root, 'public', 'outpost.png')),
      head = Buffer.alloc(16)
    head.write('icns')
    head.writeUInt32BE(16 + png.length, 4)
    head.write('ic09', 8)
    head.writeUInt32BE(8 + png.length, 12)
    await writeFile(join(res, 'outpost.icns'), Buffer.concat([head, png]))
    const plist = await readFile(join(desktop, 'packaging', 'Info.plist'), 'utf8')
    const info = plist.replace('@BUNDLE_ID@', allInOne ? 'dev.outpost.all-in-one' : 'dev.outpost.desktop')
    await writeFile(join(contents, 'Info.plist'), info.replaceAll('@VERSION@', version))
    if (allInOne) {
      // Ad-hoc sign nested Mach-O binaries before signing the app bundle so `codesign --verify --deep --strict`
      // succeeds on Intel Macs too (where ld does not ad-hoc sign x86_64 binaries automatically).
      run('codesign', ['--force', '--sign', '-', join(res, 'outpost-server')])
      const darwinAssets = new Set(['outpost-terminal-darwin-arm64', 'outpost-terminal-darwin-x64'])
      for (const name of darwinAssets) {
        run('codesign', ['--force', '--sign', '-', join(res, 'machine-assets', name)])
      }
      const manifestPath = join(res, 'machine-assets', 'SHA256SUMS')
      const manifestLines = (await readFile(manifestPath, 'utf8')).split(/\r?\n/).filter(Boolean)
      const updated = []
      for (const line of manifestLines) {
        const [digest, name] = line.split('  ')
        const nextDigest = darwinAssets.has(name) ? await sha256File(join(res, 'machine-assets', name)) : digest
        updated.push(`${nextDigest}  ${name}\n`)
      }
      await writeFile(manifestPath, updated.join(''))
    }
    run('codesign', ['--force', '--sign', '-', app])
    const base = join(output, `${assetName}-${version}-mac-${process.arch}`)
    run('ditto', ['-c', '-k', '--keepParent', app, base + '.zip'])
    if (!process.argv.includes('--app-only')) {
      run(process.execPath, [
        join(desktop, 'scripts/mac-disk-image.mjs'),
        app,
        base + '.dmg',
        allInOne ? 'bundle' : 'desktop',
      ])
    }
    run('ditto', [app, join(output, product + '.app')])
  } else if (process.platform === 'win32') {
    const app = join(staging, 'Outpost')
    await resources(join(app, 'resources'))
    // The MSVC build links the WebView2 loader statically, for HTML and PDF previews.
    await copy(
      join(desktop, 'packaging', 'licenses', 'webview2.txt'),
      join(app, 'resources', 'licenses', 'webview2.txt'),
    )
    await copy(bin, join(app, 'Outpost.exe'))
    const icon = join(desktop, 'packaging', 'outpost.ico')
    run(process.env.MAKENSIS || 'makensis', [
      `/DAPP=${app}`,
      `/DICON=${icon}`,
      `/DOUT=${join(output, `${assetName}-${version}-windows-${process.arch}.exe`)}`,
      ...(allInOne ? ['/DALL_IN_ONE'] : []),
      join(desktop, 'packaging', 'installer.nsi'),
    ])
  } else if (allInOne && process.platform === 'linux') {
    const arch = execFileSync('dpkg', ['--print-architecture'], { encoding: 'utf8' }).trim()
    const pkg = join(staging, 'package')
    const install = join(pkg, 'usr/lib/outpost')
    await resources(join(install, 'Resources'))
    await copy(bin, join(install, 'bin/Outpost'))
    await chmod(join(install, 'bin/Outpost'), 0o755)
    await copy(join(root, 'public/outpost-256.png'), join(pkg, 'usr/share/icons/hicolor/256x256/apps/outpost.png'))
    await copy(join(desktop, 'packaging/outpost.desktop'), join(pkg, 'usr/share/applications/outpost.desktop'))
    await mkdir(join(pkg, 'usr/bin'), { recursive: true })
    await symlink('../lib/outpost/bin/Outpost', join(pkg, 'usr/bin/outpost'))
    await mkdir(join(pkg, 'DEBIAN'))
    await writeFile(
      join(pkg, 'DEBIAN/control'),
      [
        'Package: outpost',
        'Version: ' + version,
        'Architecture: ' + arch,
        'Section: devel',
        'Priority: optional',
        'Maintainer: Outpost contributors <KevinWang15@users.noreply.github.com>',
        'Depends: libc6, libgcc-s1, libstdc++6, libfontconfig1, libxcb1, libxkbcommon-x11-0, libwayland-client0, libvulkan1, xvfb, bash, util-linux, ca-certificates, curl',
        'Description: Outpost terminal and local coding-session server',
        '',
      ].join('\n'),
    )
    const base = join(output, `Outpost-${version}-linux-${arch}`)
    run('dpkg-deb', ['--root-owner-group', '-Zgzip', '-z1', '--build', pkg, base + '.deb'])
    run('python3', [join(desktop, 'scripts/package-linux-user.py'), pkg, base + '.run'])
  } else throw Error('Unsupported installer platform.')
} finally {
  await rm(staging, { recursive: true, force: true })
}
