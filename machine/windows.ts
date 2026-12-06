import { spawnSync } from 'node:child_process'
import { join } from 'node:path'

export const windowsShell = () =>
  join(process.env.SystemRoot || 'C:\\Windows', 'System32', 'WindowsPowerShell', 'v1.0', 'powershell.exe')
export const psQuote = (value: string) => "'" + value.replaceAll("'", "''") + "'"
export const psArgs = (script: string) => [
  '-NoLogo',
  '-NoProfile',
  '-NonInteractive',
  '-EncodedCommand',
  Buffer.from(
    "$ErrorActionPreference='Stop';[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);\n" + script,
    'utf16le',
  ).toString('base64'),
]
export function windowsQuery(script: string, env: NodeJS.ProcessEnv = process.env) {
  const result = spawnSync(windowsShell(), psArgs(script), { encoding: 'utf8', windowsHide: true, timeout: 15000, env })
  if (result.error || result.status !== 0)
    throw Error('Windows could not complete the Outpost machine operation.', { cause: result.error })
  return result.stdout.trim()
}

/** npm and pip may expose a Windows command shim. Spawn native executables directly. */
export function platformCommand(command: string, args: string[]): [string, string[]] {
  return process.platform === 'win32' && /\.(cmd|bat|ps1)$/i.test(command)
    ? [windowsShell(), psArgs('& ' + [command, ...args].map(psQuote).join(' ') + '\nexit $LASTEXITCODE')]
    : [command, args]
}

/** Snapshot the process tree using creation times as well as PIDs. When stopping
 * it, open each process handle before checking its identity to avoid PID reuse. */
export function windowsTree(root: number, action: 'stop' | 'contains', member = 0) {
  if (!Number.isSafeInteger(root) || root <= 0 || !Number.isSafeInteger(member)) return false
  return (
    windowsQuery(`
$all = @(Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId,CreationDate)
$tree = [Collections.ArrayList]::new()
$first = $all | Where-Object ProcessId -eq ${root} | Select-Object -First 1
if (!$first) { return }
[void]$tree.Add($first)
$seen = @{}
$seen[[int]$first.ProcessId] = $true
for ($i = 0; $i -lt $tree.Count; $i++) {
  $parent = $tree[$i]
  foreach ($child in $all) {
    if ($child.ParentProcessId -eq $parent.ProcessId -and $child.CreationDate -ge $parent.CreationDate -and !$seen.ContainsKey([int]$child.ProcessId)) {
      [void]$tree.Add($child)
      $seen[[int]$child.ProcessId] = $true
    }
  }
}
if ('${action}' -eq 'contains') { $seen.ContainsKey([int]${member}); return }
for ($i = $tree.Count - 1; $i -ge 0; $i--) {
  $row = $tree[$i]
  $p = Get-Process -Id $row.ProcessId -ErrorAction SilentlyContinue
  if ($p) {
    try {
      $null = $p.Handle
      # WMI truncates the creation time to microseconds.
      $ticks = $p.StartTime.ToUniversalTime().Ticks - $row.CreationDate.ToUniversalTime().Ticks
      if ($ticks -ge 0 -and $ticks -lt 10) { $p.Kill() }
    } catch [InvalidOperationException] { } finally { $p.Dispose() }
  }
}
`) === 'True'
  )
}
