//! Account-scoped machine enrollment, ownership verification, executable promotion, and unenroll/uninstall.
//!
//! Backed by `machine.sqlite:installation` and native OS `ProcessLock` guards (`ownership`,
//! `outbound`, `node-runtime`).

use crate::boot_start::{current_boot_start, remove_boot_start};
use crate::db::{InstallationMode, InstallationRecord, MachineDb};
use crate::drivers::driver_status;
use crate::error::{MachineError, MachineResult};
use crate::state::{now_iso, sha256_hex, sync_directory, write_if_changed, StateDir};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use outpost_protocol::validate::{is_hex_lower, is_uuid_lower, server_origin};
#[cfg(windows)]
use std::path::Path;
use std::time::Duration;
use uuid::Uuid;

pub fn valid_node_socket(socket: &str) -> bool {
    let Some(rest) = socket.strip_prefix("run/node-") else {
        return false;
    };
    let Some(hex) = rest.strip_suffix(".sock") else {
        return false;
    };
    is_hex_lower(hex, 32)
}

fn validate_record(rec: &InstallationRecord) -> MachineResult<()> {
    if !is_uuid_lower(&rec.generation) {
        return Err(MachineError::internal("Invalid machine installation record."));
    }
    match rec.mode {
        InstallationMode::Ssh => {
            if !rec.socket.as_deref().is_some_and(valid_node_socket) {
                return Err(MachineError::internal("Invalid machine installation record."));
            }
        }
        InstallationMode::Outbound => {
            let Some(tid) = rec.target_id.as_deref().filter(|s| is_uuid_lower(s)) else {
                return Err(MachineError::internal("Invalid machine installation record."));
            };
            let Some(origin) = rec.server_origin.as_deref() else {
                return Err(MachineError::internal("Invalid machine installation record."));
            };
            if server_origin(origin).ok().as_deref() != Some(origin) {
                return Err(MachineError::internal("Invalid machine installation record."));
            }
            if let Some(sock) = rec.socket.as_deref()
                && !valid_node_socket(sock)
            {
                return Err(MachineError::internal("Invalid machine installation record."));
            }
            let Some(cred) = rec.credential.as_deref() else {
                return Err(MachineError::internal("Invalid machine installation record."));
            };
            let Some(secret) = cred.strip_prefix(&format!("{tid}.")) else {
                return Err(MachineError::internal("Invalid machine installation record."));
            };
            if secret.len() != 43
                || !secret
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(MachineError::internal("Invalid machine installation record."));
            }
        }
    }
    Ok(())
}

/// Return the raw ownership record (including pending outbound enrollments with `socket == None`).
pub fn read_ownership(state: &StateDir) -> MachineResult<Option<InstallationRecord>> {
    if !state.db_path().exists() {
        return Ok(None);
    }
    let db = MachineDb::open(state)?;
    let Some(rec) = db.get_installation()? else {
        return Ok(None);
    };
    validate_record(&rec)?;
    Ok(Some(rec))
}

/// Return the active installation record (`None` if unenrolled or pending outbound confirmation).
pub fn read_installation(state: &StateDir) -> MachineResult<Option<InstallationRecord>> {
    let Some(rec) = read_ownership(state)? else {
        return Ok(None);
    };
    if rec.socket.is_none() {
        return Ok(None);
    }
    Ok(Some(rec))
}

/// Verify that `socket` matches the active installation record.
pub fn authorize_node(state: &StateDir, socket: &str) -> MachineResult<InstallationRecord> {
    let Some(current) = read_installation(state)? else {
        return Err(MachineError::conflict(
            "This node does not belong to the installed Outpost server.",
        ));
    };
    if current.socket.as_deref() == Some(socket) {
        Ok(current)
    } else {
        Err(MachineError::conflict(
            "This node does not belong to the installed Outpost server.",
        ))
    }
}

pub fn write_ownership(
    state: &StateDir,
    mode: InstallationMode,
    socket: Option<String>,
    server_origin_val: Option<String>,
    target_id: Option<String>,
    credential: Option<String>,
) -> MachineResult<InstallationRecord> {
    let rec = InstallationRecord {
        mode,
        generation: Uuid::new_v4().to_string(),
        socket,
        server_origin: server_origin_val,
        target_id,
        credential,
        installed_at: now_iso(),
    };
    validate_record(&rec)?;
    let mut db = MachineDb::open(state)?;
    db.set_installation(&rec)?;
    Ok(rec)
}

/// Promote a staged verified executable from `~/.outpost/bin/.setup.<id>/machine[.exe]`
/// to `~/.outpost/bin/outpost-terminal[.exe]` (using rename-aside on Windows for running upgrades).
pub fn install_staged_executable(state: &StateDir) -> MachineResult<()> {
    let dest = state.executable_path();
    let bin_dir = dest
        .parent()
        .ok_or_else(|| MachineError::internal("Invalid executable path."))?;
    let bin_canon = std::fs::canonicalize(bin_dir)?;
    let src_exe = std::env::current_exe()?;
    let src_canon = std::fs::canonicalize(&src_exe)?;
    let rel = src_canon.strip_prefix(&bin_canon).map_err(|_| {
        MachineError::bad_request(
            "Run the machine setup command to install the verified executable.",
        )
    })?;
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    let valid_staged = rel_str.starts_with(".setup.")
        && (rel_str.ends_with("/machine") || rel_str.ends_with("/machine.exe"))
        && rel_str.matches('/').count() == 1;
    if !valid_staged {
        return Err(MachineError::bad_request(
            "Run the machine setup command to install the verified executable.",
        ));
    }
    sync_directory(&src_canon);

    #[cfg(windows)]
    {
        if dest.exists() {
            let src_hash = sha256_hex(&std::fs::read(&src_canon)?);
            let dst_hash = sha256_hex(&std::fs::read(&dest)?);
            if src_hash != dst_hash {
                // Windows permits renaming a running executable aside before promoting the new binary.
                let retired = bin_dir.join(format!(".old.{}.exe", Uuid::new_v4()));
                std::fs::rename(&dest, &retired)?;
                let staging = bin_dir.join(format!(".{}.exe", Uuid::new_v4()));
                std::fs::copy(&src_canon, &staging)?;
                if let Err(err) = std::fs::rename(&staging, &dest) {
                    let _ = std::fs::remove_file(&staging);
                    let _ = std::fs::rename(&retired, &dest);
                    return Err(err.into());
                }
                let _ = std::fs::remove_file(&retired);
            }
        } else {
            let staging = bin_dir.join(format!(".{}.exe", Uuid::new_v4()));
            std::fs::copy(&src_canon, &staging)?;
            if let Err(err) = std::fs::rename(&staging, &dest) {
                let _ = std::fs::remove_file(&staging);
                return Err(err.into());
            }
        }
    }
    #[cfg(unix)]
    {
        let _ = sha256_hex;
        std::fs::rename(&src_canon, &dest)?;
    }

    sync_directory(bin_dir);
    install_helper_scripts(state)?;
    #[cfg(unix)]
    install_cli_symlink(state);
    Ok(())
}

/// Write helper wrappers (`outpost`, `outpost-browser`, `ssh-shell`) into `~/.outpost/bin/`.
pub fn install_helper_scripts(state: &StateDir) -> MachineResult<()> {
    let exe = state.executable_path();
    #[cfg(windows)]
    {
        let exe_name = exe
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "outpost-terminal.exe".into());
        for (name, extra) in [
            ("outpost.cmd", ""),
            ("outpost-browser.cmd", "open "),
        ] {
            let content = format!("@echo off\r\n\"%~dp0{exe_name}\" {extra}%*\r\n");
            write_if_changed(&state.path("bin").join(name), content.as_bytes(), 0o600)?;
        }
    }
    #[cfg(unix)]
    {
        let quoted = crate::state::shell_quote(&exe.to_string_lossy());
        for (name, script) in [
            ("outpost", format!("#!/bin/sh\nexec {quoted} \"$@\"\n")),
            ("outpost-browser", format!("#!/bin/sh\nexec {quoted} open \"$@\"\n")),
            ("ssh-shell", format!("#!/bin/sh\nexec {quoted} ssh-shell \"$@\"\n")),
        ] {
            write_if_changed(&state.path("bin").join(name), script.as_bytes(), 0o700)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
pub fn install_cli_symlink(state: &StateDir) {
    let local_bin = crate::state::home_dir().join(".local").join("bin");
    let link = local_bin.join("outpost");
    let target = state.executable_path();
    if std::fs::create_dir_all(&local_bin).is_err() {
        return;
    }
    if let Ok(meta) = std::fs::symlink_metadata(&link) {
        if meta.file_type().is_symlink() {
            let _ = std::fs::remove_file(&link);
        } else {
            return;
        }
    }
    let _ = std::os::unix::fs::symlink(&target, &link);
}

#[cfg(unix)]
pub fn remove_cli_symlink(state: &StateDir) {
    let link = crate::state::home_dir().join(".local").join("bin").join("outpost");
    if let Ok(target) = std::fs::read_link(&link)
        && target == state.executable_path()
    {
        let _ = std::fs::remove_file(&link);
    }
}

async fn require_unenrolled(state: &StateDir, current: Option<&InstallationRecord>) -> MachineResult<()> {
    if current.is_some() {
        return Err(MachineError::conflict(
            "This account is already enrolled. Run outpost-terminal unenroll before enrolling it elsewhere.",
        ));
    }
    let _outbound = state.lock("outbound", Duration::from_millis(300)).await?;
    let _node = state.lock("node-runtime", Duration::from_millis(300)).await?;
    Ok(())
}

pub async fn enroll_ssh(state: &StateDir, socket: &str, install: bool) -> MachineResult<()> {
    if !valid_node_socket(socket) {
        return Err(MachineError::bad_request("Invalid SSH enrollment identity."));
    }
    let _guard = state.lock("ownership", Duration::from_secs(15)).await?;
    let current = read_ownership(state)?;
    let same = current
        .as_ref()
        .is_some_and(|c| c.mode == InstallationMode::Ssh && c.socket.as_deref() == Some(socket));
    if !same {
        require_unenrolled(state, current.as_ref()).await?;
    }
    if install {
        install_staged_executable(state)?;
    }
    if !same {
        write_ownership(state, InstallationMode::Ssh, Some(socket.to_owned()), None, None, None)?;
    }
    Ok(())
}

/// Reserve an outbound credential under the ownership lock before contacting the Outpost server.
/// Returns `Ok(Some(pending))` when confirmation with the server is still needed, or `Ok(None)`
/// when already confirmed for the exact same `(origin, target_id)`.
pub async fn reserve_outbound(
    state: &StateDir,
    origin: &str,
    target_id: &str,
    install: bool,
) -> MachineResult<Option<InstallationRecord>> {
    if !is_uuid_lower(target_id) {
        return Err(MachineError::bad_request("Invalid Outpost machine ID."));
    }
    let current = read_ownership(state)?;
    let same = current.as_ref().is_some_and(|c| {
        c.mode == InstallationMode::Outbound
            && c.server_origin.as_deref() == Some(origin)
            && c.target_id.as_deref() == Some(target_id)
    });
    if !same {
        require_unenrolled(state, current.as_ref()).await?;
    }
    if install {
        install_staged_executable(state)?;
    }
    if let Some(cur) = current
        && same
    {
        if cur.socket.is_none() {
            return Ok(Some(cur));
        }
        if install && cfg!(windows) {
            // Bump generation so any previous outbound/node exits before starting the updated binary.
            write_ownership(
                state,
                InstallationMode::Outbound,
                cur.socket,
                cur.server_origin,
                cur.target_id,
                cur.credential,
            )?;
            let _ = state.lock("outbound", Duration::from_secs(10)).await?;
            let _ = state.lock("node-runtime", Duration::from_secs(10)).await?;
        }
        return Ok(None);
    }
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).expect("OS CSPRNG");
    let credential = format!("{target_id}.{}", URL_SAFE_NO_PAD.encode(raw));
    let pending = write_ownership(
        state,
        InstallationMode::Outbound,
        None,
        Some(origin.to_owned()),
        Some(target_id.to_owned()),
        Some(credential),
    )?;
    Ok(Some(pending))
}

async fn revoke_outbound(rec: &InstallationRecord) {
    let (Some(origin), Some(cred)) = (rec.server_origin.as_deref(), rec.credential.as_deref()) else {
        return;
    };
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build();
    let Ok(client) = client else {
        return;
    };
    let res = client
        .post(format!("{origin}/api/machine/revoke"))
        .header("authorization", format!("Bearer {cred}"))
        .header("x-outpost-request", "1")
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() || r.status().as_u16() == 401 => {}
        _ => {
            eprintln!(
                "Could not confirm credential revocation. Remove this machine from its workspace to revoke it there."
            );
        }
    }
}

pub async fn unenroll(state: &StateDir, remove_executable: bool) -> MachineResult<()> {
    if !remove_executable && !state.db_path().exists() {
        println!("Machine is not enrolled.");
        return Ok(());
    }
    let _guard = state.lock("ownership", Duration::from_secs(15)).await?;
    let previous = read_ownership(state)?;

    let removable_exe = if remove_executable {
        let exe = state.executable_path();
        let cur_exe = std::env::current_exe().ok().and_then(|p| std::fs::canonicalize(p).ok());
        let inst_exe = std::fs::canonicalize(&exe).ok();
        if !exe.is_file() || cur_exe != inst_exe {
            return Err(MachineError::bad_request(
                "Run uninstall from the installed ~/.outpost/bin/outpost-terminal. For a separately packaged executable, unenroll it and remove it with its installer.",
            ));
        }
        if state.db_path().exists() {
            let db = MachineDb::open(state)?;
            for sess in db.list_sessions()? {
                let d = driver_status(state, &sess.id).await?;
                if d.terminal.is_some() || d.chat.is_some() {
                    return Err(MachineError::conflict(
                        "Stop running Outpost sessions before uninstalling. The executable and session files have been kept.",
                    ));
                }
            }
        }
        Some(exe)
    } else {
        None
    };

    if let Some(ref prev) = previous {
        if prev.mode == InstallationMode::Outbound && prev.socket.is_some() {
            remove_boot_start(state).map_err(|e| {
                MachineError::internal(format!(
                    "Could not remove the outbound connection from this account's boot start: {e}"
                ))
            })?;
        }
        if prev.mode == InstallationMode::Outbound {
            revoke_outbound(prev).await;
        }
    }

    if state.db_path().exists() {
        let mut db = MachineDb::open(state)?;
        db.clear_installation()?;
    }

    let _outbound = state.lock("outbound", Duration::from_secs(10)).await?;
    let _node = state.lock("node-runtime", Duration::from_secs(10)).await?;

    if let Some(sock) = previous.as_ref().and_then(|p| p.socket.as_deref()) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt;
            let p = state.path(sock);
            if std::fs::symlink_metadata(&p)
                .map(|m| m.file_type().is_socket())
                .unwrap_or(false)
            {
                let _ = std::fs::remove_file(&p);
            }
        }
        #[cfg(windows)]
        {
            let _ = sock;
        }
    }

    if let Some(exe) = removable_exe {
        #[cfg(unix)]
        {
            let _ = std::fs::remove_file(&exe);
            remove_cli_symlink(state);
        }
        #[cfg(windows)]
        {
            let parent = exe.parent().unwrap_or_else(|| Path::new("."));
            let retired = parent.join(format!(".uninstall.{}.exe", Uuid::new_v4()));
            let _ = std::fs::rename(&exe, &retired);
            let _ = std::process::Command::new("cmd.exe")
                .args(["/C", &format!("ping -n 3 127.0.0.1 >nul & del /F /Q \"{}\"", retired.display())])
                .spawn();
        }
        println!("Removed the installed Outpost machine service executable.");
    }
    println!("Machine disconnected. Remove its entry from the old workspace. Session data is kept.");
    Ok(())
}

pub fn format_status(state: &StateDir) -> MachineResult<String> {
    let Some(owner) = read_ownership(state)? else {
        return Ok("Not enrolled".into());
    };
    match owner.mode {
        InstallationMode::Ssh => Ok(format!(
            "SSH · {}",
            owner.socket.as_deref().unwrap_or("")
        )),
        InstallationMode::Outbound => {
            let origin = owner.server_origin.as_deref().unwrap_or("");
            let tid = owner.target_id.as_deref().unwrap_or("");
            let target = format!("Outbound · {origin} · {tid}");
            if owner.socket.is_none() {
                return Ok(format!(
                    "{target} · Enrollment pending. Retry the enrollment command."
                ));
            }
            let boot = current_boot_start(state)
                .map(|k| k.status_description())
                .unwrap_or("does not start at boot");
            Ok(format!("{target} · {boot}"))
        }
    }
}

/// Spawn a background watcher polling `machine.sqlite:installation.generation` every 250 ms.
/// Notifies `tx` if ownership is removed, replaced, or unreadable (fail-closed).
pub fn spawn_installation_watcher(
    state: StateDir,
    expected_generation: String,
) -> tokio::sync::oneshot::Receiver<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        loop {
            interval.tick().await;
            let same = read_installation(&state)
                .ok()
                .flatten()
                .is_some_and(|rec| rec.generation == expected_generation);
            if !same {
                let _ = tx.send(());
                return;
            }
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ssh_enrollment_authorization_and_unenroll_work() {
        let tmp = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(tmp.path());
        let sock = format!("run/node-{}.sock", "a".repeat(32));
        assert!(read_installation(&state).unwrap().is_none());

        enroll_ssh(&state, &sock, false).await.unwrap();
        let auth = authorize_node(&state, &sock).unwrap();
        assert_eq!(auth.mode, InstallationMode::Ssh);
        assert!(authorize_node(&state, &format!("run/node-{}.sock", "b".repeat(32))).is_err());

        // Re-enrolling same socket is idempotent; different socket is rejected while enrolled.
        enroll_ssh(&state, &sock, false).await.unwrap();
        assert!(enroll_ssh(&state, &format!("run/node-{}.sock", "b".repeat(32)), false).await.is_err());

        unenroll(&state, false).await.unwrap();
        assert!(read_installation(&state).unwrap().is_none());
    }
}
