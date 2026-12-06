import { quote } from '../shared/shell'
import { terminalService } from '../shared/terminalService'

export const detectPlatform = `[ "$(uname -s)" = Linux ] || { echo 'Outpost machines require Linux.' >&2; exit 1; }
case "$(uname -m)" in
  x86_64) arch=x64 ;;
  aarch64|arm64) arch=arm64 ;;
  *) echo 'Unsupported machine architecture.' >&2; exit 1 ;;
esac
libc=glibc
if ldd --version 2>&1 | grep -qi musl; then libc=musl; fi
platform="$arch-$libc"`

// Everything is installed in the execution account; no step needs an administrator.
const prepare = `umask 077
mkdir -p "$HOME/.outpost/bin"
work=$(mktemp -d "$HOME/.outpost/bin/.setup.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM`

const checksumCommand = `check_sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum -c -; else shasum -a 256 -c -; fi
}`

const verify = `${checksumCommand}
(cd "$work" && printf '%s  machine\\n' "$checksum" | check_sha256)
chmod 700 "$work/machine"
[ "$("$work/machine" --version)" = 'outpost-terminal ${terminalService.version} protocol ${terminalService.protocol}' ] ||
  { echo 'Unexpected machine service build. Check system libraries and the release.' >&2; exit 1; }`

export function sshServiceInstaller(socket: string, sha256: string) {
  return `set -eu
${prepare}
cat > "$work/machine"
checksum=${quote(sha256)}
${verify}
"$work/machine" enroll --install ssh ${quote(socket)}`
}

export function sshToolInstaller(sha256: string) {
  return `set -eu
umask 077
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
trap 'exit 1' HUP INT TERM
cd "$work"
cat > tool.tar.gz
${checksumCommand}
printf '%s  tool.tar.gz\\n' ${quote(sha256)} | check_sha256
mkdir tool
tar -xzf tool.tar.gz -C tool
cd tool
sh ./install.sh`
}

/** The operator explicitly enrolls this account, which starts the outbound connection
 * now and, where the account can, at boot. */
export function machineInstaller() {
  return `#!/bin/sh
set -eu
[ "$#" -eq 2 ] || { echo 'Use the install command from the machine page.' >&2; exit 1; }
origin=$1
target=$2
enrollment=\${OUTPOST_ENROLLMENT:?Missing enrollment code}
unset OUTPOST_ENROLLMENT
invalid_origin() { echo 'Use an HTTPS server address, or HTTP on localhost, without a path or credentials.' >&2; exit 1; }
host=\${origin#*://}
case "$host" in ''|*/*|*@*|*'?'*|*'#'*|*'\\'*|*[[:space:]]*) invalid_origin ;; esac
case "$host" in
  *']') ;; # IPv6 literal without a port
  *:*) port=\${host##*:}; host=\${host%:*}
    case "$port" in ''|*[!0-9]*) invalid_origin ;; esac
    [ -n "$host" ] && [ "$port" -le 65535 ] 2>/dev/null || invalid_origin ;;
esac
case "$origin" in
  https://*) ;;
  http://*) case "$host" in localhost|127.0.0.1|'[::1]') ;; *) invalid_origin ;; esac ;;
  *) invalid_origin ;;
esac
${detectPlatform}
${prepare}
base="$origin/api/install/$platform"
curl -fsS --connect-timeout 15 --max-time 300 "$base/binary" -o "$work/machine"
checksum=$(curl -fsS --connect-timeout 15 --max-time 60 "$base/sha256")
${verify}
printf '%s\\n' "$enrollment" | "$work/machine" enroll --install outbound "$origin" "$target"
echo 'Follow software setup on the machine page.'
`
}

/** PowerShell entry point for a Windows execution account. The enrollment code is
 * piped to the verified executable and never passed to a child process on argv. */
export function windowsMachineInstaller() {
  return String.raw`param([string]$Origin, [Guid]$Target, [string]$Enrollment)
$ErrorActionPreference = 'Stop'
$uri = [Uri]$Origin
if (!$uri.IsAbsoluteUri -or $uri.UserInfo -or $uri.Query -or $uri.Fragment -or
    $uri.AbsolutePath -ne '/' -or ($uri.Scheme -ne 'https' -and
    !($uri.Scheme -eq 'http' -and @('localhost','127.0.0.1','[::1]') -contains $uri.Host))) {
  throw 'Use an HTTPS Outpost address or localhost.'
}
if (!$Enrollment -or $Target -eq [Guid]::Empty) { throw 'Generate the install command on the machine page.' }
$arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
$platform = switch ($arch) { 'AMD64' {'windows-x64'} 'ARM64' {'windows-arm64'} default {throw 'Windows x64 or ARM64 is required.'} }
if (![IO.Path]::IsPathRooted($env:USERPROFILE)) { throw 'Open PowerShell in the Windows account that will run the sessions.' }
$root = Join-Path $env:USERPROFILE '.outpost'
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User
if (![IO.Directory]::Exists($root)) {
  $acl = New-Object Security.AccessControl.DirectorySecurity
  $acl.SetOwner($sid)
  $acl.SetAccessRuleProtection($true,$false)
  $acl.AddAccessRule([Security.AccessControl.FileSystemAccessRule]::new($sid,'FullControl','ContainerInherit,ObjectInherit','None','Allow'))
  [void][IO.Directory]::CreateDirectory($root,$acl)
}
$trusted = @($sid.Value, 'S-1-5-18', 'S-1-5-32-544')
function Assert-PrivateDirectory($Directory) {
  $item = Get-Item -LiteralPath $Directory -Force
  if (!$item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) { throw "Unsafe setup directory: $Directory" }
  $acl = $item.GetAccessControl()
  if ($trusted -notcontains $acl.GetOwner([Security.Principal.SecurityIdentifier]).Value) { throw "Unexpected owner: $Directory" }
  foreach ($rule in $acl.GetAccessRules($true,$true,[Security.Principal.SecurityIdentifier])) {
    if ($rule.AccessControlType -eq 'Allow' -and $trusted -notcontains $rule.IdentityReference.Value) { throw "Use a private setup directory: $Directory" }
  }
}
Assert-PrivateDirectory $root
$bin = Join-Path $root 'bin'
[void][IO.Directory]::CreateDirectory($bin)
Assert-PrivateDirectory $bin
$stage = Join-Path $bin ('.setup.' + [Guid]::NewGuid())
[void][IO.Directory]::CreateDirectory($stage)
try {
  $base = $Origin.TrimEnd('/') + '/api/install/' + $platform
  $exe = Join-Path $stage 'machine.exe'
  Invoke-WebRequest -UseBasicParsing -MaximumRedirection 0 -TimeoutSec 300 -Uri ($base + '/binary') -OutFile $exe
  $hash = (Invoke-RestMethod -MaximumRedirection 0 -TimeoutSec 60 -Uri ($base + '/sha256')).Trim()
  if ($hash -notmatch '^[a-f0-9]{64}$' -or (Get-FileHash -Algorithm SHA256 -LiteralPath $exe).Hash -ne $hash) { throw 'Machine service checksum mismatch.' }
  if ((& $exe --version) -ne 'outpost-terminal ${terminalService.version} protocol ${terminalService.protocol}' -or $LASTEXITCODE -ne 0) { throw 'Unexpected machine service version.' }
  $Enrollment | & $exe enroll --install outbound $Origin $Target
  if ($LASTEXITCODE -ne 0) { throw 'Machine enrollment failed. See the error above.' }
} finally {
  Remove-Item -LiteralPath $stage -Force -Recurse
}
`
}
