//! Software inspection and installation on a managed Outpost machine.
//!
//! Uses POSIX login shells on Unix and native direct probes / installers on Windows.
//! Because Linux clipboard uses pure-Rust `x11rb` + private `Xvfb` (zero Python/GTK),
//! Linux only checks for `Xvfb` rather than `python3-gi`/`gir1.2-gtk-3.0`.

use crate::error::{MachineError, MachineResult};
use crate::processes::platform_command;
use crate::state::{home_dir, shell_quote, which, StateDir};
use outpost_protocol::harness::{HarnessDef, HarnessId, HarnessInstaller};
use outpost_protocol::target::SoftwareId;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

pub const CHAT_AGENTS_JSON: &str = include_str!("../../../shared-data/chatAgents.json");

const SUPPORTING_PATH: &str =
    r#"PATH="$HOME/.outpost/bin:$HOME/.local/bin:$HOME/.cargo/bin:$HOME/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"; export PATH"#;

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
        .expect("chatAgents.json is valid")
        .claude
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// POSIX login shell wrapper loading interactive (inspection) or non-interactive (install) profiles.
pub fn login_shell(interactive: bool, command: &str) -> String {
    let flags = if interactive { "-lic" } else { "-lc" };
    let run = shell_quote(&format!("{SUPPORTING_PATH}\n{command}"));
    format!(
        "case \"${{SHELL##*/}}\" in\n  bash|zsh) if [ -x \"$SHELL\" ]; then exec \"$SHELL\" {flags} {run}; fi ;;\nesac\nif command -v bash >/dev/null 2>&1; then exec bash {flags} {run}; fi\nexec sh -c {run}"
    )
}

fn software_id_str(id: SoftwareId) -> &'static str {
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
        SoftwareId::Nex => "nex",
        SoftwareId::ClaudeAgentAcp => "claude-agent-acp",
    }
}

fn software_command(id: SoftwareId) -> &'static str {
    if let Some(h) = id.to_harness() {
        return &h.definition().command;
    }
    software_id_str(id)
}

/// POSIX sh inspection script run on Unix/macOS/Linux/WSL.
pub fn inspection_script(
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

/// POSIX sh tool installer script for `id`.
pub fn tool_installer_script(id: SoftwareId) -> MachineResult<String> {
    let requirements = r#"require_command() {
  command -v "$1" >/dev/null 2>&1 && return
  echo "$1 is missing on this machine. Outpost installs nothing with administrator rights: ask an administrator to install $2, then set up again." >&2
  exit 1
}"#;

    if id == SoftwareId::ClaudeAgentAcp {
        let meta = claude_agent_meta();
        return Ok(format!(
            r#"#!/bin/sh
set -eu
# Install the official Claude Code ACP adapter {version} ({license}) for Outpost Chat.
{requirements}
require_command curl curl
case "$(uname -m)" in
  x86_64) arch=x64 ;;
  aarch64|arm64) arch=arm64 ;;
  *) echo 'The adapter requires x86_64 or arm64.' >&2; exit 1 ;;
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
    fi
    asset="claude-agent-acp-linux-$arch$suffix.tar.gz" ;;
  *) echo 'The adapter requires macOS or Linux.' >&2; exit 1 ;;
esac
version='{version}'
umask 077
mkdir -p "$HOME/.outpost/bin" "$HOME/.outpost/agents"
work=$(mktemp -d "$HOME/.outpost/agents/.install.XXXXXX")
trap 'rm -rf "$work"' EXIT HUP INT TERM
echo "Downloading the Claude Code ACP adapter $version ($asset)..."
curl --proto '=https' --tlsv1.2 -fSL --connect-timeout 15 --max-time 900 \
  "https://github.com/{repo}/releases/download/v$version/$asset" -o "$work/$asset"
mkdir "$work/unpacked"
case "$asset" in
  *.zip) unzip -q "$work/$asset" -d "$work/unpacked" ;;
  *) tar -xzf "$work/$asset" -C "$work/unpacked" ;;
esac
rm -f "$work/$asset" "$work/unpacked/claude"
chmod 700 "$work/unpacked/claude-agent-acp"
[ "$("$work/unpacked/claude-agent-acp" --version)" = "$version" ] || {{ echo 'Unexpected adapter version.' >&2; exit 1; }}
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
                "#!/bin/sh\necho '{} is not installed for this account, or `{}` is not on its login PATH. Outpost does not install {}: install it on this machine, then check software again.' >&2\nexit 1\n",
                def.label, def.command, def.label
            )),
            Some(HarnessInstaller::Npm { package, node }) => {
                let mut parts = node.split('.');
                let major: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(18);
                let minor: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                Ok(format!(
                    r#"#!/bin/sh
set -eu
command -v node >/dev/null 2>&1 && command -v npm >/dev/null 2>&1 || {{ echo 'Install Node.js {node} or newer and npm first.' >&2; exit 1; }}
node -e 'const [major,minor]=process.versions.node.split(".").map(Number);if(major<{major}||(major==={major}&&minor<{minor}))process.exit(1)' || {{ echo 'Node.js {node} or newer is required.' >&2; exit 1; }}
npm install --global --prefix "$HOME/.local" '{package}'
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
{requirements}
require_command curl curl
{bash_req}work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT HUP INT TERM
curl -fsSL --connect-timeout 15 --max-time 120 '{url}' -o "$work/install.sh"
{shell} "$work/install.sh"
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
    Err(MachineError::bad_request("Unknown software requirement."))
}

/// Run a bounded command with stdin, timeout, and 256 KiB output cap.
async fn run_bounded_command(
    program: &Path,
    args: &[String],
    stdin_input: &str,
    timeout: Duration,
    max_output_bytes: usize,
) -> MachineResult<CommandOutput> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| MachineError::internal(format!("Could not run command: {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        let input = stdin_input.as_bytes().to_vec();
        tokio::spawn(async move {
            let _ = stdin.write_all(&input).await;
            let _ = stdin.shutdown().await;
        });
    }

    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    let read_capped = |mut r: tokio::process::ChildStdout, cap: usize| async move {
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let take = n.min(cap.saturating_sub(out.len()));
                    out.extend_from_slice(&buf[..take]);
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    };
    let read_err_capped = |mut r: tokio::process::ChildStderr, cap: usize| async move {
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match r.read(&mut buf).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let take = n.min(cap.saturating_sub(out.len()));
                    out.extend_from_slice(&buf[..take]);
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    };

    let work = async {
        let (out, err, status) = tokio::join!(
            read_capped(stdout, max_output_bytes),
            read_err_capped(stderr, max_output_bytes),
            child.wait(),
        );
        let code = status.ok().and_then(|s| s.code()).unwrap_or(1);
        CommandOutput { code, stdout: out, stderr: err }
    };

    match tokio::time::timeout(timeout, work).await {
        Ok(res) => Ok(res),
        Err(_) => {
            let _ = child.kill().await;
            Err(MachineError::new(504, "Software command timed out."))
        }
    }
}

/// Inspect installed software on this machine.
pub async fn inspect_software(
    state: &StateDir,
    ids: &[SoftwareId],
    marker: &str,
) -> MachineResult<CommandOutput> {
    if cfg!(windows) {
        return inspect_windows_software(state, ids, marker).await;
    }
    let script = inspection_script(ids, marker, None);
    let shell_cmd = login_shell(true, "exec sh -s");
    run_bounded_command(
        Path::new("sh"),
        &["-c".into(), shell_cmd],
        &script,
        Duration::from_secs(45),
        256 * 1024,
    )
    .await
}

async fn inspect_windows_software(
    state: &StateDir,
    ids: &[SoftwareId],
    marker: &str,
) -> MachineResult<CommandOutput> {
    let shell = which("pwsh", None)
        .or_else(|| which("powershell.exe", None))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe".into());
    let username = std::env::var("USERNAME")
        .or_else(|_| std::env::var("USER"))
        .unwrap_or_else(|_| "user".into());
    let home = home_dir().to_string_lossy().into_owned();

    let mut fields: Vec<String> = vec![
        String::new(),
        marker.to_owned(),
        home,
        String::new(),
        username,
        shell,
    ];

    let mut handles = Vec::with_capacity(ids.len());
    for &id in ids {
        let st = state.clone();
        handles.push(tokio::spawn(async move {
            let id_s = software_id_str(id).to_owned();
            let exe = match id {
                SoftwareId::OutpostTerminal => Some(st.executable_path()),
                SoftwareId::ClaudeAgentAcp => {
                    let bin = st.path("bin").to_string_lossy().into_owned();
                    which("claude-agent-acp", Some(&bin))
                }
                _ => which(software_command(id), None),
            };
            let Some(exe_path) = exe else {
                return [id_s, String::new(), "127".into(), String::new()];
            };
            let exe_str = exe_path.to_string_lossy().into_owned();
            let (prog, argv) = platform_command(&exe_path, &["--version".into()]);
            match run_bounded_command(&prog, &argv, "", Duration::from_secs(6), 16 * 1024).await {
                Ok(res) => {
                    let out = if res.stdout.is_empty() { res.stderr } else { res.stdout };
                    let clean: String = out.replace('\0', "").chars().take(4096).collect();
                    [id_s, exe_str, res.code.to_string(), clean]
                }
                Err(_) => [id_s, exe_str, "1".into(), "The Windows version check failed.".into()],
            }
        }));
    }

    for h in handles {
        if let Ok(quad) = h.await {
            fields.extend(quad);
        }
    }
    fields.push("END".into());
    fields.push(String::new());
    Ok(CommandOutput { code: 0, stdout: fields.join("\0"), stderr: String::new() })
}

/// Install a tool on this machine (locked per software ID).
pub async fn install_tool(state: &StateDir, id: SoftwareId) -> MachineResult<CommandOutput> {
    let lock_name = format!("software-install-{}", software_id_str(id));
    let _lock = state.lock(&lock_name, Duration::from_secs(15 * 60)).await?;

    if cfg!(windows) {
        let meta = claude_agent_meta();
        let pkg: Option<String> = match id {
            SoftwareId::Codex => Some("@openai/codex".into()),
            SoftwareId::Claude => Some("@anthropic-ai/claude-code".into()),
            SoftwareId::ClaudeAgentAcp => Some(format!("{}@{}", meta.package, meta.version)),
            other => other.to_harness().and_then(|h| match &h.definition().installer {
                Some(HarnessInstaller::Npm { package, .. }) => Some(package.clone()),
                _ => None,
            }),
        };
        let Some(pkg) = pkg else {
            return Err(MachineError::conflict(format!(
                "Install {} for this Windows account and refresh Software.",
                id.label()
            )));
        };
        let npm = which("npm", None).ok_or_else(|| {
            MachineError::conflict(
                "Install Node.js and npm for this Windows account, then run setup again.",
            )
        })?;
        let prefix = state.path("bin").to_string_lossy().into_owned();
        let args = vec![
            "install".into(),
            "--global".into(),
            "--prefix".into(),
            prefix,
            pkg,
        ];
        let (prog, argv) = platform_command(&npm, &args);
        return run_bounded_command(&prog, &argv, "", Duration::from_secs(15 * 60), 256 * 1024)
            .await;
    }

    let script = tool_installer_script(id)?;
    let shell_cmd = login_shell(false, "exec sh -s");
    run_bounded_command(
        Path::new("sh"),
        &["-c".into(), shell_cmd],
        &script,
        Duration::from_secs(15 * 60),
        256 * 1024,
    )
    .await
}

#[allow(dead_code)]
fn _use_harness_id(_: HarnessId) {}
