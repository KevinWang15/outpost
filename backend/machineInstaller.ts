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
