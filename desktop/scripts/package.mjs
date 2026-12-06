// Package the host architecture. CI uses a matching Rust target for each installer.
import { rustNotices } from './rust-notices.mjs'
import { execFileSync } from 'node:child_process'
import { chmod, copyFile, mkdir, mkdtemp, readFile, rm, symlink, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const desktop = fileURLToPath(new URL('../', import.meta.url))
const root = dirname(desktop.replace(/\/$/, ''))
const allInOne = process.argv.includes('--all-in-one')
const product = 'Outpost'
const executable = allInOne ? 'outpost-all-in-one' : 'outpost'
const profile = process.argv.includes('--debug') ? 'debug' : 'release'
const cargo = JSON.parse(
  execFileSync('cargo', ['metadata', '--no-deps', '--format-version', '1'], { cwd: desktop, encoding: 'utf8' }),
)
const version = allInOne
  ? (await readFile(join(desktop, 'all-in-one/VERSION'), 'utf8')).trim()
  : cargo.packages.find(pkg => pkg.name === 'outpost-desktop').version
const bin = join(cargo.target_directory, profile, executable + (process.platform === 'win32' ? '.exe' : ''))
const output = join(desktop, 'release', ...(allInOne ? ['all-in-one'] : []))
const staging = await mkdtemp(join(tmpdir(), 'outpost-package-'))
await mkdir(output, { recursive: true })
const run = (command, args) => execFileSync(command, args, { stdio: 'inherit' })
const copy = async (src, dest) => {
  await mkdir(dirname(dest), { recursive: true })
  await copyFile(src, dest)
}
async function resources(dir) {
  if (allInOne) {
    const runtime = process.env.OUTPOST_BUNDLE_RUNTIME
    if (!runtime) throw Error('Set OUTPOST_BUNDLE_RUNTIME to the packaged server runtime directory.')
    const windows = process.platform === 'win32'
    for (const name of [
      windows ? 'runtime.zip' : 'runtime.tar.gz',
      'runtime.sha256',
      windows ? 'start-server.ps1' : 'start-server.sh',
    ])
      await copy(join(runtime, name), join(dir, windows ? 'windows-server' : 'local-server', name))
  }
  await copy(join(root, 'THIRD_PARTY_NOTICES.md'), join(dir, 'licenses', 'Outpost notices.md'))
  await copy(join(root, 'LICENSE'), join(dir, 'licenses', 'Outpost.txt'))
  // Desktop's checkpoint serializer is ported from @xterm/addon-serialize.
  await copy(join(desktop, 'packaging', 'licenses', 'xterm.txt'), join(dir, 'licenses', 'xterm.txt'))
  await rustNotices(desktop, join(dir, 'licenses', 'rust'))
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
    run('codesign', ['--force', '--sign', '-', app])
    const base = join(output, `${product}-${version}-mac-${process.arch}`)
    run('ditto', ['-c', '-k', '--keepParent', app, base + '.zip'])
    if (!process.argv.includes('--app-only')) {
      if (allInOne) {
        const design = join(desktop, 'packaging/dmg')
        const background = join(staging, 'background.png')
        const retina = join(staging, 'background@2x.png')
        run(process.env.CHROME_PATH || '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome', [
          '--headless',
          '--no-first-run',
          '--disable-extensions',
          '--hide-scrollbars',
          '--user-data-dir=' + join(staging, 'chrome'),
          '--window-size=660,360',
          '--force-device-scale-factor=2',
          '--screenshot=' + retina,
          pathToFileURL(join(design, 'background.html')).href,
        ])
        run('sips', ['-z', '360', '660', retina, '--out', background])
        run('dmgbuild', [
          '-s',
          join(design, 'settings.py'),
          '-D',
          'app=' + app,
          '-D',
          'background=' + background,
          product,
          base + '.dmg',
        ])
      } else {
        run('hdiutil', ['create', '-ov', '-format', 'UDZO', '-volname', product, '-srcfolder', staging, base + '.dmg'])
      }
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
      `/DOUT=${join(output, `${product}-${version}-windows-${process.arch}.exe`)}`,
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
        'Depends: libc6, libgcc-s1, libfontconfig1, libxcb1, libxkbcommon-x11-0, libwayland-client0, libvulkan1, xvfb, xauth, python3-gi, gir1.2-gtk-3.0, bash, util-linux, tar, ca-certificates, curl',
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
