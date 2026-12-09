//! Target software inspection (with raw-transport bootstrap fallback for un-enrolled machines)
//! and installation over SSH/Local/WSL transports or outbound machine RPCs.

use crate::error::{ServerError, ServerResult};
use crate::machine_assets::{
    ensure_windows_local_service, ssh_service_installer, ssh_tool_installer, validate_platform,
    MachineAssets, DETECT_PLATFORM_SCRIPT,
};
use crate::sessions::TargetContext;
use crate::signed::now_iso;
use crate::transport::{
    run_command, shell_quote, CommandResult, CommandStdin, LoginMode, OutputCallback, RunOptions,
};
use outpost_protocol::machine::MACHINE_PROTOCOL_VERSION;
use outpost_protocol::target::{
    setup_targets, ExecutionEnvironment, SoftwareId, SoftwareReport, SoftwareState, SoftwareStatus,
    Target,
};
use outpost_protocol::WORKSPACE_VERSION;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const CHAT_AGENTS_JSON: &str = include_str!("../../../shared-data/chatAgents.json");

#[derive(serde::Deserialize)]
struct ChatAgentSpec {
    version: String,
    repository: String,
}

fn claude_acp_spec() -> ChatAgentSpec {
    let mut map: HashMap<String, ChatAgentSpec> =
        serde_json::from_str(CHAT_AGENTS_JSON).expect("valid shared-data/chatAgents.json");
    map.remove("claude")
        .expect("claude entry in shared-data/chatAgents.json")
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

pub fn visible_software(ids: &[SoftwareId]) -> Vec<SoftwareId> {
    let visible: Vec<SoftwareId> = ids
        .iter()
        .copied()
        .filter(|&id| id != SoftwareId::Bash)
        .collect();
    if visible.is_empty() { ids.to_vec() } else { visible }
}

/// POSIX software inspection script (zero glibc/musl or python3-gi/GTK3 checks; Linux checks `Xvfb` only).
pub fn posix_inspection_script(ids: &[SoftwareId], marker: &str, socket: Option<&str>) -> String {
    let acp = claude_acp_spec();
    let expected_ver = format!("outpost-terminal {WORKSPACE_VERSION} protocol {MACHINE_PROTOCOL_VERSION}");
    let socket_flag = socket
        .map(|s| format!(" --socket {}", shell_quote(s)))
        .unwrap_or_default();

    let mut lines = vec![
        "set +e".to_owned(),
        format!("printf '%s\\n' {}", shell_quote(marker)),
        r#"printf 'ENV\thome\t%s\n' "${HOME:-}""#.to_owned(),
        r#"printf 'ENV\tusername\t%s\n' "$(id -un 2>/dev/null || printf '%s' "${USER:-}")""#.to_owned(),
        r#"printf 'ENV\tuid\t%s\n' "$(id -u 2>/dev/null || true)""#.to_owned(),
        r#"printf 'ENV\tshell\t%s\n' "${SHELL:-/bin/sh}""#.to_owned(),
        r#"if [ "$(uname -s 2>/dev/null)" = Linux ]; then
  if ! command -v Xvfb >/dev/null 2>&1; then
    printf 'WARN\tInstall Xvfb on this Linux machine so Outpost can paste clipboard images into terminal coding tools.\n'
  fi
fi"#
        .to_owned(),
        r#"emit() { printf 'ITEM\t%s\t%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$4" "$5"; }"#.to_owned(),
        r#"first_line() { printf '%s' "$1" | tr '\r' '\n' | sed -n '/[^[:space:]]/{s/\t/ /g;p;q;}'; }"#.to_owned(),
    ];

    for &id in ids {
        let key = software_id_str(id);
        match id {
            SoftwareId::OutpostTerminal => {
                lines.push(format!(
                    r#"p="$HOME/.outpost/bin/outpost-terminal"
if [ -x "$p" ]; then
  v=$("$p" --version{socket_flag} 2>&1)
  rc=$?
  fl=$(first_line "$v")
  if [ "$rc" -eq 0 ] && [ "$fl" = {} ]; then
    emit {key} installed "$p" "$fl" ""
  else
    emit {key} broken "$p" "$fl" "Install or update the Outpost machine service."
  fi
else
  emit {key} missing "" "" ""
fi"#,
                    shell_quote(&expected_ver)
                ));
            }
            SoftwareId::ClaudeAgentAcp => {
                lines.push(format!(
                    r#"p="$HOME/.outpost/bin/claude-agent-acp"
if [ -x "$p" ]; then
  v=$("$p" --version 2>&1 </dev/null)
  rc=$?
  fl=$(first_line "$v")
  if [ "$rc" -eq 0 ] && [ "$fl" = {} ]; then
    emit {key} installed "$p" "$fl" ""
  else
    emit {key} broken "$p" "$fl" "Update the Claude Code chat adapter."
  fi
else
  emit {key} missing "" "" ""
fi"#,
                    shell_quote(&acp.version)
                ));
            }
            _ => {
                let cmd = match id {
                    SoftwareId::Bash => "bash",
                    _ => id.to_harness().map(|h| h.definition().command.as_str()).unwrap_or(key),
                };
                lines.push(format!(
                    r#"p=$(command -v {cmd} 2>/dev/null || true)
if [ -n "$p" ] && [ -x "$p" ]; then
  v=$("$p" --version 2>&1 </dev/null | head -n 1 | tr '\r\t' '  ')
  emit {key} installed "$p" "$v" ""
else
  emit {key} missing "" "" ""
fi"#
                ));
            }
        }
    }
    lines.join("\n")
}

/// Parse the marked output produced by `posix_inspection_script` (TSV) OR `outpost-machine`'s
/// `software.inspect` RPC (NUL-delimited across Unix & Windows).
pub fn parse_software_report(
    ids: &[SoftwareId],
    marker: &str,
    result: &CommandResult,
) -> ServerResult<SoftwareReport> {
    if let Some((_, nul_rest)) = result.stdout.split_once(&format!("\0{marker}\0")) {
        return parse_nul_software_report(ids, nul_rest);
    }

    let text = result.stdout.replace("\r\n", "\n");
    let Some(after) = text.split_once(&format!("{marker}\n")).map(|(_, rest)| rest) else {
        let hint = result.stderr.trim();
        return Err(ServerError::bad_gateway(if hint.is_empty() {
            "Could not inspect software on this machine."
        } else {
            hint
        }));
    };

    let mut home = String::new();
    let mut username = String::new();
    let mut uid: Option<u32> = None;
    let mut shell = String::new();
    let mut warnings = Vec::new();
    let mut by_id: HashMap<String, SoftwareStatus> = HashMap::new();

    for line in after.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        match parts.first().copied() {
            Some("ENV") if parts.len() >= 3 => match parts[1] {
                "home" => home = parts[2].to_owned(),
                "username" => username = parts[2].to_owned(),
                "uid" => uid = parts[2].parse::<u32>().ok(),
                "shell" => shell = parts[2].to_owned(),
                _ => {}
            },
            Some("WARN") if parts.len() >= 2 => {
                let w = parts[1..].join("\t").trim().to_owned();
                if !w.is_empty() {
                    warnings.push(w);
                }
            }
            Some("ITEM") if parts.len() >= 6 => {
                let id_str = parts[1];
                let Ok(id) = serde_json::from_value::<SoftwareId>(Value::String(id_str.to_owned()))
                else {
                    continue;
                };
                let status = match parts[2] {
                    "installed" => SoftwareState::Installed,
                    "broken" => SoftwareState::Broken,
                    _ => SoftwareState::Missing,
                };
                let opt = |s: &str| (!s.is_empty()).then(|| s.to_owned());
                by_id.insert(
                    id_str.to_owned(),
                    SoftwareStatus {
                        id,
                        status,
                        path: opt(parts[3]),
                        version: opt(parts[4]),
                        detail: opt(parts[5]),
                    },
                );
            }
            _ => {}
        }
    }

    if home.is_empty() || username.is_empty() || shell.is_empty() {
        return Err(ServerError::bad_gateway(
            "Machine inspection returned an incomplete execution environment.",
        ));
    }

    let mut software = Vec::with_capacity(ids.len());
    for &id in ids {
        if let Some(st) = by_id.remove(software_id_str(id)) {
            software.push(st);
        }
    }
    Ok(SoftwareReport {
        environment: ExecutionEnvironment { home, username, uid, shell },
        checked_at: now_iso(),
        software,
        warnings: (!warnings.is_empty()).then_some(warnings),
    })
}

fn first_nonempty_line(s: &str) -> Option<String> {
    s.replace('\r', "\n")
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

fn parse_nul_software_report(ids: &[SoftwareId], rest: &str) -> ServerResult<SoftwareReport> {
    let fields: Vec<&str> = rest.split('\0').collect();
    if fields.len() < 4 {
        return Err(ServerError::bad_gateway(
            "Machine inspection returned an incomplete execution environment.",
        ));
    }
    let home = fields[0].to_owned();
    let uid = fields[1].parse::<u32>().ok();
    let username = fields[2].to_owned();
    let shell = fields[3].to_owned();
    if home.is_empty() || username.is_empty() || shell.is_empty() {
        return Err(ServerError::bad_gateway(
            "Machine inspection returned an incomplete execution environment.",
        ));
    }

    let expected_ver =
        format!("outpost-terminal {WORKSPACE_VERSION} protocol {MACHINE_PROTOCOL_VERSION}");
    let acp = claude_acp_spec();
    let mut by_id: HashMap<String, SoftwareStatus> = HashMap::new();
    let mut warnings = Vec::new();

    let mut idx = 4;
    while idx < fields.len() {
        let key = fields[idx];
        if key == "END" {
            idx += 1;
            while idx + 1 < fields.len() {
                let tag = fields[idx];
                let val = fields[idx + 1];
                match (tag, val) {
                    ("CLIPBOARD", "missing:xvfb") => warnings.push(
                        "Install Xvfb on this Linux machine so Outpost can paste clipboard images into terminal coding tools.".into(),
                    ),
                    ("WSL_KEEPALIVE", "interop-disabled") => warnings.push(
                        "WSL interop is disabled; sessions may stop if WSL idles out.".into(),
                    ),
                    ("WSL_KEEPALIVE", "missing-wsl-exe") => warnings.push(
                        "Could not find wsl.exe from WSL; sessions may stop if WSL idles out.".into(),
                    ),
                    ("WSL_KEEPALIVE", "no-interop-socket" | "failed") => warnings.push(
                        "WSL keepalive could not start; sessions may stop if WSL idles out.".into(),
                    ),
                    _ => {}
                }
                idx += 2;
            }
            break;
        }
        if idx + 3 >= fields.len() {
            break;
        }
        let path_str = fields[idx + 1];
        let code = fields[idx + 2].parse::<i32>().unwrap_or(1);
        let output = fields[idx + 3];
        idx += 4;

        let Ok(id) = serde_json::from_value::<SoftwareId>(Value::String(key.to_owned())) else {
            continue;
        };
        let path = (!path_str.is_empty()).then(|| path_str.to_owned());
        let first_line = first_nonempty_line(output);
        let (status, version, detail) = if path.is_none() {
            (SoftwareState::Missing, None, None)
        } else if code != 0 {
            (
                SoftwareState::Broken,
                first_line.clone(),
                Some(first_line.unwrap_or_else(|| format!("{} exited with status {code}.", id.label()))),
            )
        } else {
            match id {
                SoftwareId::OutpostTerminal => {
                    if first_line.as_deref() == Some(expected_ver.as_str()) {
                        (SoftwareState::Installed, first_line, None)
                    } else {
                        (
                            SoftwareState::Broken,
                            first_line,
                            Some("Install or update the Outpost machine service.".into()),
                        )
                    }
                }
                SoftwareId::ClaudeAgentAcp => {
                    if first_line.as_deref() == Some(acp.version.as_str()) {
                        (SoftwareState::Installed, first_line, None)
                    } else {
                        (
                            SoftwareState::Broken,
                            first_line,
                            Some("Update the Claude Code chat adapter.".into()),
                        )
                    }
                }
                _ => (SoftwareState::Installed, first_line, None),
            }
        };
        by_id.insert(key.to_owned(), SoftwareStatus { id, status, path, version, detail });
    }

    let mut software = Vec::with_capacity(ids.len());
    for &id in ids {
        if let Some(st) = by_id.remove(software_id_str(id)) {
            software.push(st);
        }
    }
    Ok(SoftwareReport {
        environment: ExecutionEnvironment { home, username, uid, shell },
        checked_at: now_iso(),
        software,
        warnings: (!warnings.is_empty()).then_some(warnings),
    })
}

/// POSIX non-interactive login-shell installer script for an optional coding tool.
pub fn posix_tool_installer(id: SoftwareId) -> ServerResult<String> {
    let acp = claude_acp_spec();
    let script = match id {
        SoftwareId::Claude => "set -eu\ncurl -fsSL https://claude.ai/install.sh | bash\n".to_owned(),
        SoftwareId::Codex => {
            "set -eu\ncommand -v npm >/dev/null 2>&1 || { echo 'Install Node.js/npm first to install Codex.' >&2; exit 1; }\nnpm install -g @openai/codex\n".to_owned()
        }
        SoftwareId::Kimi => "set -eu\ncurl -LsSf https://code.kimi.com/install.sh | bash\n".to_owned(),
        SoftwareId::Deepseek => {
            "set -eu\necho 'Install DeepSeek Harness (dsh) using your organization installer.' >&2; exit 1\n".to_owned()
        }
        SoftwareId::Antigravity => {
            "set -eu\necho 'Install Antigravity CLI (agy) from https://antigravity.google.' >&2; exit 1\n".to_owned()
        }
        SoftwareId::Pi => {
            "set -eu\ncommand -v npm >/dev/null 2>&1 || { echo 'Install Node.js/npm first to install Pi.' >&2; exit 1; }\nnpm install -g @mariozechner/pi-coding-agent\n".to_owned()
        }
        SoftwareId::Omp => {
            "set -eu\ncommand -v npm >/dev/null 2>&1 || { echo 'Install Node.js/npm first to install Oh My Pi.' >&2; exit 1; }\nnpm install -g @oh-my-pi/pi-coding-agent\n".to_owned()
        }
        SoftwareId::Nex => "set -eu\ncurl -fsSL https://nex.dev/install.sh | sh\n".to_owned(),
        SoftwareId::ClaudeAgentAcp => format!(
            r#"set -eu
version={}
repo={}
os=$(uname -s)
arch=$(uname -m)
case "$arch" in
  x86_64|amd64) arch=x64 ;;
  aarch64|arm64) arch=arm64 ;;
  *) echo "Unsupported architecture: $arch" >&2; exit 1 ;;
esac
case "$os" in
  Darwin) asset="claude-agent-acp-darwin-$arch.zip" ;;
  Linux)
    suffix=""
    if [ ! -e /lib/ld-linux-x86-64.so.2 ] && [ ! -e /lib/ld-linux-aarch64.so.1 ] && [ ! -e /lib64/ld-linux-x86-64.so.2 ]; then
      suffix="-musl"
    fi
    asset="claude-agent-acp-linux-$arch$suffix.tar.gz"
    ;;
  *) echo "Unsupported OS: $os" >&2; exit 1 ;;
esac
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
url="https://github.com/$repo/releases/download/v$version/$asset"
curl -fsSL "$url" -o "$work/$asset"
mkdir -p "$work/unpacked" "$HOME/.outpost/agents" "$HOME/.outpost/bin"
case "$asset" in
  *.zip) unzip -q "$work/$asset" -d "$work/unpacked" ;;
  *) tar -xzf "$work/$asset" -C "$work/unpacked" ;;
esac
chmod 700 "$work/unpacked/claude-agent-acp"
[ "$("$work/unpacked/claude-agent-acp" --version)" = "$version" ] || {{ echo 'Unexpected adapter version.' >&2; exit 1; }}
rm -rf "$HOME/.outpost/agents/claude-agent-acp-$version"
mv "$work/unpacked" "$HOME/.outpost/agents/claude-agent-acp-$version"
ln -sfn "../agents/claude-agent-acp-$version/claude-agent-acp" "$HOME/.outpost/bin/.claude-agent-acp.new"
mv -f "$HOME/.outpost/bin/.claude-agent-acp.new" "$HOME/.outpost/bin/claude-agent-acp"
"#,
            shell_quote(&acp.version),
            shell_quote(&acp.repository),
        ),
        SoftwareId::Bash | SoftwareId::OutpostTerminal => {
            return Err(ServerError::bad_request(format!(
                "{} is installed via the core machine setup.",
                id.label()
            )));
        }
    };
    Ok(script)
}

pub struct SoftwareClient {
    assets: Arc<MachineAssets>,
    env: HashMap<String, String>,
    service_locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl SoftwareClient {
    pub fn new(assets: Arc<MachineAssets>, env: HashMap<String, String>) -> Self {
        Self { assets, env, service_locks: Mutex::new(HashMap::new()) }
    }

    async fn report(
        &self,
        ctx: &TargetContext,
        cancel: Option<&CancellationToken>,
        bootstrap: bool,
    ) -> ServerResult<SoftwareReport> {
        let marker = format!("OUTPOST_SOFTWARE_{}", Uuid::new_v4());
        let ids = &SoftwareId::ALL;
        let result = if bootstrap && let Some(ref transport) = ctx.transport {
            let script = posix_inspection_script(ids, &marker, Some(&ctx.machine.socket));
            run_command(
                &transport.login(LoginMode::Interactive, None),
                CommandStdin::Bytes(script.into_bytes()),
                &RunOptions {
                    env: Some(self.env.clone()),
                    timeout: Duration::from_secs(45),
                    cancel: cancel.cloned(),
                    on_output: None,
                },
            )
            .await?
        } else {
            ctx.machine
                .call::<CommandResult>(
                    "software.inspect",
                    json!({ "ids": ids, "marker": marker }),
                    Duration::from_secs(50),
                    cancel,
                )
                .await?
        };
        parse_software_report(ids, &marker, &result)
    }

    /// Inspect installed software, automatically falling back to raw SSH/WSL/local bootstrap
    /// when `outpost-terminal` is missing or outdated on a brand-new machine.
    pub async fn inspect(
        &self,
        ctx: &TargetContext,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<SoftwareReport> {
        match self.report(ctx, cancel, false).await {
            Ok(rep) => Ok(rep),
            Err(err)
                if ctx.transport.is_some()
                    && !(matches!(ctx.target, Target::Local { .. }) && cfg!(windows))
                    && !cancel.is_some_and(CancellationToken::is_cancelled)
                    && err.service_required =>
            {
                self.report(ctx, cancel, true).await
            }
            Err(err) => Err(err),
        }
    }

    pub async fn setup(
        &self,
        ctx: &TargetContext,
        output: OutputCallback,
        cancel: CancellationToken,
        requested: Option<&[SoftwareId]>,
    ) -> ServerResult<()> {
        let native_windows = matches!(ctx.target, Target::Local { .. }) && cfg!(windows);
        let transport = if native_windows { None } else { ctx.transport.as_ref() };
        let requested_slice = requested.unwrap_or(&[]);
        let mut targets = setup_targets(requested_slice);
        output("Checking the machine and installed software…\n");

        if native_windows
            && ensure_windows_local_service(&self.assets, &ctx.machine.socket, Some(cancel.clone()))
                .await?
        {
            ctx.machine.restart();
        }

        let initial = self.report(ctx, Some(&cancel), !native_windows).await?;
        // Native Windows targets (local or outbound) use PowerShell/ConPTY directly and do not
        // require Bash unless explicitly requested.
        if (native_windows || initial.environment.uid.is_none())
            && !requested_slice.contains(&SoftwareId::Bash)
        {
            targets.retain(|&id| id != SoftwareId::Bash);
        }
        let missing: Vec<SoftwareId> = initial
            .software
            .iter()
            .filter(|s| targets.contains(&s.id) && s.status != SoftwareState::Installed)
            .map(|s| s.id)
            .collect();

        let opts = RunOptions {
            env: Some(self.env.clone()),
            timeout: Duration::from_secs(15 * 60),
            cancel: Some(cancel.clone()),
            on_output: Some(output.clone()),
        };

        let platform = if let Some(tr) = transport
            && !missing.is_empty()
        {
            if matches!(ctx.target, Target::Local { .. }) && cfg!(target_os = "macos") {
                let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
                validate_platform(&format!("darwin-{arch}"))?.to_owned()
            } else {
                let probe = run_command(
                    &tr.shell(&format!("{DETECT_PLATFORM_SCRIPT}\nprintf '%s' \"$platform\"")),
                    CommandStdin::Empty,
                    &RunOptions {
                        env: Some(self.env.clone()),
                        timeout: Duration::from_secs(30),
                        cancel: Some(cancel.clone()),
                        on_output: None,
                    },
                )
                .await?;
                if probe.code != 0 {
                    let msg = probe.stderr.trim();
                    return Err(ServerError::bad_gateway(if msg.is_empty() {
                        "Could not determine machine platform."
                    } else {
                        msg
                    }));
                }
                validate_platform(probe.stdout.trim())?.to_owned()
            }
        } else {
            String::new()
        };

        for id in missing {
            if cancel.is_cancelled() {
                return Err(ServerError::cancelled("The operation was cancelled."));
            }
            output(&format!("Installing {}…\n", id.label()));
            let result = if id == SoftwareId::OutpostTerminal {
                let Some(tr) = transport else {
                    return Err(ServerError::conflict(
                        "Run the machine setup command again to update the outbound service.",
                    ));
                };
                let lock_key = format!("{}:{}", ctx.owner.user_id, ctx.target.id());
                let lock = {
                    let mut g = self.service_locks.lock();
                    g.entry(lock_key)
                        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                        .clone()
                };
                let _guard = lock.lock().await;
                let asset = self.assets.service(&platform).await?;
                let res = run_command(
                    &tr.shell(&ssh_service_installer(&ctx.machine.socket, &asset.sha256)),
                    CommandStdin::File(asset.path),
                    &opts,
                )
                .await?;
                if res.code == 0 {
                    ctx.machine.restart();
                }
                res
            } else if let Some(tr) = transport {
                if let Some(asset) = self.assets.approved_tool(&platform, id).await? {
                    run_command(
                        &tr.shell(&ssh_tool_installer(&asset.sha256)),
                        CommandStdin::File(asset.path),
                        &opts,
                    )
                    .await?
                } else {
                    let script = posix_tool_installer(id)?;
                    run_command(
                        &tr.login(LoginMode::NonInteractive, None),
                        CommandStdin::Bytes(script.into_bytes()),
                        &opts,
                    )
                    .await?
                }
            } else {
                let res = ctx
                    .machine
                    .call::<CommandResult>(
                        "software.install",
                        json!({ "id": id }),
                        Duration::from_secs(15 * 60 + 5),
                        Some(&cancel),
                    )
                    .await?;
                if !res.stdout.is_empty() {
                    output(&res.stdout);
                }
                if !res.stderr.is_empty() {
                    output(&res.stderr);
                }
                res
            };

            if result.code != 0 {
                return Err(ServerError::bad_gateway(format!(
                    "Installation failed for {}. Review the setup log and retry.",
                    id.label()
                )));
            }
        }

        let verified = self.inspect(ctx, Some(&cancel)).await?;
        let remaining: Vec<&str> = verified
            .software
            .iter()
            .filter(|s| targets.contains(&s.id) && s.status != SoftwareState::Installed)
            .map(|s| s.id.label())
            .collect();
        if !remaining.is_empty() {
            return Err(ServerError::bad_gateway(format!(
                "Check the installation of {}.",
                remaining.join(", ")
            )));
        }
        ctx.db
            .set_target_environment(
                ctx.owner.user_id.clone(),
                ctx.target.id().to_owned(),
                verified.environment,
            )
            .await?;

        let done = visible_software(requested.filter(|r| !r.is_empty()).unwrap_or(&SoftwareId::CORE));
        if requested.is_some_and(|r| !r.is_empty()) {
            let names = done.iter().map(|s| s.label()).collect::<Vec<_>>().join(", ");
            let verb = if done.len() == 1 { "is" } else { "are" };
            output(&format!("{names} {verb} ready.\n"));
        } else {
            output("The machine service is ready.\n");
        }
        Ok(())
    }
}
