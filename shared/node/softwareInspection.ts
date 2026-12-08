import { absoluteMachinePath } from '../machinePath'
import { quote, supportingPath } from '../shell'
import { harnesses } from '../harnesses'
import { machineSoftware, type ExecutionEnvironment, type SoftwareId, type SoftwareStatus } from '../model'
import { terminalService } from '../terminalService'
import chatAgents from '../chatAgents.json' with { type: 'json' }
import type { CommandResult } from './process'
import { wslKeepaliveWarning } from './wslKeepalive'

// Read-only, POSIX sh: it must work before Bash is installed.
export function inspectionScript(ids: readonly SoftwareId[], marker: string, machineSocket?: string) {
  return `set -eu
${supportingPath}
shell="\${SHELL:-/bin/bash}"
case "\${shell##*/}" in bash|zsh) ;; *) shell=$(command -v bash || printf /bin/bash) ;; esac
printf '\\000%s\\000%s\\000%s\\000%s\\000%s\\000' ${quote(marker)} "$HOME" "$(id -u)" "$(id -un)" "$shell"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT HUP INT TERM
probe() {
  tool=$1
  command=$2
  path=$(command -v "$command" || true)
  if [ "$tool" = outpost-terminal ] || [ "$tool" = claude-agent-acp ]; then
    path="$HOME/.outpost/bin/$tool"
    [ -x "$path" ] || path=''
  fi
  if [ -z "$path" ]; then
    printf '%s\\000\\000127\\000\\000' "$tool"
    return
  fi
  # Bound version probes, including a broken executable that waits for input.
  rm -f "$work/finished"
  set -- --version
  ${machineSocket ? `if [ "$tool" = outpost-terminal ]; then set -- "$@" --socket ${quote(machineSocket)}; fi` : ''}
  (ulimit -f 32; exec "$path" "$@") >"$work/output" 2>&1 < /dev/null &
  pid=$!
  (
    sleeper=''
    trap '[ -z "$sleeper" ] || kill "$sleeper" 2>/dev/null; exit 0' TERM
    [ ! -f "$work/finished" ] || exit 0
    sleep 4 & sleeper=$!
    wait "$sleeper"
    [ ! -f "$work/finished" ] || exit 0
    : >"$work/timedout"
    kill -KILL "$pid" 2>/dev/null || true
  ) >/dev/null 2>&1 < /dev/null &
  watchdog=$!
  code=0
  wait "$pid" || code=$?
  : >"$work/finished"
  kill "$watchdog" 2>/dev/null || true
  wait "$watchdog" 2>/dev/null || true
  output=$(head -c 4096 "$work/output" | tr -d '\\000')
  if [ -f "$work/timedout" ]; then code=124; output='Version check timed out after 4 seconds'; rm "$work/timedout"; fi
  printf '%s\\000%s\\000%s\\000%s\\000' "$tool" "$path" "$code" "$output"
}
${ids.map(id => `probe ${quote(id)} ${quote(harnesses.find(h => h.id === id)?.command ?? id)}`).join('\n')}
clipboard='ok'
if [ "$(uname -s)" = Linux ]; then
  if grep -qi microsoft /proc/sys/kernel/osrelease 2>/dev/null && command -v powershell.exe >/dev/null 2>&1; then
    clipboard='ok'
  else
    missing=''
    command -v xvfb-run >/dev/null 2>&1 || missing='xvfb'
    py=$(PATH=/usr/bin:/bin command -v python3 2>/dev/null || true)
    if [ -z "$py" ]; then
      missing="\${missing:+$missing,}python3,python3-gi,gir1.2-gtk-3.0"
    elif ! "$py" -I -c "import gi" >/dev/null 2>&1; then
      missing="\${missing:+$missing,}python3-gi,gir1.2-gtk-3.0"
    elif ! "$py" -I -c "import gi; gi.require_version('Gtk','3.0'); from gi.repository import Gtk" >/dev/null 2>&1; then
      missing="\${missing:+$missing,}gir1.2-gtk-3.0"
    fi
    [ -z "$missing" ] || clipboard="missing:$missing"
  fi
fi
wsl_keepalive='not-wsl'
if [ "$(uname -s)" = Linux ] && grep -qi microsoft /proc/sys/kernel/osrelease 2>/dev/null; then
  interop_ok=''
  for f in /proc/sys/fs/binfmt_misc/WSLInterop /proc/sys/fs/binfmt_misc/WSLInterop-late; do
    if [ -r "$f" ] && head -n 1 "$f" 2>/dev/null | grep -qx enabled; then
      interop_ok=1
      break
    fi
  done
  if [ -z "$interop_ok" ]; then
    wsl_keepalive='interop-disabled'
  else
    wsl_exe=''
    if command -v wslpath >/dev/null 2>&1; then
      wsl_exe=$(wslpath -u 'C:\\Windows\\System32\\wsl.exe' 2>/dev/null || true)
    fi
    [ -n "$wsl_exe" ] && [ -e "$wsl_exe" ] || wsl_exe='/mnt/c/Windows/System32/wsl.exe'
    has_sock=''
    for s in /run/WSL/*_interop; do
      if [ -S "$s" ]; then has_sock=1; break; fi
    done
    if [ ! -e "$wsl_exe" ]; then
      wsl_keepalive='missing-wsl-exe'
    elif [ -z "$has_sock" ]; then
      wsl_keepalive='no-interop-socket'
    elif [ -r "$HOME/.outpost/run/wsl-keepalive.json" ] && grep -q '"ok":false' "$HOME/.outpost/run/wsl-keepalive.json" 2>/dev/null; then
      wsl_keepalive='failed'
    else
      wsl_keepalive='ok'
    fi
  fi
fi
printf 'END\\000CLIPBOARD\\000%s\\000WSL_KEEPALIVE\\000%s\\000' "$clipboard" "$wsl_keepalive"
`
}

function status(id: SoftwareId, path: string, code: number, output: string): SoftwareStatus {
  if (!path)
    return {
      id,
      status: 'missing',
      path: null,
      version: null,
      detail:
        id === 'outpost-terminal'
          ? 'Not installed in ~/.outpost/bin.'
          : id === 'claude-agent-acp'
            ? 'Needed for Claude Code sessions in chat. Not installed in ~/.outpost/bin.'
            : machineSoftware.includes(id)
              ? 'Not found on this machine. Ask an administrator to install it.'
              : 'Not found on the interactive login PATH.',
    }
  const version =
    output
      .split(/\r?\n/)
      .map(line => line.trim())
      .find(Boolean) ?? null
  let detail =
    code !== 0
      ? output.trim() || `Version check exited with status ${code}.`
      : !version
        ? 'The version command returned no version.'
        : null
  if (
    !detail &&
    id === 'outpost-terminal' &&
    version !== `outpost-terminal ${terminalService.version} protocol ${terminalService.protocol}`
  )
    detail = `Outpost machine service ${terminalService.version} is required. Install the matching version.`
  if (!detail && id === 'claude-agent-acp' && version !== chatAgents.claude.version)
    detail = `The Claude Code chat adapter ${chatAgents.claude.version} is required. Install the matching version.`
  return { id, status: detail ? 'broken' : 'installed', path, version, detail }
}

export function softwareReport(ids: readonly SoftwareId[], marker: string, { code, stdout, stderr }: CommandResult) {
  const start = stdout.indexOf(`\0${marker}\0`)
  if (code !== 0 || start < 0)
    throw new Error(`Software check failed. ${stderr.trim() || 'Check access to the machine.'}`)
  const fields = stdout.slice(start + marker.length + 2).split('\0')
  const [home, uid, username, shell] = fields.splice(0, 4)
  const environment: ExecutionEnvironment = { home, uid: uid === '' ? null : Number(uid), username, shell }
  const software: SoftwareStatus[] = []
  for (let index = 0; index < ids.length; index++) {
    const [id, path, exit, output] = fields.splice(0, 4)
    if (
      [id, path, exit, output].some(value => typeof value !== 'string') ||
      !ids.includes(id as SoftwareId) ||
      software.some(item => item.id === id) ||
      !/^\d+$/.test(exit)
    )
      throw new Error('Invalid software check response')
    software.push(status(id as SoftwareId, path, Number(exit), output))
  }
  if (
    fields[0] !== 'END' ||
    !home ||
    !absoluteMachinePath(home) ||
    !((uid === '' && /^[A-Za-z]:/.test(home)) || /^\d+$/.test(uid)) ||
    !username ||
    !shell ||
    !absoluteMachinePath(shell)
  )
    throw new Error('Invalid execution environment response')
  const warnings: string[] = []
  for (let i = 1; i + 1 < fields.length; i += 2) {
    const key = fields[i]
    const value = fields[i + 1]
    if (!key || typeof value !== 'string') continue
    if (key === 'CLIPBOARD' && value.startsWith('missing:')) {
      const packages = value
        .slice('missing:'.length)
        .split(',')
        .filter(pkg => /^[a-z0-9.+-]+$/i.test(pkg))
      if (packages.length)
        warnings.push(
          `Native image clipboard is unavailable (missing ${packages.join(', ')}). Pasted images fall back to file paths; ask an administrator to install ${packages.join(' ')} for native clipboard attachments.`,
        )
    } else if (key === 'WSL_KEEPALIVE') {
      if (value === 'interop-disabled') warnings.push(wslKeepaliveWarning('interop-disabled'))
      else if (value === 'missing-wsl-exe') warnings.push(wslKeepaliveWarning('missing-wsl-exe'))
      else if (value === 'no-interop-socket') warnings.push(wslKeepaliveWarning('no-interop-socket'))
      else if (value === 'failed') warnings.push(wslKeepaliveWarning('spawn-failed'))
    }
  }
  return {
    environment,
    checkedAt: new Date().toISOString(),
    software: ids
      .filter(id => environment.uid !== null || id !== 'bash')
      .map(id => software.find(item => item.id === id)!),
    ...(warnings.length ? { warnings } : {}),
  }
}
