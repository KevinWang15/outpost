// Keeps a WSL2 distro alive while an Outpost server or machine service runs inside it.
//
// WSL2's host service (`wslservice.exe`) terminates a distro ~8 seconds after the last
// Windows-side `wsl.exe` client exits, regardless of running Linux systemd services or
// agents. While Outpost is running inside WSL, this helper spawns a detached, windowless
// Windows `wsl.exe` process via WSL interop (`/run/WSL/1_interop`) that blocks on a FIFO
// owned by this process. Closing Outpost or crashing (even SIGKILL) closes the FIFO's
// write end, immediately releasing `wsl.exe` so WSL can shut down normally again.
import { execFileSync, spawn, type ChildProcess } from 'node:child_process'
import {
  closeSync,
  constants as fsConstants,
  existsSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs'
import { userInfo } from 'node:os'
import { join } from 'node:path'

export type WslKeepaliveReason =
  | 'not-wsl'
  | 'already-held'
  | 'interop-disabled'
  | 'no-interop-socket'
  | 'missing-wsl-exe'
  | 'unknown-distro'
  | 'spawn-failed'
  | 'holder-timeout'

export interface WslKeepaliveStatus {
  ok: boolean
  reason?: WslKeepaliveReason
  warning?: string
  pid: number
  holderPid?: number
  distro?: string
  label: string
  at: string
}

export interface WslKeepaliveHandle {
  /** Whether a keepalive was started (not yet necessarily ready; check `ready` promise). */
  started: boolean
  /** Immediate reason if keepalive could not be started or was skipped. */
  reason?: WslKeepaliveReason
  /** Human-readable non-blocking warning if keepalive could not be established. */
  warning: string | null
  /** Resolves once the Windows-side holder reports ready (or fails/times out). */
  ready: Promise<boolean>
  /** Releases the FIFO so the Windows-side `wsl.exe` exits immediately and cleans up temp files. */
  stop(): void
}

export interface WslKeepaliveOptions {
  /** Outpost state directory (e.g. `~/.outpost`), under which `run/` is used. */
  stateDir: string
  /** Short identifier distinguishing server vs machine callers (default `'service'`). */
  label?: string
  /** Optional callback invoked if keepalive cannot be established. */
  onWarning?: (message: string) => void
  /** Skip starting if `OUTPOST_WSL_KEEPALIVE=1` is already inherited from a parent process (default `true`). */
  respectParentHold?: boolean
  /** Override timeout (ms) waiting for the holder to write its ready file (default `8000`). */
  readyTimeoutMs?: number
  /** Test hooks. */
  wslExe?: string
  cDrive?: string
  distro?: string
  interopSocket?: string
  user?: string
  forceWsl?: boolean
}

const VALID_DISTRO = /^[A-Za-z0-9._ -]+$/
const VALID_USER = /^[a-zA-Z0-9._-]+$/

/** Returns true when running inside Linux under WSL (even if WSL interop was disabled). */
export function isWsl(env: NodeJS.ProcessEnv = process.env, osReleasePath = '/proc/sys/kernel/osrelease'): boolean {
  if (process.platform !== 'linux') return false
  if (env.WSL_DISTRO_NAME) return true
  if (existsSync('/proc/sys/fs/binfmt_misc/WSLInterop') || existsSync('/proc/sys/fs/binfmt_misc/WSLInterop-late'))
    return true
  try {
    return /microsoft/i.test(readFileSync(osReleasePath, 'utf8'))
  } catch {
    return false
  }
}

/** Checks whether WSL binfmt_misc interop is registered and enabled. */
export function isWslInteropEnabled(
  paths = ['/proc/sys/fs/binfmt_misc/WSLInterop', '/proc/sys/fs/binfmt_misc/WSLInterop-late'],
): boolean {
  for (const path of paths) {
    try {
      if (/^enabled\b/m.test(readFileSync(path, 'utf8'))) return true
    } catch {
      /* Try next path. */
    }
  }
  return false
}

/** Extracts the WSL distribution name from `wslpath -w /` output (`\\wsl.localhost\Ubuntu\` or `\\wsl$\Ubuntu\`). */
export function parseWslDistroFromPath(windowsRoot: string): string | null {
  const match = windowsRoot.trim().match(/^\\\\(?:wsl\.localhost|wsl\$)\\([^\\/]+)/i)
  const name = match?.[1]?.trim()
  if (!name || !VALID_DISTRO.test(name)) return null
  return name
}

/** Resolves the current WSL distribution name, even inside systemd services that omit `WSL_DISTRO_NAME`. */
export function detectWslDistro(env: NodeJS.ProcessEnv = process.env): string | null {
  const fromEnv = env.WSL_DISTRO_NAME?.trim()
  if (fromEnv && VALID_DISTRO.test(fromEnv)) return fromEnv
  try {
    const out = execFileSync('wslpath', ['-w', '/'], {
      encoding: 'utf8',
      timeout: 3000,
      stdio: ['ignore', 'pipe', 'ignore'],
    })
    return parseWslDistroFromPath(out)
  } catch {
    return null
  }
}

/** Finds an active WSL interop Unix socket, preferring `WSL_INTEROP`, then `/run/WSL/1_interop`, then newest. */
export function findWslInteropSocket(env: NodeJS.ProcessEnv = process.env, runWslDir = '/run/WSL'): string | null {
  const candidates: string[] = []
  if (env.WSL_INTEROP) candidates.push(env.WSL_INTEROP)
  candidates.push(join(runWslDir, '1_interop'))
  for (const candidate of candidates) {
    try {
      if (statSync(candidate).isSocket()) return candidate
    } catch {
      /* Try next candidate. */
    }
  }
  try {
    const entries = readdirSync(runWslDir)
      .filter(name => name.endsWith('_interop'))
      .map(name => {
        const full = join(runWslDir, name)
        try {
          const st = statSync(full)
          return st.isSocket() ? { full, mtimeMs: st.mtimeMs } : null
        } catch {
          return null
        }
      })
      .filter((entry): entry is { full: string; mtimeMs: number } => entry !== null)
      .sort((a, b) => b.mtimeMs - a.mtimeMs)
    return entries[0]?.full ?? null
  } catch {
    return null
  }
}

/** Locates Windows' `wsl.exe` and a Windows-accessible `cwd` (`C:\`), handling custom `[automount] root`. */
function detectWindowsPaths(): { wslExe: string | null; cDrive: string } {
  const resolvePath = (winPath: string, fallback: string) => {
    try {
      const resolved = execFileSync('wslpath', ['-u', winPath], {
        encoding: 'utf8',
        timeout: 3000,
        stdio: ['ignore', 'pipe', 'ignore'],
      }).trim()
      if (resolved && existsSync(resolved)) return resolved
    } catch {
      /* Fall back to default /mnt/c mount. */
    }
    return existsSync(fallback) ? fallback : null
  }
  const wslExe = resolvePath('C:\\Windows\\System32\\wsl.exe', '/mnt/c/Windows/System32/wsl.exe')
  const cDrive = resolvePath('C:\\', '/mnt/c') ?? '/'
  return { wslExe, cDrive }
}

export function wslKeepaliveWarning(reason: WslKeepaliveReason): string {
  switch (reason) {
    case 'interop-disabled':
      return 'WSL interop is disabled, so Outpost cannot hold a Windows-side WSL keepalive. Closing all WSL terminals may cause WSL to shut down and stop running sessions (~8s later); re-enable `[interop] enabled=true` in `/etc/wsl.conf` to fix this.'
    case 'no-interop-socket':
    case 'missing-wsl-exe':
      return 'WSL Windows interop is unavailable (could not reach Windows `wsl.exe`), so Outpost cannot prevent WSL from auto-shutting down after your last WSL terminal closes.'
    case 'unknown-distro':
    case 'spawn-failed':
    case 'holder-timeout':
      return 'Outpost could not start its Windows-side WSL keepalive. Closing all WSL terminals may cause WSL to shut down and interrupt running sessions.'
    case 'not-wsl':
    case 'already-held':
      return ''
  }
}

const shellSingleQuote = (value: string) => `'${value.replaceAll("'", "'\\''")}'`

function pidAlive(pid: number): boolean {
  if (!Number.isInteger(pid) || pid <= 0) return false
  try {
    process.kill(pid, 0)
    return true
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === 'EPERM'
  }
}

function cleanStaleHoldDirs(runDir: string, prefix: string) {
  try {
    for (const entry of readdirSync(runDir)) {
      if (!entry.startsWith(prefix)) continue
      const suffix = entry.slice(prefix.length)
      if (!/^\d+$/.test(suffix)) continue
      const oldPid = Number(suffix)
      if (oldPid === process.pid || pidAlive(oldPid)) continue
      rmSync(join(runDir, entry), { recursive: true, force: true })
    }
  } catch {
    /* Best-effort cleanup. */
  }
}

function writeStatusFile(statusFile: string, status: WslKeepaliveStatus) {
  try {
    writeFileSync(statusFile, JSON.stringify(status) + '\n', { mode: 0o600 })
  } catch {
    /* Non-fatal: keepalive still works even if status file cannot be written. */
  }
}

function removeStatusFileIfOwned(statusFile: string, ownerPid: number) {
  try {
    const parsed = JSON.parse(readFileSync(statusFile, 'utf8')) as { pid?: number }
    if (parsed.pid === ownerPid) rmSync(statusFile, { force: true })
  } catch {
    /* Already removed or replaced. */
  }
}

/** Starts a detached Windows-side `wsl.exe` keepalive bound to this process's lifetime. */
export function startWslKeepalive(options: WslKeepaliveOptions): WslKeepaliveHandle {
  const label = options.label ?? 'service'
  const respectParentHold = options.respectParentHold ?? true
  const noop = (reason: WslKeepaliveReason, warning: string | null = null): WslKeepaliveHandle => ({
    started: false,
    reason,
    warning,
    ready: Promise.resolve(false),
    stop() {},
  })

  if (!options.forceWsl && !isWsl()) return noop('not-wsl')
  if (respectParentHold && process.env.OUTPOST_WSL_KEEPALIVE === '1') return noop('already-held')

  const runDir = join(options.stateDir, 'run')
  const statusFile = join(runDir, 'wsl-keepalive.json')
  mkdirSync(runDir, { recursive: true, mode: 0o700 })

  const fail = (reason: WslKeepaliveReason): WslKeepaliveHandle => {
    const warning = wslKeepaliveWarning(reason)
    writeStatusFile(statusFile, {
      ok: false,
      reason,
      warning,
      pid: process.pid,
      label,
      at: new Date().toISOString(),
    })
    if (warning) options.onWarning?.(warning)
    return noop(reason, warning)
  }

  if (!options.interopSocket && !isWslInteropEnabled()) return fail('interop-disabled')
  const interopSocket = options.interopSocket ?? findWslInteropSocket()
  if (!interopSocket) return fail('no-interop-socket')

  const distro = options.distro ?? detectWslDistro()
  if (!distro || !VALID_DISTRO.test(distro)) return fail('unknown-distro')

  const winPaths = options.wslExe ? { wslExe: options.wslExe, cDrive: options.cDrive ?? '/' } : detectWindowsPaths()
  if (!winPaths.wslExe) return fail('missing-wsl-exe')

  const username = options.user ?? userInfo().username
  if (!VALID_USER.test(username)) return fail('spawn-failed')

  const prefix = `wsl-keepalive-${label}-`
  cleanStaleHoldDirs(runDir, prefix)
  const holdDir = join(runDir, `${prefix}${process.pid}`)
  rmSync(holdDir, { recursive: true, force: true })
  mkdirSync(holdDir, { recursive: true, mode: 0o700 })

  const fifoPath = join(holdDir, 'hold.fifo')
  const readyPath = join(holdDir, 'ready')
  const scriptPath = join(holdDir, 'hold.sh')

  let writeFd: number | null = null
  try {
    execFileSync('mkfifo', ['-m', '600', fifoPath], { timeout: 3000, stdio: 'ignore' })
    writeFileSync(
      scriptPath,
      `#!/bin/sh\nprintf '%s\\n' "$$" > ${shellSingleQuote(readyPath)}\nexec cat ${shellSingleQuote(fifoPath)}\n`,
      { mode: 0o700 },
    )
    // Open O_RDONLY|O_NONBLOCK first so O_WRONLY|O_NONBLOCK succeeds without blocking,
    // then close the read end so this process holds ONLY the write end. Any exit (including
    // SIGKILL) closes writeFd, delivering instant EOF to the holder's `cat`.
    const readFd = openSync(fifoPath, fsConstants.O_RDONLY | fsConstants.O_NONBLOCK)
    try {
      writeFd = openSync(fifoPath, fsConstants.O_WRONLY | fsConstants.O_NONBLOCK)
    } finally {
      closeSync(readFd)
    }
  } catch {
    if (writeFd !== null) {
      try {
        closeSync(writeFd)
      } catch {
        /* ignore */
      }
    }
    rmSync(holdDir, { recursive: true, force: true })
    return fail('spawn-failed')
  }

  let child: ChildProcess
  try {
    child = spawn(winPaths.wslExe, ['-d', distro, '-u', username, '--exec', '/bin/sh', scriptPath], {
      cwd: winPaths.cDrive,
      env: { ...process.env, WSL_INTEROP: interopSocket },
      stdio: 'ignore',
      detached: true,
    })
    child.unref()
  } catch {
    try {
      closeSync(writeFd)
    } catch {
      /* ignore */
    }
    rmSync(holdDir, { recursive: true, force: true })
    return fail('spawn-failed')
  }

  const prevEnv = process.env.OUTPOST_WSL_KEEPALIVE
  process.env.OUTPOST_WSL_KEEPALIVE = '1'

  let stopped = false
  let holderPid: number | undefined
  let pollTimer: NodeJS.Timeout | null = null

  const stop = () => {
    if (stopped) return
    stopped = true
    if (pollTimer) {
      clearInterval(pollTimer)
      pollTimer = null
    }
    if (writeFd !== null) {
      const fd = writeFd
      writeFd = null
      try {
        closeSync(fd)
      } catch {
        /* Already closed. */
      }
    }
    if (holderPid !== undefined) {
      try {
        process.kill(holderPid, 'SIGTERM')
      } catch {
        /* Already exited from FIFO EOF. */
      }
    }
    if (prevEnv === undefined) delete process.env.OUTPOST_WSL_KEEPALIVE
    else process.env.OUTPOST_WSL_KEEPALIVE = prevEnv
    rmSync(holdDir, { recursive: true, force: true })
    removeStatusFileIfOwned(statusFile, process.pid)
  }

  process.once('exit', stop)

  const readyTimeoutMs = options.readyTimeoutMs ?? 8000
  const ready = new Promise<boolean>(resolve => {
    let settled = false
    const finish = (ok: boolean, reason?: WslKeepaliveReason) => {
      if (settled) return
      settled = true
      if (pollTimer) {
        clearInterval(pollTimer)
        pollTimer = null
      }
      if (stopped) return resolve(false)
      if (ok) {
        writeStatusFile(statusFile, {
          ok: true,
          pid: process.pid,
          holderPid,
          distro,
          label,
          at: new Date().toISOString(),
        })
        resolve(true)
      } else {
        const failReason = reason ?? 'holder-timeout'
        const warning = wslKeepaliveWarning(failReason)
        writeStatusFile(statusFile, {
          ok: false,
          reason: failReason,
          warning,
          pid: process.pid,
          distro,
          label,
          at: new Date().toISOString(),
        })
        if (warning) options.onWarning?.(warning)
        resolve(false)
      }
    }

    child.once('error', () => finish(false, 'spawn-failed'))
    child.once('exit', () => {
      if (!settled) finish(false, 'spawn-failed')
    })

    const deadline = Date.now() + readyTimeoutMs
    const check = () => {
      if (stopped) return finish(false)
      try {
        if (existsSync(readyPath)) {
          const text = readFileSync(readyPath, 'utf8').trim()
          const parsed = Number(text)
          if (Number.isInteger(parsed) && parsed > 0) {
            holderPid = parsed
            return finish(true)
          }
        }
      } catch {
        /* Wait for file write to complete. */
      }
      if (Date.now() >= deadline) finish(false, 'holder-timeout')
    }

    pollTimer = setInterval(check, 100)
    pollTimer.unref()
    check()
  })

  return {
    started: true,
    warning: null,
    ready,
    stop,
  }
}
