// Both preview and Developer ID builds use the same Finder layout.
import { execFileSync } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const [app, output, edition] = process.argv.slice(2)
const run = (tool, args) => execFileSync(tool, args, { stdio: 'inherit' })
const staging = mkdtempSync(join(tmpdir(), 'outpost-dmg-'))
try {
  if (edition === 'bundle') {
    const design = fileURLToPath(new URL('../packaging/dmg', import.meta.url))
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
      'Outpost',
      output,
    ])
  } else {
    run('hdiutil', ['create', '-ov', '-format', 'UDZO', '-volname', 'Outpost', '-srcfolder', dirname(app), output])
  }
} finally {
  rmSync(staging, { recursive: true, force: true })
}
