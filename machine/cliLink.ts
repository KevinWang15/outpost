import { lstatSync, mkdirSync, readlinkSync, realpathSync, symlinkSync, unlinkSync } from 'node:fs'
import { delimiter, dirname, isAbsolute, join, resolve, sep } from 'node:path'
import { which } from './launch'
import { state, statePath } from './state'

const userBins = ['.local/bin', 'bin'] as const

/** Resolve each parent before creating the next, in case a user bin points outside this account's home. */
function linkPath(home: string, bin: (typeof userBins)[number], create: boolean) {
  const root = realpathSync(home)
  let directory = root
  for (const name of bin.split('/')) {
    directory = join(directory, name)
    if (create) mkdirSync(directory, { recursive: true, mode: 0o755 })
    directory = realpathSync(directory)
    if (!directory.startsWith(join(root, sep))) throw Error(`${directory} is outside ${root}`)
  }
  return join(directory, 'outpost')
}

/** Exposing the CLI is optional. A conflict or filesystem error must not interrupt enrollment. */
export function installCliLink() {
  const home = dirname(state.directory)
  const wrapper = statePath('bin', 'outpost')
  try {
    const existing = which('outpost')
    if (existing && realpathSync(existing) !== realpathSync(wrapper)) {
      console.warn(`Keeping existing outpost command at ${existing}. The machine CLI is at ${wrapper}.`)
      return
    }
    const path = (process.env.PATH ?? '').split(delimiter).filter(isAbsolute)
    const bin = path.some(entry => resolve(entry) === join(home, 'bin')) ? 'bin' : '.local/bin'
    const link = linkPath(home, bin, true)
    const entry = lstatSync(link, { throwIfNoEntry: false })
    if (!entry) symlinkSync(wrapper, link)
    else if (!entry.isSymbolicLink() || readlinkSync(link) !== wrapper) {
      console.warn(`Keeping existing ${link}. The machine CLI is at ${wrapper}.`)
      return
    }
    console.log(`Outpost CLI: ${link}. If your shell cannot find outpost, use: export PATH="$PATH:$HOME/${bin}"`)
  } catch (error) {
    console.warn(`Could not link the Outpost CLI: ${(error as Error).message}. The machine CLI is at ${wrapper}.`)
  }
}

export function removeCliLinks() {
  for (const bin of userBins) {
    try {
      const link = linkPath(dirname(state.directory), bin, false)
      if (
        lstatSync(link, { throwIfNoEntry: false })?.isSymbolicLink() &&
        readlinkSync(link) === statePath('bin', 'outpost')
      )
        unlinkSync(link)
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== 'ENOENT')
        console.warn(`Could not remove the Outpost CLI link in ~/${bin}: ${(error as Error).message}`)
    }
  }
}
