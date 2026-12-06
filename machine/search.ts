import { isAbsolute } from 'node:path'
// Read-only lookups for creating sessions: directories under a typed path.
import { readdirSync, statSync } from 'node:fs'
import type { DirectorySuggestions } from '../shared/model'
import { RegistryError } from './registry'
import { expandHomePath } from './state'

const controlCharacters = (value: string) => [...value].some(c => c.charCodeAt(0) < 32 || c.charCodeAt(0) === 127)

export function directories(prefix: unknown): DirectorySuggestions {
  if (typeof prefix !== 'string' || prefix.length > 4096 || controlCharacters(prefix))
    throw new RegistryError('Invalid directory path', 400)
  const typed =
    prefix === '' || prefix === '~' ? '~/' : process.platform === 'win32' ? prefix.replaceAll('\\', '/') : prefix
  if (!isAbsolute(typed) && !typed.startsWith('~/'))
    throw new RegistryError('Directory path must be absolute or begin with ~/', 400)
  const slash = typed.lastIndexOf('/')
  const parent = typed.slice(0, slash + 1)
  const name = typed.slice(slash + 1)
  const directory = expandHomePath(parent)
  let entries: string[]
  try {
    entries = readdirSync(directory)
  } catch (error) {
    const code = (error as NodeJS.ErrnoException).code
    if (code === 'ENOENT' || code === 'ENOTDIR') return { directories: [], truncated: false }
    if (code === 'EACCES') throw new RegistryError('Permission denied while reading the directory', 403)
    throw new RegistryError(`Could not read the directory: ${(error as Error).message}`, 400)
  }
  const matches = entries
    .filter(entry => entry.startsWith(name) && (!entry.startsWith('.') || name.startsWith('.')))
    .map(entry => `${parent}${entry}/`)
    .filter(
      candidate => candidate.length <= 4096 && !controlCharacters(candidate) && !/[\uD800-\uDFFF]/.test(candidate),
    )
    .filter(candidate => {
      try {
        return statSync(directory + candidate.slice(parent.length)).isDirectory()
      } catch {
        return false // Gone or unreadable meanwhile.
      }
    })
    .sort()
  return { directories: matches.slice(0, 50), truncated: matches.length > 50 }
}
