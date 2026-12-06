import { spawnSync } from 'node:child_process'
import { existsSync, readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'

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

/** npm writes Unix and Windows shims side by side. Run its Node entry point
 * with an argv array so cmd.exe cannot reinterpret JSON, quotes or spaces. */
function npmEntry(command: string) {
  if (!/\.cmd$/i.test(command)) return null
  try {
    const shim = readFileSync(command, 'utf8')
    if (!/SET "_prog=node"/i.test(shim)) return null
    const script = /"%_prog%"\s+"%dp0%\\([^"\r\n]+?\.(?:mjs|cjs|js))"\s+%\*\s*$/i.exec(shim)?.[1]
    if (!script) return null
    const entry = join(dirname(command), script)
    const localNode = join(dirname(command), 'node.exe')
    return existsSync(entry) ? { node: existsSync(localNode) ? localNode : 'node.exe', entry } : null
  } catch {
    return null
  }
}

/** Quoting for the Microsoft C runtime's argv parser. */
function nativeArgument(arg: string) {
  return '"' + arg.replace(/(\\*)"/g, '$1$1\\"').replace(/(\\+)$/g, '$1$1') + '"'
}

export function platformCommand(command: string, args: string[], extra = ''): [string, string[]] {
  if (process.platform !== 'win32') return [command, args]
  const npm = npmEntry(command)
  if (npm) {
    command = npm.node
    args = [npm.entry, ...args]
  }
  if (/\.(cmd|bat|ps1)$/i.test(command))
    return [
      windowsShell(),
      psArgs('& ' + [command, ...args].map(psQuote).join(' ') + ' ' + extra + '\nexit $LASTEXITCODE'),
    ]
  if (!extra.trim()) return [command, args]
  // Let the user's PowerShell parse their extra arguments. Windows PowerShell 5
  // drops embedded quotes when calling native executables, so pass a command line
  // directly to CreateProcess and keep the PTY's standard handles.
  const script = [
    'function Start-OutpostTool {',
    '  $info = New-Object Diagnostics.ProcessStartInfo',
    '  $info.UseShellExecute = $false',
    '  $info.FileName = ' + psQuote(command),
    "  $extra = foreach ($value in $args) { '\"' + (([string]$value -replace '(\\\\*)\"', '$1$1\\\"') -replace '(\\\\+)$', '$1$1') + '\"' }",
    '  $info.Arguments = ' + psQuote(args.map(nativeArgument).join(' ')) + " + ' ' + ($extra -join ' ')",
    '  $child = [Diagnostics.Process]::Start($info)',
    '  $child.WaitForExit()',
    '  exit $child.ExitCode',
    '}',
    'Start-OutpostTool ' + extra,
  ]
  return [windowsShell(), psArgs(script.join('\n'))]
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
