import { windowsQuery, windowsTree } from './windows'
// Facts about the machine's own processes, from procfs or the macOS process table.
import { spawnSync } from 'node:child_process'
import { readFileSync, readdirSync } from 'node:fs'
import { createRequire } from 'node:module'

export interface ProcessStat {
  pid: number
  /** The executable's name, at most 15 characters (`comm`). */
  command: string
  parent: number
  /** The process session it belongs to: the PID of that session's leader. */
  session: number
  /** The operating system's process start time, used to check PID reuse. */
  start: string
}

let getsid: ((pid: number) => number) | undefined

function darwinProcesses(pid?: number): ProcessStat[] {
  const selection = pid === undefined ? ['-ax'] : ['-p', String(pid)]
  const result = spawnSync('/bin/ps', [...selection, '-o', 'pid=,ppid=,pgid=,stat=,lstart=,ucomm='], {
    encoding: 'utf8',
    env: { ...process.env, LC_ALL: 'C' },
  })
  if (result.status !== 0) return []
  if (!getsid && process.versions.bun) {
    const { dlopen } = createRequire(import.meta.url)('bun:ffi')
    const library = dlopen('/usr/lib/libSystem.B.dylib', { getsid: { args: ['i32'], returns: 'i32' } }) as {
      symbols: { getsid(pid: number): number }
    }
    getsid = library.symbols.getsid
  }
  const processes: ProcessStat[] = []
  for (const line of result.stdout.split('\n')) {
    const row = /^\s*(\d+)\s+(\d+)\s+(\d+)\s+(\S+)\s+(\S+\s+\S+\s+\d+\s+\d\d:\d\d:\d\d\s+\d{4})\s+(.+?)\s*$/.exec(line)
    if (!row || row[4].startsWith('Z')) continue
    const id = Number(row[1])
    const session = getsid?.(id) ?? Number(row[3])
    if (session < 0) continue
    processes.push({ pid: id, command: row[6], parent: Number(row[2]), session, start: row[5] })
  }
  return processes
}

/** A running process's details, or null once it has exited. */
export function processStat(pid: number): ProcessStat | null {
  if (process.platform === 'darwin') return darwinProcesses(pid)[0] ?? null
  let stat: string
  try {
    stat = readFileSync(`/proc/${pid}/stat`, 'utf8')
  } catch {
    return null
  }
  // The name sits in parentheses and may itself contain spaces or parentheses.
  const close = stat.lastIndexOf(')')
  const fields = stat.slice(close + 2).split(' ')
  if (fields[0] === 'Z' || fields[0] === 'X') return null
  return {
    pid,
    command: stat.slice(stat.indexOf('(') + 1, close),
    parent: Number(fields[1]),
    session: Number(fields[3]),
    start: fields[19],
  }
}

export function allProcessStats(): ProcessStat[] {
  if (process.platform === 'darwin') return darwinProcesses()
  return readdirSync('/proc')
    .filter(name => /^\d+$/.test(name))
    .map(name => processStat(Number(name)))
    .filter((item): item is ProcessStat => item !== null)
}

export function isDriverProcess(pid: number, executable: string, role: string): boolean {
  if (process.platform === 'win32') {
    if (!Number.isSafeInteger(pid) || pid <= 0) return false
    const row = windowsQuery(
      `$p=Get-CimInstance Win32_Process -Filter 'ProcessId = ${pid}'; if ($p) { $p | Select-Object ExecutablePath,CommandLine | ConvertTo-Json -Compress }`,
    )
    if (!row) return false
    const record = JSON.parse(row)
    return (
      record.ExecutablePath?.toLowerCase() === executable.toLowerCase() &&
      new RegExp('^(?:"[^"]+"|\\S+)\\s+' + role + '$').test(record.CommandLine)
    )
  }
  if (process.platform === 'darwin') {
    const result = spawnSync('/bin/ps', ['-ww', '-p', String(pid), '-o', 'command='], { encoding: 'utf8' })
    return result.status === 0 && result.stdout.trim() === `${executable} ${role}`
  }
  try {
    const args = readFileSync(`/proc/${pid}/cmdline`, 'utf8').split('\0')
    return args.includes(role) && args.some(part => part === executable || part.endsWith('outpost-terminal'))
  } catch {
    return false
  }
}

const shells = new Set(['sh', 'bash', 'dash', 'zsh', 'ash', 'ksh', 'mksh', 'busybox'])

/** The process session of the program that ran this process. Coding tools run hook
 * commands through a shell, so the program is the nearest ancestor that is not one. */
export function runnerSession(pid = process.pid): number | null {
  if (process.platform === 'win32') return pid
  let ancestor = processStat(pid)?.parent ?? 0
  for (let depth = 0; ancestor > 1 && depth < 32; depth++) {
    const stat = processStat(ancestor)
    if (!stat) return null
    if (!shells.has(stat.command)) return stat.session
    ancestor = stat.parent
  }
  return null
}

/** Windows logon sessions can own many ConPTYs. Bind a hook to its PTY process tree. */
export const terminalRunner = (pid: number, runner: number) =>
  process.platform === 'win32' ? windowsTree(pid, 'contains', runner) : runner === processStat(pid)?.session
