//! Canonical POSIX shell helpers for software inspection, tool installation, and login shells.
//!
//! Shared by `outpost-server` (SSH/WSL/local POSIX transports) and `outpost-machine`
//! (outbound machines) so every transport runs the exact same scripts driven directly
//! by `shared-data/harnesses.json` and `shared-data/chatAgents.json`.

use crate::harness::{HarnessDef, HarnessInstaller};
use crate::target::SoftwareId;
use crate::validate::shell_quote;
use serde::Deserialize;

pub const CHAT_AGENTS_JSON: &str = include_str!("../../../shared-data/chatAgents.json");

/// Standard user-local bin directories prepended to PATH and system fallback directories
/// appended after PATH in every POSIX login shell so user-installed tools (`~/.local/bin`,
/// `~/.cargo/bin`) are discovered without allowing `/opt/homebrew/bin` or `/usr/local/bin`
/// to shadow version managers (`nvm`, `fnm`, `volta`, `mise`, `pyenv`) loaded by the profile.
pub const SUPPORTING_PATH: &str = r#"PATH="$HOME/.outpost/bin:$HOME/.local/bin:$HOME/.cargo/bin:$HOME/bin:$PATH:/opt/homebrew/bin:/usr/local/bin"; export PATH"#;

#[derive(Debug, Clone, Deserialize)]
pub struct ClaudeAgentMeta {
    pub package: String,
    pub version: String,
    pub repository: String,
    pub license: String,
}

#[derive(Debug, Clone, Deserialize)]
struct ChatAgentsFile {
    claude: ClaudeAgentMeta,
}

pub fn claude_agent_meta() -> ClaudeAgentMeta {
    serde_json::from_str::<ChatAgentsFile>(CHAT_AGENTS_JSON)
        .expect("shared-data/chatAgents.json must be valid JSON")
        .claude
}

pub fn software_id_str(id: SoftwareId) -> &'static str {
    match id {
        SoftwareId::Bash => "bash",
        SoftwareId::OutpostTerminal => "outpost-terminal",
        SoftwareId::Claude => "claude",
        SoftwareId::Codex => "codex",
        SoftwareId::Kimi => "kimi",
        SoftwareId::Deepseek => "deepseek",
        SoftwareId::Antigravity => "antigravity",
        SoftwareId::Pi => "pi",
        SoftwareId::Omp => "omp",
        SoftwareId::Opencode => "opencode",
        SoftwareId::ClaudeAgentAcp => "claude-agent-acp",
    }
}

pub fn software_command(id: SoftwareId) -> &'static str {
    if let Some(h) = id.to_harness() {
        return &h.definition().command;
    }
    software_id_str(id)
}

/// POSIX login-shell invocation wrapper that loads the target user's login profile
/// (`-lic` for interactive probes/nodes, `-lc` for batch installers) and exports
/// [`SUPPORTING_PATH`]. Falls back cleanly to `bash` and `/bin/sh` when `$SHELL` is
/// non-POSIX (e.g. `fish`) or missing.
pub fn posix_login_shell(interactive: bool, command: Option<&str>) -> String {
    let flags = if interactive { "-lic" } else { "-lc" };
    let cmd = command.unwrap_or("exec sh -s");
    let run = shell_quote(&format!("{SUPPORTING_PATH}\n{cmd}"));
    format!(
        "case \"${{SHELL##*/}}\" in\n  bash|zsh) if [ -x \"$SHELL\" ]; then exec \"$SHELL\" {flags} {run}; fi ;;\nesac\nif command -v bash >/dev/null 2>&1; then exec bash {flags} {run}; fi\nexec sh -c {run}"
    )
}

/// NUL-delimited POSIX software inspection script with a 4-second per-tool watchdog,
/// Linux `Xvfb` clipboard check, and WSL keepalive diagnostics.
pub fn posix_inspection_script(
    ids: &[SoftwareId],
    marker: &str,
    machine_socket: Option<&str>,
) -> String {
    let socket_clause = match machine_socket {
        Some(sock) => format!(
            "if [ \"$tool\" = outpost-terminal ]; then set -- \"$@\" --socket {}; fi",
            shell_quote(sock)
        ),
        None => String::new(),
    };
    let probes: String = ids
        .iter()
        .map(|&id| {
            format!(
                "probe {} {}",
                shell_quote(software_id_str(id)),
                shell_quote(software_command(id))
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    format!(
        r#"set -eu
{SUPPORTING_PATH}
shell="${{SHELL:-/bin/bash}}"
case "${{shell##*/}}" in bash|zsh) ;; *) shell=$(command -v bash || printf /bin/bash) ;; esac
printf '\000%s\000%s\000%s\000%s\000%s\000' {marker_q} "$HOME" "$(id -u)" "$(id -un)" "$shell"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT HUP INT TERM
probe() {{
  tool=$1
  command=$2
  path=$(command -v "$command" || true)
  if [ "$tool" = outpost-terminal ] || [ "$tool" = claude-agent-acp ]; then
    path="$HOME/.outpost/bin/$tool"
    [ -x "$path" ] || path=''
  fi
  if [ -z "$path" ]; then
    printf '%s\000\000127\000\000' "$tool"
    return
  fi
  rm -f "$work/finished"
  set -- --version
  {socket_clause}
  (
    # Outpost checks its enrollment in SQLite. A process-wide file limit
    # here also prevents SQLite from creating its shared-memory file.
    if [ "$tool" != outpost-terminal ]; then ulimit -f 32; fi
    exec "$path" "$@"
  ) >"$work/output" 2>&1 < /dev/null &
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
  output=$(head -c 4096 "$work/output" | tr -d '\000')
  if [ -f "$work/timedout" ]; then code=124; output='Version check timed out after 4 seconds'; rm "$work/timedout"; fi
  printf '%s\000%s\000%s\000%s\000' "$tool" "$path" "$code" "$output"
}}
{probes}
clipboard='ok'
if [ "$(uname -s)" = Linux ]; then
  if grep -qi microsoft /proc/sys/kernel/osrelease 2>/dev/null && command -v powershell.exe >/dev/null 2>&1; then
    clipboard='ok'
  elif ! command -v Xvfb >/dev/null 2>&1; then
    clipboard='missing:xvfb'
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
      wsl_exe=$(wslpath -u 'C:\Windows\System32\wsl.exe' 2>/dev/null || true)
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
printf 'END\000CLIPBOARD\000%s\000WSL_KEEPALIVE\000%s\000' "$clipboard" "$wsl_keepalive"
"#,
        marker_q = shell_quote(marker),
    )
}

/// Canonical POSIX best-effort tool installer script driven by `shared-data/harnesses.json`
/// and `shared-data/chatAgents.json`. Sub-installers receive `</dev/null` so they never
/// consume the outer `sh -s` stdin pipe, and failures print clear diagnostics to stderr.
pub fn posix_tool_installer(id: SoftwareId) -> Result<String, String> {
    let requirements = r#"require_command() {
  command -v "$1" >/dev/null 2>&1 && return
  echo "$1 is missing on this machine. Outpost installs nothing with administrator rights: ask an administrator to install $2, then set up again." >&2
  exit 1
}"#;

    if id == SoftwareId::OutpostTerminal {
        return Err(format!("{} is installed via the core machine setup.", id.label()));
    }

    if id == SoftwareId::ClaudeAgentAcp {
        let meta = claude_agent_meta();
        return Ok(format!(
            r#"#!/bin/sh
set -eu
# Install the official Claude Code ACP adapter {version} ({license}) for Outpost Chat.
# Outpost runs it with this machine's own claude, so its bundled copy is removed.
{requirements}
require_command curl curl
case "$(uname -m)" in
  x86_64|amd64) arch=x64 ;;
  aarch64|arm64) arch=arm64 ;;
  *) echo "Unsupported CPU architecture '$(uname -m)': the Claude Code ACP adapter requires x86_64 or arm64." >&2; exit 1 ;;
esac
case "$(uname -s)" in
  Darwin)
    require_command unzip unzip
    asset="claude-agent-acp-darwin-$arch.zip" ;;
  Linux)
    require_command tar tar
    suffix=''
    if ldd --version 2>&1 | grep -qi musl; then
      suffix=-musl
      [ -e /usr/lib/libstdc++.so.6 ] || {{
        echo 'The Claude Code ACP adapter needs libstdc++, which is missing on this machine. Outpost installs nothing with administrator rights: ask an administrator to install libstdc++ and libgcc, then set up again.' >&2
        exit 1
      }}
    fi
    asset="claude-agent-acp-linux-$arch$suffix.tar.gz" ;;
  *) echo "Unsupported OS '$(uname -s)': the Claude Code ACP adapter requires macOS or Linux." >&2; exit 1 ;;
esac
version='{version}'
umask 077
mkdir -p "$HOME/.outpost/bin" "$HOME/.outpost/agents"
work=$(mktemp -d "$HOME/.outpost/agents/.install.XXXXXX")
trap 'rm -rf "$work"' EXIT HUP INT TERM
url="https://github.com/{repo}/releases/download/v$version/$asset"
echo "Downloading Claude Code ACP adapter $version ($asset) from $url..."
if ! curl --proto '=https' --tlsv1.2 -fSL --connect-timeout 15 --max-time 900 "$url" -o "$work/$asset" </dev/null; then
  echo "Failed to download $url. Check network, proxy, or firewall access on this machine." >&2
  exit 1
fi
mkdir "$work/unpacked"
case "$asset" in
  *.zip) unzip -q "$work/$asset" -d "$work/unpacked" </dev/null ;;
  *) tar -xzf "$work/$asset" -C "$work/unpacked" </dev/null ;;
esac
rm -f "$work/$asset" "$work/unpacked/claude"
chmod 700 "$work/unpacked/claude-agent-acp"
actual_version=$("$work/unpacked/claude-agent-acp" --version </dev/null 2>&1 || true)
[ "$actual_version" = "$version" ] || {{ echo "Unexpected adapter version: expected '$version', got '$actual_version'." >&2; exit 1; }}
rm -rf "$HOME/.outpost/agents/claude-agent-acp-$version"
mv "$work/unpacked" "$HOME/.outpost/agents/claude-agent-acp-$version"
ln -sfn "../agents/claude-agent-acp-$version/claude-agent-acp" "$HOME/.outpost/bin/.claude-agent-acp.new"
mv -f "$HOME/.outpost/bin/.claude-agent-acp.new" "$HOME/.outpost/bin/claude-agent-acp"
echo "Claude Code ACP adapter $version installed."
"#,
            version = meta.version,
            license = meta.license,
            repo = meta.repository,
        ));
    }

    if let Some(hid) = id.to_harness() {
        let def: &'static HarnessDef = hid.definition();
        return match &def.installer {
            None => Ok(format!(
                "#!/bin/sh\necho '{} is not installed for this account, or `{}` is not on its login PATH. Outpost does not auto-install {}: install it manually on this machine, then check Software again.' >&2\nexit 1\n",
                def.label, def.command, def.label
            )),
            Some(HarnessInstaller::Npm { package, node }) => {
                let mut parts = node.split('.');
                let major: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(18);
                let minor: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                Ok(format!(
                    r#"#!/bin/sh
set -eu
# Best-effort install of {label} via npm as the execution user.
command -v node >/dev/null 2>&1 && command -v npm >/dev/null 2>&1 || {{ echo 'Node.js {node} or newer and npm are required to install {label}. Install Node.js first, then retry.' >&2; exit 1; }}
node_ver=$(node -v 2>/dev/null || echo unknown)
node -e 'const [major,minor]=process.versions.node.split(".").map(Number);if(major<{major}||(major==={major}&&minor<{minor}))process.exit(1)' || {{ echo "Node.js {node} or newer is required to install {label} (found $node_ver)." >&2; exit 1; }}
echo "Installing {label} ({package}) with npm into $HOME/.local..."
npm install --global --prefix "$HOME/.local" '{package}' </dev/null
echo '{label} installed. Configure its model provider before starting a session.'
"#,
                    label = def.label
                ))
            }
            Some(HarnessInstaller::Script { url, shell }) => {
                let bash_req = if shell == "bash" {
                    "require_command bash Bash\n"
                } else {
                    ""
                };
                Ok(format!(
                    r#"#!/bin/sh
set -eu
# Best-effort install of {label} using its official installer as the execution user.
{requirements}
require_command curl curl
{bash_req}work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT HUP INT TERM
echo "Downloading {label} installer from {url}..."
if ! curl -fsSL --connect-timeout 15 --max-time 120 '{url}' -o "$work/install.sh" </dev/null; then
  echo "Failed to download {label} installer from {url}. Check network, proxy, or firewall access on this machine, or install {label} manually." >&2
  exit 1
fi
echo "Running {label} installer..."
{shell} "$work/install.sh" </dev/null
echo '{label} installer finished.'
"#,
                    label = def.label
                ))
            }
        };
    }

    if id == SoftwareId::Bash {
        return Ok(format!(
            "#!/bin/sh\nset -eu\n{requirements}\nrequire_command bash Bash\n"
        ));
    }

    Err(format!("Unknown software requirement: {}", id.label()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::HarnessId;

    #[test]
    fn login_shell_always_exports_supporting_path() {
        let interactive = posix_login_shell(true, None);
        assert!(interactive.contains(SUPPORTING_PATH));
        assert!(interactive.contains("-lic"));
        assert!(interactive.contains("exec sh -s"));
        assert!(!interactive.contains("fish"));

        let batch = posix_login_shell(false, Some("echo hi"));
        assert!(batch.contains(SUPPORTING_PATH));
        assert!(batch.contains("-lc"));
        assert!(batch.contains("echo hi"));

        // System fallback directories must come AFTER `$PATH` so they never shadow
        // version managers (`nvm`, `fnm`, `mise`, `pyenv`) configured by the login profile.
        let path_pos = SUPPORTING_PATH.find("$PATH").expect("$PATH in SUPPORTING_PATH");
        assert!(SUPPORTING_PATH.find("/usr/local/bin").unwrap() > path_pos);
        assert!(SUPPORTING_PATH.find("/opt/homebrew/bin").unwrap() > path_pos);
    }

    #[test]
    fn every_harness_installer_matches_harnesses_json() {
        for hid in HarnessId::ALL {
            let def = hid.definition();
            let sw = SoftwareId::from_harness(hid);
            let script = posix_tool_installer(sw).expect("harness script");
            match &def.installer {
                Some(HarnessInstaller::Script { url, shell }) => {
                    assert!(script.contains(url), "missing url for {hid:?}");
                    assert!(
                        script.contains(&format!("{shell} \"$work/install.sh\" </dev/null")),
                        "missing shell invocation for {hid:?}"
                    );
                }
                Some(HarnessInstaller::Npm { package, node }) => {
                    assert!(script.contains(package), "missing npm package for {hid:?}");
                    assert!(script.contains(node), "missing node version for {hid:?}");
                    assert!(script.contains("</dev/null"));
                }
                None => {
                    assert!(script.contains("does not auto-install"), "missing manual hint for {hid:?}");
                    assert!(script.contains("exit 1"));
                }
            }
        }
        assert!(posix_tool_installer(SoftwareId::OutpostTerminal).is_err());
        let acp = posix_tool_installer(SoftwareId::ClaudeAgentAcp).expect("acp script");
        assert!(acp.contains(&claude_agent_meta().version));
        assert!(acp.contains("libstdc++.so.6"));
    }
}
