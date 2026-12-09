//! Pure-Rust WSL2 FIFO-backed windowless keepalive.
//!
//! Prevents `wslservice.exe` from auto-terminating a WSL2 distro ~8 seconds after the last
//! Windows terminal closes while an Outpost `node` or `connect` daemon runs inside it.
//! Uses a native Unix FIFO (`libc::mkfifo`) held open solely on its write end so even `SIGKILL`
//! immediately delivers EOF to Windows `wsl.exe`.

#[cfg(target_os = "linux")]
use crate::state::{ensure_private_dir, shell_quote};
use crate::state::StateDir;
#[cfg(target_os = "linux")]
use std::path::PathBuf;

pub struct WslKeepalive {
    #[cfg(target_os = "linux")]
    inner: Option<LinuxWslKeepalive>,
}

#[cfg(target_os = "linux")]
struct LinuxWslKeepalive {
    write_fd: libc::c_int,
    hold_dir: PathBuf,
    prev_env: Option<String>,
}

impl WslKeepalive {
    pub fn start(state: &StateDir, label: &str) -> Self {
        #[cfg(target_os = "linux")]
        {
            Self { inner: start_linux(state, label) }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (state, label);
            Self {}
        }
    }

    pub fn stop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            if let Some(inner) = self.inner.take() {
                drop(inner);
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for LinuxWslKeepalive {
    fn drop(&mut self) {
        if self.write_fd >= 0 {
            unsafe {
                libc::close(self.write_fd);
            }
            self.write_fd = -1;
        }
        match &self.prev_env {
            Some(v) => unsafe { std::env::set_var("OUTPOST_WSL_KEEPALIVE", v) },
            None => unsafe { std::env::remove_var("OUTPOST_WSL_KEEPALIVE") },
        }
        let _ = std::fs::remove_dir_all(&self.hold_dir);
    }
}

#[cfg(target_os = "linux")]
pub fn is_wsl() -> bool {
    if std::env::var_os("WSL_DISTRO_NAME").is_some() {
        return true;
    }
    if std::path::Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists()
        || std::path::Path::new("/proc/sys/fs/binfmt_misc/WSLInterop-late").exists()
    {
        return true;
    }
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.to_ascii_lowercase().contains("microsoft"))
        .unwrap_or(false)
}

#[cfg(target_os = "linux")]
fn is_wsl_interop_enabled() -> bool {
    for path in ["/proc/sys/fs/binfmt_misc/WSLInterop", "/proc/sys/fs/binfmt_misc/WSLInterop-late"] {
        if let Ok(content) = std::fs::read_to_string(path)
            && content.lines().any(|l| l.trim() == "enabled")
        {
            return true;
        }
    }
    false
}

#[cfg(target_os = "linux")]
fn find_interop_socket() -> Option<String> {
    use std::os::unix::fs::FileTypeExt;
    let mut candidates = Vec::new();
    if let Ok(env_sock) = std::env::var("WSL_INTEROP")
        && !env_sock.is_empty()
    {
        candidates.push(PathBuf::from(env_sock));
    }
    candidates.push(PathBuf::from("/run/WSL/1_interop"));
    for c in candidates {
        if std::fs::metadata(&c).map(|m| m.file_type().is_socket()).unwrap_or(false) {
            return Some(c.to_string_lossy().into_owned());
        }
    }
    let mut entries: Vec<_> = std::fs::read_dir("/run/WSL")
        .ok()?
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with("_interop"))
        .filter_map(|e| {
            let meta = e.metadata().ok()?;
            meta.file_type().is_socket().then(|| (e.path(), meta.modified().ok()))
        })
        .collect();
    entries.sort_by_key(|a| std::cmp::Reverse(a.1));
    entries.into_iter().next().map(|(p, _)| p.to_string_lossy().into_owned())
}

#[cfg(target_os = "linux")]
fn detect_distro() -> Option<String> {
    if let Ok(d) = std::env::var("WSL_DISTRO_NAME") {
        let trimmed = d.trim();
        if !trimmed.is_empty()
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b' ' | b'-'))
        {
            return Some(trimmed.to_owned());
        }
    }
    let out = std::process::Command::new("wslpath").args(["-w", "/"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let trimmed = text.trim();
    let rest = trimmed
        .strip_prefix("\\\\wsl.localhost\\")
        .or_else(|| trimmed.strip_prefix("\\\\wsl$\\"))?;
    let name = rest.split(['\\', '/']).next()?.trim();
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(target_os = "linux")]
fn start_linux(state: &StateDir, label: &str) -> Option<LinuxWslKeepalive> {
    use std::ffi::CString;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::process::CommandExt;

    if !is_wsl() {
        return None;
    }
    if std::env::var("OUTPOST_WSL_KEEPALIVE").as_deref() == Ok("1") {
        return None;
    }
    if !is_wsl_interop_enabled() {
        return None;
    }
    let interop = find_interop_socket()?;
    let distro = detect_distro()?;
    let wsl_exe = std::process::Command::new("wslpath")
        .args(["-u", r"C:\Windows\System32\wsl.exe"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .filter(|p| p.exists())
        .or_else(|| {
            let fb = PathBuf::from("/mnt/c/Windows/System32/wsl.exe");
            fb.exists().then_some(fb)
        })?;
    let c_drive = std::process::Command::new("wslpath")
        .args(["-u", r"C:\"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from("/mnt/c"));
    let username = std::env::var("USER").unwrap_or_else(|_| "root".into());

    let run_dir = state.path("run");
    ensure_private_dir(&run_dir).ok()?;
    let hold_dir = run_dir.join(format!("wsl-keepalive-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&hold_dir);
    ensure_private_dir(&hold_dir).ok()?;

    let fifo_path = hold_dir.join("hold.fifo");
    let script_path = hold_dir.join("hold.sh");
    let c_fifo = CString::new(fifo_path.as_os_str().as_encoded_bytes()).ok()?;
    if unsafe { libc::mkfifo(c_fifo.as_ptr(), 0o600) } != 0 {
        let _ = std::fs::remove_dir_all(&hold_dir);
        return None;
    }
    let script = format!("#!/bin/sh\nexec cat {}\n", shell_quote(&fifo_path.to_string_lossy()));
    if std::fs::write(&script_path, script).is_err() {
        let _ = std::fs::remove_dir_all(&hold_dir);
        return None;
    }
    let _ = std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o700));

    let read_fd = unsafe { libc::open(c_fifo.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK) };
    if read_fd < 0 {
        let _ = std::fs::remove_dir_all(&hold_dir);
        return None;
    }
    let write_fd = unsafe { libc::open(c_fifo.as_ptr(), libc::O_WRONLY | libc::O_NONBLOCK) };
    unsafe {
        libc::close(read_fd);
    }
    if write_fd < 0 {
        let _ = std::fs::remove_dir_all(&hold_dir);
        return None;
    }

    let mut cmd = std::process::Command::new(&wsl_exe);
    cmd.args([
        "-d",
        &distro,
        "-u",
        &username,
        "--exec",
        "/bin/sh",
        &script_path.to_string_lossy(),
    ])
    .current_dir(&c_drive)
    .env("WSL_INTEROP", &interop)
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    if cmd.spawn().is_err() {
        unsafe {
            libc::close(write_fd);
        }
        let _ = std::fs::remove_dir_all(&hold_dir);
        return None;
    }

    let prev_env = std::env::var("OUTPOST_WSL_KEEPALIVE").ok();
    unsafe {
        std::env::set_var("OUTPOST_WSL_KEEPALIVE", "1");
    }
    Some(LinuxWslKeepalive { write_fd, hold_dir, prev_env })
}
