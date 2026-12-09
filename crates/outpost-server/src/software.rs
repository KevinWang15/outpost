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
    run_command, CommandResult, CommandStdin, LoginMode, OutputCallback, RunOptions,
};
use outpost_protocol::machine::MACHINE_PROTOCOL_VERSION;
use outpost_protocol::software::{
    claude_agent_meta, posix_inspection_script, posix_tool_installer as protocol_tool_installer,
    software_command, software_id_str,
};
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

pub fn visible_software(ids: &[SoftwareId]) -> Vec<SoftwareId> {
    let visible: Vec<SoftwareId> = ids
        .iter()
        .copied()
        .filter(|&id| id != SoftwareId::Bash)
        .collect();
    if visible.is_empty() { ids.to_vec() } else { visible }
}

/// Parse the NUL-delimited software report produced by [`posix_inspection_script`]
/// (both raw-transport bootstrap and `outpost-machine`'s `software.inspect` RPC).
pub fn parse_software_report(
    ids: &[SoftwareId],
    marker: &str,
    result: &CommandResult,
) -> ServerResult<SoftwareReport> {
    let Some((_, nul_rest)) = result.stdout.split_once(&format!("\0{marker}\0")) else {
        let hint = result.stderr.trim();
        return Err(ServerError::bad_gateway(if hint.is_empty() {
            "Could not inspect software on this machine."
        } else {
            hint
        }));
    };
    parse_nul_software_report(ids, nul_rest)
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
    let acp = claude_agent_meta();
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

/// POSIX non-interactive login-shell installer script for an optional coding tool
/// (delegates to the single source of truth in `outpost_protocol::software`).
pub fn posix_tool_installer(id: SoftwareId) -> ServerResult<String> {
    if id == SoftwareId::Bash || id == SoftwareId::OutpostTerminal {
        return Err(ServerError::bad_request(format!(
            "{} is installed via the core machine setup.",
            id.label()
        )));
    }
    protocol_tool_installer(id).map_err(ServerError::bad_request)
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
                output(&format!(
                    "\n{} installer exited with status {}.\n",
                    id.label(),
                    result.code
                ));
                return Err(ServerError::bad_gateway(format!(
                    "Installation failed for {} (exit code {}). Review the setup log and retry.",
                    id.label(),
                    result.code
                )));
            }
        }

        let verified = self.inspect(ctx, Some(&cancel)).await?;
        let remaining: Vec<&SoftwareStatus> = verified
            .software
            .iter()
            .filter(|s| targets.contains(&s.id) && s.status != SoftwareState::Installed)
            .collect();
        if !remaining.is_empty() {
            for s in &remaining {
                match s.status {
                    SoftwareState::Missing => {
                        output(&format!(
                            "Verification failed for {}: `{}` was not found on login PATH (including ~/.local/bin) after installation.\n",
                            s.id.label(),
                            software_command(s.id)
                        ));
                    }
                    SoftwareState::Broken => {
                        let path = s.path.as_deref().unwrap_or(software_command(s.id));
                        let detail = s.detail.as_deref().unwrap_or("version check failed");
                        output(&format!(
                            "Verification failed for {} ({path}): {detail}\n",
                            s.id.label()
                        ));
                    }
                    SoftwareState::Installed => {}
                }
            }
            let names: Vec<&str> = remaining.iter().map(|s| s.id.label()).collect();
            return Err(ServerError::bad_gateway(format!(
                "Verification failed for {} after installation. Review the setup log.",
                names.join(", ")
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
