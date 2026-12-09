//! Boot-start management for outbound enrolled machines:
//! - Linux: systemd user service (`outpost-machine.service` + `loginctl enable-linger`),
//!   falling back to the account's `crontab`.
//! - Windows: Startup folder shortcut (`Outpost Machine.lnk`).

use crate::error::{MachineError, MachineResult};
#[cfg(unix)]
use crate::state::shell_quote;
use crate::state::{ensure_private_dir, write_file_atomic, StateDir};
use std::path::PathBuf;
use std::process::{Command, Stdio};

#[cfg(unix)]
const SYSTEMD_UNIT: &str = "outpost-machine.service";
#[cfg(unix)]
const CRON_MARKER: &str = "# outpost-machine";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootStartKind {
    Systemd,
    Cron,
    WindowsLogon,
}

impl BootStartKind {
    pub fn status_description(self) -> &'static str {
        match self {
            Self::Systemd => "starts at boot as the systemd user service outpost-machine",
            Self::Cron => "starts at boot from the crontab",
            Self::WindowsLogon => "starts at Windows sign-in",
        }
    }
}

#[cfg(unix)]
fn unit_dir(state: &StateDir) -> PathBuf {
    let home = state.root().parent().map(PathBuf::from).unwrap_or_else(crate::state::home_dir);
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    xdg.join("systemd").join("user")
}

#[cfg(unix)]
fn unit_contents(state: &StateDir) -> String {
    let exe = shell_quote(&state.executable_path().to_string_lossy());
    format!(
        "[Unit]\nDescription=Outpost enrolled machine connection\nAfter=network-online.target\nWants=network-online.target\n[Service]\nExecStart={exe} connect\nRestart=on-failure\nRestartSec=5s\nKillMode=process\n[Install]\nWantedBy=default.target\n"
    )
}

#[cfg(unix)]
fn cron_line(state: &StateDir) -> String {
    let exe = shell_quote(&state.executable_path().to_string_lossy());
    let log = shell_quote(&state.path("logs/outbound.log").to_string_lossy());
    format!("* * * * * {exe} connect >>{log} 2>&1 {CRON_MARKER}")
}

#[cfg(unix)]
fn cmd_ok(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(unix)]
fn check_lingering() -> bool {
    if !cmd_ok("systemctl", &["--user", "show-environment"]) {
        return false;
    }
    let uid = unsafe { libc::geteuid() }.to_string();
    let is_yes = || {
        Command::new("loginctl")
            .args(["show-user", &uid, "--property=Linger", "--value"])
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes")
            .unwrap_or(false)
    };
    if is_yes() {
        return true;
    }
    let _ = cmd_ok("loginctl", &["enable-linger"]);
    is_yes()
}

#[cfg(unix)]
fn read_crontab() -> Option<Vec<String>> {
    let out = Command::new("crontab").arg("-l").output().ok()?;
    if out.status.success() {
        return Some(
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect(),
        );
    }
    let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
    if stderr.contains("no crontab") || stderr.contains("no such file") {
        Some(Vec::new())
    } else {
        None
    }
}

#[cfg(unix)]
fn write_crontab(lines: &[String]) -> MachineResult<()> {
    use std::io::Write;
    let mut child = Command::new("crontab")
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        let mut content = lines.join("\n");
        if !content.is_empty() {
            content.push('\n');
        }
        stdin.write_all(content.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let msg = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(MachineError::internal(if msg.is_empty() {
            "crontab failed.".into()
        } else {
            msg
        }));
    }
    Ok(())
}

fn start_connect_detached(state: &StateDir) -> MachineResult<()> {
    let log_path = state.path("logs/outbound.log");
    if let Some(parent) = log_path.parent() {
        ensure_private_dir(parent)?;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let out_file = opts.open(&log_path)?;
    let err_file = out_file.try_clone()?;

    let mut cmd = Command::new(state.executable_path());
    cmd.arg("connect")
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
    }
    let _ = cmd.spawn()?;
    Ok(())
}

pub fn install_boot_start(state: &StateDir) -> MachineResult<Option<BootStartKind>> {
    #[cfg(unix)]
    {
        remove_boot_start(state)?;
        if check_lingering() {
            let dir = unit_dir(state);
            ensure_private_dir(&dir)?;
            write_file_atomic(&dir.join(SYSTEMD_UNIT), unit_contents(state).as_bytes(), 0o600)?;
            for args in [
                &["--user", "daemon-reload"][..],
                &["--user", "enable", SYSTEMD_UNIT][..],
                &["--user", "restart", SYSTEMD_UNIT][..],
            ] {
                let status = Command::new("systemctl").args(args).status()?;
                if !status.success() {
                    return Err(MachineError::internal(format!(
                        "systemctl {} failed.",
                        args.join(" ")
                    )));
                }
            }
            return Ok(Some(BootStartKind::Systemd));
        }
        let cron_installed = if let Some(mut lines) = read_crontab() {
            lines.push(cron_line(state));
            write_crontab(&lines).is_ok()
        } else {
            false
        };
        start_connect_detached(state)?;
        Ok(cron_installed.then_some(BootStartKind::Cron))
    }
    #[cfg(windows)]
    {
        windows_startup_shortcut(state, WindowsShortcutAction::Install)?;
        start_connect_detached(state)?;
        Ok(Some(BootStartKind::WindowsLogon))
    }
}

pub fn current_boot_start(state: &StateDir) -> Option<BootStartKind> {
    #[cfg(unix)]
    {
        if unit_dir(state).join(SYSTEMD_UNIT).exists() {
            return Some(BootStartKind::Systemd);
        }
        if read_crontab().is_some_and(|lines| lines.iter().any(|l| l.ends_with(CRON_MARKER))) {
            return Some(BootStartKind::Cron);
        }
        None
    }
    #[cfg(windows)]
    {
        windows_startup_shortcut(state, WindowsShortcutAction::Status)
            .ok()
            .filter(|&present| present)
            .map(|_| BootStartKind::WindowsLogon)
    }
}

pub fn remove_boot_start(state: &StateDir) -> MachineResult<()> {
    #[cfg(unix)]
    {
        let dir = unit_dir(state);
        let path = dir.join(SYSTEMD_UNIT);
        if path.exists() {
            let _ = cmd_ok("systemctl", &["--user", "disable", SYSTEMD_UNIT]);
            let _ = std::fs::remove_file(dir.join("default.target.wants").join(SYSTEMD_UNIT));
            let _ = std::fs::remove_file(&path);
            let _ = cmd_ok("systemctl", &["--user", "daemon-reload"]);
        }
        if let Some(lines) = read_crontab()
            && lines.iter().any(|l| l.ends_with(CRON_MARKER))
        {
            let kept: Vec<String> =
                lines.into_iter().filter(|l| !l.ends_with(CRON_MARKER)).collect();
            write_crontab(&kept)?;
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        windows_startup_shortcut(state, WindowsShortcutAction::Remove)?;
        Ok(())
    }
}

#[cfg(windows)]
#[derive(Clone, Copy)]
enum WindowsShortcutAction {
    Install,
    Remove,
    Status,
}

#[cfg(windows)]
fn windows_startup_shortcut(state: &StateDir, action: WindowsShortcutAction) -> MachineResult<bool> {
    let appdata = std::env::var("APPDATA")
        .map_err(|_| MachineError::internal("APPDATA is not set."))?;
    let startup_dir = PathBuf::from(appdata)
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("Startup");
    let link_path = startup_dir.join("Outpost Machine.lnk");
    let exe = state.executable_path();
    let cmd_path = startup_dir.join("Outpost Machine.cmd");
    match action {
        WindowsShortcutAction::Status => Ok(link_path.exists() || cmd_path.exists()),
        WindowsShortcutAction::Remove => {
            let _ = std::fs::remove_file(&link_path);
            let _ = std::fs::remove_file(&cmd_path);
            Ok(false)
        }
        WindowsShortcutAction::Install => {
            std::fs::create_dir_all(&startup_dir)?;
            let script = format!("@echo off\r\nstart \"\" /B \"{}\" connect\r\n", exe.display());
            write_file_atomic(&cmd_path, script.as_bytes(), 0o600)?;
            Ok(true)
        }
    }
}
