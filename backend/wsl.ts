// Windows-side WSL distribution discovery and command helpers.
import { execFile } from 'node:child_process'
import { existsSync } from 'node:fs'
import { join } from 'node:path'
import { promisify } from 'node:util'

const execute = promisify(execFile)

const VALID_DISTRO = /^[A-Za-z0-9._ -]{1,128}$/

/** Distros created automatically by container runtimes rather than interactive Linux environments. */
const INTERNAL_DISTRO_PATTERNS = [/^docker-desktop(?:-data)?$/i, /^rancher-desktop(?:-data)?$/i, /^podman-machine-/i]

export function isInternalWslDistro(name: string): boolean {
  return INTERNAL_DISTRO_PATTERNS.some(pattern => pattern.test(name.trim()))
}

/** Resolves `wsl.exe` on Windows, preferring `%SystemRoot%\System32\wsl.exe`. */
export function wslExecutable(env: NodeJS.ProcessEnv = process.env): string {
  const systemRoot = env.SystemRoot ?? env.SYSTEMROOT
  if (systemRoot) {
    const candidate = join(systemRoot, 'System32', 'wsl.exe')
    if (existsSync(candidate)) return candidate
  }
  return 'wsl.exe'
}

/** Parses `wsl.exe --list --quiet` output (UTF-16LE on Windows, or UTF-8) into user distro names. */
export function parseWslListOutput(raw: Buffer): string[] {
  if (!raw.length) return []
  // `wsl.exe` writes UTF-16LE by default on Windows (every second byte is 0x00 for ASCII, or starts with FF FE BOM).
  const isUtf16Le =
    (raw.length >= 2 && raw[0] === 0xff && raw[1] === 0xfe) || (raw.length >= 4 && raw[1] === 0 && raw[3] === 0)
  const text = (isUtf16Le ? raw.toString('utf16le') : raw.toString('utf8')).replace(/^\uFEFF/, '')
  const seen = new Set<string>()
  const distros: string[] = []
  for (const line of text.split(/\r?\n/)) {
    const name = line.replaceAll('\0', '').trim()
    if (!name || !VALID_DISTRO.test(name) || isInternalWslDistro(name)) continue
    const key = name.toLowerCase()
    if (seen.has(key)) continue
    seen.add(key)
    distros.push(name)
  }
  return distros
}

/** Lists installed user WSL distributions on Windows (default distribution first). Returns `[]` elsewhere. */
export async function listWslDistros(options?: {
  platform?: NodeJS.Platform
  executable?: string
  timeoutMs?: number
}): Promise<string[]> {
  if ((options?.platform ?? process.platform) !== 'win32') return []
  const executable = options?.executable ?? wslExecutable()
  try {
    const { stdout } = await execute(executable, ['--list', '--quiet'], {
      encoding: 'buffer',
      timeout: options?.timeoutMs ?? 5000,
      windowsHide: true,
    })
    return parseWslListOutput(stdout)
  } catch {
    return []
  }
}

/** Returns the default user WSL distribution name on Windows, or `null` if none is installed. */
export async function defaultWslDistro(options?: {
  platform?: NodeJS.Platform
  executable?: string
  timeoutMs?: number
}): Promise<string | null> {
  const distros = await listWslDistros(options)
  return distros[0] ?? null
}
