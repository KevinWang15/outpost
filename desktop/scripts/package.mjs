// Package the host architecture. CI uses a matching Rust target for each installer.
import { rustNotices } from './rust-notices.mjs'
import { execFileSync } from 'node:child_process'
import { chmod, copyFile, mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const desktop = fileURLToPath(new URL('../', import.meta.url))
const root = dirname(desktop.replace(/\/$/, ''))
const profile = process.argv.includes('--debug') ? 'debug' : 'release'
const cargo = JSON.parse(
  execFileSync('cargo', ['metadata', '--no-deps', '--format-version', '1'], { cwd: desktop, encoding: 'utf8' }),
)
const { version } = cargo.packages.find(pkg => pkg.name === 'outpost-desktop')
const bin = join(cargo.target_directory, profile, process.platform === 'win32' ? 'outpost.exe' : 'outpost')
const output = join(desktop, 'release')
const staging = await mkdtemp(join(tmpdir(), 'outpost-package-'))
await mkdir(output, { recursive: true })
const run = (command, args) => execFileSync(command, args, { stdio: 'inherit' })
const copy = async (src, dest) => {
  await mkdir(dirname(dest), { recursive: true })
  await copyFile(src, dest)
}
async function resources(dir) {
  await copy(join(root, 'THIRD_PARTY_NOTICES.md'), join(dir, 'licenses', 'Outpost notices.md'))
  await copy(join(root, 'LICENSE'), join(dir, 'licenses', 'Outpost.txt'))
  // Desktop's checkpoint serializer is ported from @xterm/addon-serialize.
  await copy(join(desktop, 'packaging', 'licenses', 'xterm.txt'), join(dir, 'licenses', 'xterm.txt'))
  await rustNotices(desktop, join(dir, 'licenses', 'rust'))
}
try {
  if (process.platform === 'darwin') {
    const app = join(staging, 'Outpost.app'),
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
    await writeFile(join(contents, 'Info.plist'), plist.replaceAll('@VERSION@', version))
    run('codesign', ['--force', '--sign', '-', app])
    const base = join(output, `Outpost-${version}-mac-${process.arch}`)
    run('ditto', ['-c', '-k', '--keepParent', app, base + '.zip'])
    if (!process.argv.includes('--app-only'))
      run('hdiutil', ['create', '-ov', '-format', 'UDZO', '-volname', 'Outpost', '-srcfolder', staging, base + '.dmg'])
    run('ditto', [app, join(output, 'Outpost.app')])
  } else if (process.platform === 'win32') {
    const app = join(staging, 'Outpost')
    await resources(join(app, 'resources'))
    // The MSVC build links the WebView2 loader statically, for HTML and PDF previews.
    await copy(join(desktop, 'packaging', 'licenses', 'webview2.txt'), join(app, 'resources', 'licenses', 'webview2.txt'))
    await copy(bin, join(app, 'Outpost.exe'))
    const icon = join(desktop, 'packaging', 'outpost.ico')
    run(process.env.MAKENSIS || 'makensis', [
      `/DAPP=${app}`,
      `/DICON=${icon}`,
      `/DOUT=${join(output, `Outpost-${version}-windows-${process.arch}.exe`)}`,
      join(desktop, 'packaging', 'installer.nsi'),
    ])
  } else throw Error('Desktop installers are available for macOS and Windows.')
} finally {
  await rm(staging, { recursive: true, force: true })
}
