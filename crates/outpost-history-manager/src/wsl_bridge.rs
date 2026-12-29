//! WSL disk bridge (`outpost-history-manager wsl-bridge <scan|delete|preview>`).
//!
//! When running `outpost-history-manager.exe` on Windows alongside an enrolled WSL target like
//! `wsl:root@Ubuntu`, Windows's `\\wsl.localhost\Ubuntu` 9P share runs as WSL's default user
//! (e.g. a non-root user in `/etc/wsl.conf`), which receives `PermissionDenied` on `/root` (`0700`).
//!
//! Delegating WSL disk operations through `wsl.exe -d <distro> -u <user> -- <linux-binary> wsl-bridge ...`
//! solves both problems at once:
//! - Runs natively as `<user>` inside WSL (full access to `/root` without changing permissions).
//! - Scans ext4 natively (~5-10x faster than walking 1,300+ files over 9P UNC).
//! - Keeps `history.sqlite` access 100% native on Windows NTFS (same kernel as `outpost-server.exe`).

use crate::deleter::{delete_confined_file, delete_opencode_sessions, prune_empty_ancestors};
use crate::model::{HistoryItem, MessageSnippet, StoreRoot, WslBridgeRef};
use crate::scanner::{
    discover_local_roots, managed_owner_index_local, preview_disk_transcript, read_machine_state,
    scan_roots,
};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeScanRequest {
    pub state_dir: Option<String>,
    pub machine_id: String,
    pub machine_label: String,
    #[serde(default)]
    pub known_db_keys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeScanResponse {
    pub roots: Vec<StoreRoot>,
    pub items: Vec<HistoryItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeDeleteFile {
    pub home: String,
    pub path: String,
    pub is_fallback: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeDeleteOpencode {
    pub db_path: String,
    pub session_id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeDeleteRequest {
    pub state_dir: Option<String>,
    pub files: Vec<BridgeDeleteFile>,
    pub opencode_sessions: Vec<BridgeDeleteOpencode>,
    pub vacuum_opencode: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeDeleteResponse {
    pub deleted_files: usize,
    pub deleted_fallback_files: usize,
    pub pruned_empty_dirs: usize,
    pub disk_bytes_freed: u64,
    pub opencode_sessions_deleted: usize,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgePreviewRequest {
    pub tool: String,
    pub home: String,
    pub path: String,
    pub max_snippets: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgePreviewResponse {
    pub snippets: Vec<MessageSnippet>,
}

fn default_state_dir_for_guest(explicit: Option<&str>) -> PathBuf {
    if let Some(s) = explicit
        && !s.trim().is_empty()
    {
        return PathBuf::from(s);
    }
    if let Ok(d) = std::env::var("OUTPOST_STATE_DIRECTORY")
        && !d.trim().is_empty()
    {
        return PathBuf::from(d);
    }
    directories::BaseDirs::new()
        .map(|b| b.home_dir().join(".outpost"))
        .unwrap_or_else(|| PathBuf::from(".outpost"))
}

fn guest_env() -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    if env.get("HOME").is_none_or(|v| v.trim().is_empty())
        && let Some(base) = directories::BaseDirs::new()
    {
        env.insert(
            "HOME".to_owned(),
            base.home_dir().to_string_lossy().into_owned(),
        );
    }
    env
}

/// Guest-side scan executed inside WSL as `<user>`.
pub fn run_bridge_scan(req: BridgeScanRequest) -> BridgeScanResponse {
    let env = guest_env();
    let state_dir = default_state_dir_for_guest(req.state_dir.as_deref());
    let machine_state = read_machine_state(&state_dir, false);
    let local_roots = discover_local_roots(
        &machine_state,
        &env,
        Some(req.machine_id),
        Some(req.machine_label),
    );
    let owners = managed_owner_index_local(&machine_state, &env);
    let known: HashSet<String> = req.known_db_keys.into_iter().collect();
    let items = scan_roots(&local_roots, &owners, &known);
    let roots = local_roots.into_iter().map(|(r, _)| r).collect();
    BridgeScanResponse { roots, items }
}

/// Guest-side confined deletion executed inside WSL as `<user>`.
/// Independently re-discovers legitimate harness store roots so even direct bridge invocations
/// can never delete files outside a real harness store root.
pub fn run_bridge_delete(req: BridgeDeleteRequest) -> BridgeDeleteResponse {
    let env = guest_env();
    let state_dir = default_state_dir_for_guest(req.state_dir.as_deref());
    let machine_state = read_machine_state(&state_dir, false);
    let roots = discover_local_roots(&machine_state, &env, None, None);

    let mut allowed_homes: HashSet<PathBuf> = HashSet::new();
    for (root, _) in &roots {
        let p = PathBuf::from(&root.fs_home);
        if let Ok(canon) = fs::canonicalize(&p) {
            allowed_homes.insert(canon);
        }
        allowed_homes.insert(p);
    }

    let is_allowed_home = |home: &Path| -> bool {
        if allowed_homes.contains(home) {
            return true;
        }
        fs::canonicalize(home)
            .map(|c| allowed_homes.contains(&c))
            .unwrap_or(false)
    };

    let mut report = BridgeDeleteResponse::default();
    let mut deleted_paths: HashSet<String> = HashSet::new();
    let mut dirs_to_prune: Vec<(PathBuf, PathBuf)> = Vec::new();

    for f in req.files {
        if !deleted_paths.insert(f.path.clone()) {
            continue;
        }
        let home = PathBuf::from(&f.home);
        if !is_allowed_home(&home) {
            report.errors.push(format!(
                "{}: refusing delete outside discovered harness store roots",
                f.path
            ));
            continue;
        }
        let target = PathBuf::from(&f.path);
        match delete_confined_file(&home, &target) {
            Ok(bytes) => {
                if f.is_fallback {
                    report.deleted_fallback_files += 1;
                } else {
                    report.deleted_files += 1;
                    if let Some(parent) = target.parent() {
                        dirs_to_prune.push((home, parent.to_path_buf()));
                    }
                }
                report.disk_bytes_freed = report.disk_bytes_freed.saturating_add(bytes);
            }
            Err(err) => report.errors.push(format!("{}: {err}", f.path)),
        }
    }

    dirs_to_prune.sort_by_key(|a| std::cmp::Reverse(a.1.components().count()));
    let mut seen_dirs = HashSet::new();
    for (home, dir) in dirs_to_prune {
        if seen_dirs.insert(dir.clone()) {
            report.pruned_empty_dirs += prune_empty_ancestors(&home, &dir);
        }
    }

    let mut opencode_by_db: HashMap<String, Vec<String>> = HashMap::new();
    for oc in req.opencode_sessions {
        opencode_by_db
            .entry(oc.db_path)
            .or_default()
            .push(oc.session_id);
    }
    for (db_str, session_ids) in opencode_by_db {
        let db_path = Path::new(&db_str);
        if !is_allowed_home(db_path) {
            report.errors.push(format!(
                "OpenCode DB {db_str}: refusing delete outside discovered OpenCode roots"
            ));
            continue;
        }
        match delete_opencode_sessions(db_path, &session_ids, req.vacuum_opencode) {
            Ok((count, bytes_freed, warn)) => {
                report.opencode_sessions_deleted += count;
                report.disk_bytes_freed = report.disk_bytes_freed.saturating_add(bytes_freed);
                if let Some(w) = warn {
                    report.warnings.push(w);
                }
            }
            Err(err) => report
                .errors
                .push(format!("OpenCode DB {db_str}: {err}")),
        }
    }

    report
}

/// Guest-side disk preview executed inside WSL as `<user>`.
pub fn run_bridge_preview(req: BridgePreviewRequest) -> BridgePreviewResponse {
    let snippets = preview_disk_transcript(
        &req.tool,
        &req.home,
        &req.path,
        req.max_snippets.clamp(1, 30),
    );
    BridgePreviewResponse { snippets }
}

/// Entrypoint for `outpost-history-manager wsl-bridge <scan|delete|preview>`.
pub fn handle_cli_subcommand(action: &str) -> Result<()> {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .context("Failed to read wsl-bridge JSON request from stdin")?;
    let out = match action {
        "scan" => {
            let req: BridgeScanRequest = serde_json::from_str(&input)
                .context("Invalid wsl-bridge scan request JSON")?;
            serde_json::to_string(&run_bridge_scan(req))?
        }
        "delete" => {
            let req: BridgeDeleteRequest = serde_json::from_str(&input)
                .context("Invalid wsl-bridge delete request JSON")?;
            serde_json::to_string(&run_bridge_delete(req))?
        }
        "preview" => {
            let req: BridgePreviewRequest = serde_json::from_str(&input)
                .context("Invalid wsl-bridge preview request JSON")?;
            serde_json::to_string(&run_bridge_preview(req))?
        }
        other => bail!("Unknown wsl-bridge action: {other} (expected scan, delete, or preview)"),
    };
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(out.as_bytes())?;
    stdout.write_all(b"\n")?;
    stdout.flush()?;
    Ok(())
}

fn wsl_executable() -> PathBuf {
    if let Ok(sr) = std::env::var("SystemRoot").or_else(|_| std::env::var("SYSTEMROOT")) {
        let cand = PathBuf::from(sr).join("System32").join("wsl.exe");
        if cand.is_file() {
            return cand;
        }
    }
    PathBuf::from("wsl.exe")
}

fn make_wsl_cmd(distro: &str, user: &str) -> Command {
    let mut cmd = Command::new(wsl_executable());
    cmd.env("WSL_UTF8", "1");
    cmd.args(["-d", distro, "-u", user, "--exec"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Probe whether the Linux `outpost-history-manager` binary is installed inside WSL `<distro>` for `<user>`.
/// Calls `--exec <candidate> --version` directly (no shell, no quoting) so Windows `wsl.exe`
/// argument parsing can never mangle paths or quotes.
pub fn probe_wsl_helper(distro: &str, user: &str) -> Option<String> {
    let user_home = if user == "root" {
        "/root".to_owned()
    } else {
        format!("/home/{user}")
    };
    let candidates = [
        format!("{user_home}/.outpost/tools/outpost-history-manager"),
        "/usr/local/bin/outpost-history-manager".to_owned(),
    ];
    for cand in candidates {
        let mut cmd = make_wsl_cmd(distro, user);
        cmd.args([&cand, "--version"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Ok(output) = cmd.output()
            && output.status.success()
        {
            return Some(cand);
        }
    }
    None
}

fn invoke_wsl_bridge_json<Req: Serialize, Resp: for<'de> Deserialize<'de>>(
    bridge: &WslBridgeRef,
    action: &str,
    req: &Req,
) -> Result<Resp> {
    let mut cmd = make_wsl_cmd(&bridge.distro, &bridge.user);
    cmd.args([&bridge.helper_path, "wsl-bridge", action])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().with_context(|| {
        format!(
            "Failed to spawn wsl.exe bridge ({}@{}: {})",
            bridge.user, bridge.distro, bridge.helper_path
        )
    })?;

    let payload = serde_json::to_vec(req)?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(&payload)?;
    }

    let output = child.wait_with_output()?;
    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        bail!(
            "WSL bridge ({action}) exited with {}: {}",
            output.status,
            if err.is_empty() {
                "no error output".to_owned()
            } else {
                err
            }
        );
    }

    serde_json::from_slice(&output.stdout).with_context(|| {
        format!(
            "Failed to parse JSON response from WSL bridge ({action})"
        )
    })
}

/// Host-side scan via `wsl.exe -d <distro> -u <user> -- <helper> wsl-bridge scan`.
pub fn invoke_wsl_scan(
    bridge: &WslBridgeRef,
    machine_id: &str,
    machine_label: &str,
    known_db_keys: &HashSet<String>,
) -> Result<BridgeScanResponse> {
    let req = BridgeScanRequest {
        state_dir: None,
        machine_id: machine_id.to_owned(),
        machine_label: machine_label.to_owned(),
        known_db_keys: known_db_keys.iter().cloned().collect(),
    };
    let mut resp: BridgeScanResponse = invoke_wsl_bridge_json(bridge, "scan", &req)?;
    for item in &mut resp.items {
        item.wsl_bridge = Some(bridge.clone());
    }
    Ok(resp)
}

/// Host-side batch delete via `wsl.exe -d <distro> -u <user> -- <helper> wsl-bridge delete`.
pub fn invoke_wsl_delete(
    bridge: &WslBridgeRef,
    req: &BridgeDeleteRequest,
) -> Result<BridgeDeleteResponse> {
    invoke_wsl_bridge_json(bridge, "delete", req)
}

/// Host-side disk preview via `wsl.exe -d <distro> -u <user> -- <helper> wsl-bridge preview`.
pub fn invoke_wsl_preview(
    bridge: &WslBridgeRef,
    tool: &str,
    home: &str,
    path: &str,
    max_snippets: usize,
) -> Result<Vec<MessageSnippet>> {
    let req = BridgePreviewRequest {
        tool: tool.to_owned(),
        home: home.to_owned(),
        path: path.to_owned(),
        max_snippets,
    };
    let resp: BridgePreviewResponse = invoke_wsl_bridge_json(bridge, "preview", &req)?;
    Ok(resp.snippets)
}
