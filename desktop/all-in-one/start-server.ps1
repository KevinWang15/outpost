# Per-user Windows launcher. The file handle serializes extraction and supervision.
$ErrorActionPreference = 'Stop'
$state = Join-Path $env:USERPROFILE '.outpost'
$legacy = Join-Path (Split-Path $PSScriptRoot) 'local-server'
if (!(Test-Path (Join-Path $state 'workspace.json')) -and
    (Test-Path (Join-Path $legacy 'runtime.tar.gz')) -and
    (Get-ItemProperty 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Lxss' -Name DefaultDistribution -ErrorAction SilentlyContinue)) {
  # An upgrade may still own projects, sessions and credentials in the original WSL account.
  & wsl.exe --exec /bin/sh -c 'test -f ~/.outpost/workspace.json && test -d ~/.outpost/all-in-one'
  if ($LASTEXITCODE -eq 0) {
    & wsl.exe --cd $legacy --exec /bin/sh ./start-server.sh .
    exit $LASTEXITCODE
  }
}

$cache = Join-Path $env:LOCALAPPDATA 'Outpost All-in-One\runtimes'
[void][IO.Directory]::CreateDirectory($cache)
try {
  $lock = [IO.File]::Open((Join-Path $cache 'server.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
} catch [IO.IOException] {
  if (($_.Exception.HResult -band 0xffff) -in 32,33) { exit 75 }
  throw
}
try {
  $revision = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'runtime.sha256')).Trim()
  if ($revision -cnotmatch '^[a-f0-9]{64}$') { throw 'Invalid bundled runtime checksum.' }
  $runtime = Join-Path $cache $revision
  if (![IO.Directory]::Exists($runtime)) {
    $archive = Join-Path $PSScriptRoot 'runtime.zip'
    if ((Get-FileHash -LiteralPath $archive -Algorithm SHA256).Hash -ne $revision) { throw 'Bundled runtime checksum mismatch.' }
    $stage = Join-Path $cache ('.unpack.' + [Guid]::NewGuid())
    # Windows PowerShell uses .NET Framework. Use an extended path for deeply nested package files.
    $longStage = if ($stage.StartsWith('\\')) { '\\?\UNC\' + $stage.Substring(2) } else { '\\?\' + $stage }
    [void][IO.Directory]::CreateDirectory($longStage)
    try {
      Add-Type -AssemblyName System.IO.Compression.FileSystem
      [IO.Compression.ZipFile]::ExtractToDirectory($archive, $longStage)
      if (!(Test-Path (Join-Path $stage 'node.exe')) -or !(Test-Path (Join-Path $stage 'dist\server\server.js'))) { throw 'Could not unpack the bundled runtime.' }
      [IO.Directory]::Move($stage, $runtime)
    } finally {
      if ([IO.Directory]::Exists($longStage)) { [IO.Directory]::Delete($longStage, $true) }
    }
  }
  if (![IO.Directory]::Exists($state)) {
    $sid = [Security.Principal.WindowsIdentity]::GetCurrent().User
    $acl = [Security.AccessControl.DirectorySecurity]::new()
    $acl.SetOwner($sid)
    $acl.SetAccessRuleProtection($true, $false)
    $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($sid,'FullControl','ContainerInherit,ObjectInherit','None','Allow'))
    [void][IO.Directory]::CreateDirectory($state, $acl)
  }
  Set-Location -LiteralPath $runtime
  $env:NODE_ENV = 'production'
  $env:OUTPOST_MODE = 'local'
  $env:HOST = '127.0.0.1'
  $env:PORT = '6620'
  $env:OUTPOST_DATA_DIR = $state
  $env:OUTPOST_TERMINAL_ASSET_DIR = Join-Path $runtime 'machine'
  $env:PATH = "$runtime;$env:PATH"
  foreach ($key in 'OUTPOST_MACHINE_ORIGIN','OUTPOST_TRUST_PROXY','NODE_OPTIONS','NODE_PATH') {
    [Environment]::SetEnvironmentVariable($key, $null, 'Process')
  }
  while ($true) {
    $uptime = [Diagnostics.Stopwatch]::StartNew()
    & (Join-Path $runtime 'node.exe') 'dist/server/server.js' > $null
    if ($LASTEXITCODE -eq 0 -or $uptime.Elapsed.TotalSeconds -lt 10) { exit $LASTEXITCODE }
    Start-Sleep -Seconds 3
  }
} finally {
  $lock.Dispose()
}
