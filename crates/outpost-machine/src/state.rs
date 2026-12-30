//! State directory (`~/.outpost`), owner-only permissions/ACL, atomic file writes,
//! native OS `File::lock()` process locks, bindings, and shell helpers.

use crate::error::{MachineError, MachineResult};
use outpost_protocol::harness::DriverKind;
use outpost_protocol::validate::is_uuid_lower;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use uuid::Uuid;

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

/// Current UTC timestamp as ISO-8601 (`YYYY-MM-DDTHH:MM:SS.sssZ`).
pub fn now_iso() -> String {
    jiff::Timestamp::now().to_string()
}

/// Unified executable filename on the current OS (`outpost-terminal` / `outpost-terminal.exe`).
pub fn machine_executable_filename() -> &'static str {
    if cfg!(windows) { "outpost-terminal.exe" } else { "outpost-terminal" }
}

/// Home directory of the current user.
pub fn home_dir() -> PathBuf {
    directories::UserDirs::new()
        .map(|d| d.home_dir().to_path_buf())
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Expand leading `~` or `~/` to the current user's home directory.
pub fn expand_home_path(path: &str) -> PathBuf {
    if path == "~" {
        return home_dir();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    if cfg!(windows)
        && let Some(rest) = path.strip_prefix("~\\")
    {
        return home_dir().join(rest);
    }
    PathBuf::from(path)
}

/// Outpost's per-account state directory (`~/.outpost` by default).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateDir {
    root: PathBuf,
}

impl StateDir {
    pub fn default_user() -> Self {
        Self { root: home_dir().join(".outpost") }
    }

    pub fn from_path(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.root.join(rel)
    }

    pub fn db_path(&self) -> PathBuf {
        self.root.join("machine.sqlite")
    }

    /// Canonical installed path (`~/.outpost/bin/outpost-terminal[.exe]`, or `OUTPOST_MACHINE_EXECUTABLE`).
    pub fn installed_executable_path(&self) -> PathBuf {
        if let Ok(override_exe) = std::env::var("OUTPOST_MACHINE_EXECUTABLE")
            && !override_exe.is_empty()
        {
            return PathBuf::from(override_exe);
        }
        self.root.join("bin").join(machine_executable_filename())
    }

    /// Executable path used to spawn sibling subcommands (`serve`, `chat-serve`, `mcp`, `hook`, `connect`, `agent`).
    /// Prefers `OUTPOST_MACHINE_EXECUTABLE` or the installed `~/.outpost/bin/outpost-terminal[.exe]`,
    /// falling back to the currently running executable when running from a packaged or dev binary.
    pub fn executable_path(&self) -> PathBuf {
        let installed = self.installed_executable_path();
        if installed.is_file() {
            return installed;
        }
        if let Ok(cur) = std::env::current_exe()
            && cur.is_file()
        {
            return cur;
        }
        installed
    }

    pub fn terminal_socket_rel(session_id: &str) -> String {
        format!("terminals/{session_id}.sock")
    }

    pub fn chat_socket_rel(session_id: &str) -> String {
        format!("chats/{session_id}.sock")
    }

    /// Create the state directory with owner-only permissions (`0700` on Unix) and verify ownership.
    pub fn ensure_private(&self) -> MachineResult<()> {
        ensure_private_dir(&self.root)?;
        verify_owner_only(&self.root)
    }

    /// Create and chdir into the state directory so Unix domain sockets can use short relative paths.
    pub fn enter(&self) -> MachineResult<()> {
        self.ensure_private()?;
        std::env::set_current_dir(&self.root)?;
        Ok(())
    }

    /// Resolve a socket path under this state directory. On Unix, uses a path relative to cwd
    /// if the absolute path exceeds 100 bytes (below `sun_path` 104/108 limits).
    #[cfg(unix)]
    pub fn unix_socket_address(&self, rel: &str) -> MachineResult<PathBuf> {
        let abs = self.root.join(rel);
        if abs.as_os_str().as_encoded_bytes().len() <= 100 {
            return Ok(abs);
        }
        if let Ok(cwd) = std::env::current_dir()
            && let Ok(near) = abs.strip_prefix(&cwd)
            && near.as_os_str().as_encoded_bytes().len() <= 100
        {
            return Ok(near.to_path_buf());
        }
        Err(MachineError::internal(format!(
            "The Outpost state directory's path is too long for its sockets: {}",
            abs.display()
        )))
    }

    /// Stable owner-scoped Windows named pipe path for `rel` inside this state directory.
    #[cfg(windows)]
    pub fn windows_pipe_name(&self, rel: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(self.root.to_string_lossy().to_ascii_lowercase().as_bytes());
        hasher.update(b"\0");
        hasher.update(rel.as_bytes());
        let hex = hex_encode(&hasher.finalize()[..16]);
        format!(r"\\.\pipe\outpost-{hex}")
    }

    /// Acquire a cross-process exclusive OS lock (`File::try_lock`) on `<state>/run/<name>.lock`.
    pub async fn lock(&self, name: &str, timeout: Duration) -> Result<ProcessLock, LockError> {
        ProcessLock::acquire(&self.root.join("run"), name, timeout).await
    }

    /// Synchronous blocking lock acquisition for short critical sections.
    pub fn lock_blocking(&self, name: &str, timeout: Duration) -> Result<ProcessLock, LockError> {
        ProcessLock::acquire_blocking(&self.root.join("run"), name, timeout)
    }
}

/// Set process umask to `0o077` on Unix so every created file/socket is owner-only.
pub fn restrict_umask() {
    #[cfg(unix)]
    unsafe {
        libc::umask(0o077);
    }
}

/// Create `dir` (and parents) with mode `0700` on Unix.
pub fn ensure_private_dir(dir: &Path) -> MachineResult<()> {
    #[cfg(unix)]
    {
        if !dir.exists() {
            fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        let meta = fs::symlink_metadata(dir)?;
        if !meta.is_dir() {
            return Err(MachineError::internal(format!(
                "{} is not a directory.",
                dir.display()
            )));
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        fs::create_dir_all(dir)?;
        Ok(())
    }
}

/// Verify `dir` is a real directory owned exclusively by the current account.
pub fn verify_owner_only(dir: &Path) -> MachineResult<()> {
    #[cfg(unix)]
    {
        let meta = fs::symlink_metadata(dir)?;
        let uid = unsafe { libc::geteuid() };
        if !meta.is_dir() || meta.uid() != uid || (meta.mode() & 0o077) != 0 {
            return Err(MachineError::internal(format!(
                "{} belongs to another account or others can read it. Make it private to this account (mode 700).",
                dir.display()
            )));
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        check_windows_owner_only(dir)
    }
}

#[cfg(windows)]
fn check_windows_owner_only(dir: &Path) -> MachineResult<()> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HLOCAL};
    use windows_sys::Win32::Security::Authorization::{
        GetNamedSecurityInfoW, SE_FILE_OBJECT,
    };
    use windows_sys::Win32::Security::{
        EqualSid, GetTokenInformation, TokenOwner, TokenUser, DACL_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, TOKEN_OWNER, TOKEN_QUERY,
        TOKEN_USER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let meta = fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(MachineError::internal("Invalid Outpost state directory."));
    }
    let wide: Vec<u16> = OsStr::new(dir).encode_wide().chain(Some(0)).collect();
    unsafe {
        let mut owner_sid: PSID = ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        let rc = GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner_sid,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut sd,
        );
        if rc != ERROR_SUCCESS {
            return Err(MachineError::internal(format!(
                "Could not inspect permissions on {}.",
                dir.display()
            )));
        }
        let mut token = ptr::null_mut();
        let ok_tok = OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token);
        let mut owned = false;
        if ok_tok != 0 {
            let mut needed = 0u32;
            GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut needed);
            if needed > 0 {
                let mut buf = vec![0u8; needed as usize];
                if GetTokenInformation(
                    token,
                    TokenUser,
                    buf.as_mut_ptr().cast(),
                    needed,
                    &mut needed,
                ) != 0
                {
                    let user = &*(buf.as_ptr().cast::<TOKEN_USER>());
                    owned = EqualSid(owner_sid, user.User.Sid) != 0;
                }
            }
            if !owned {
                // Elevated Windows sessions (e.g. OpenSSH admin logins) assign TokenOwner
                // (typically BUILTIN\Administrators) as the default owner of newly created dirs.
                let mut owner_needed = 0u32;
                GetTokenInformation(token, TokenOwner, ptr::null_mut(), 0, &mut owner_needed);
                if owner_needed > 0 {
                    let mut buf = vec![0u8; owner_needed as usize];
                    if GetTokenInformation(
                        token,
                        TokenOwner,
                        buf.as_mut_ptr().cast(),
                        owner_needed,
                        &mut owner_needed,
                    ) != 0
                    {
                        let tok_owner = &*(buf.as_ptr().cast::<TOKEN_OWNER>());
                        owned = EqualSid(owner_sid, tok_owner.Owner) != 0;
                    }
                }
            }
            windows_sys::Win32::Foundation::CloseHandle(token);
        }
        if !sd.is_null() {
            LocalFree(sd as HLOCAL);
        }
        if !owned {
            return Err(MachineError::internal(format!(
                "{} is not owned by the current Windows user.",
                dir.display()
            )));
        }
    }
    Ok(())
}

/// Flush a directory descriptor to durable storage (no-op on Windows).
pub fn sync_directory(dir: &Path) {
    #[cfg(unix)]
    {
        if let Ok(file) = File::open(dir) {
            let _ = file.sync_all();
        }
    }
    #[cfg(windows)]
    {
        let _ = dir;
    }
}

/// Atomically replace `path` with `data` using a sibling temp file, fsync, and rename.
pub fn write_file_atomic(path: &Path, data: &[u8], _mode: u32) -> MachineResult<()> {
    let parent = path
        .parent()
        .ok_or_else(|| MachineError::internal("Cannot write file without parent directory."))?;
    ensure_private_dir(parent)?;
    let tmp = parent.join(format!(".{}.tmp", Uuid::new_v4()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(_mode);
    let write_res = (|| -> std::io::Result<()> {
        let mut file = opts.open(&tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        sync_directory(parent);
        Ok(())
    })();
    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res?;
    Ok(())
}

/// Write `path` only if its content differs from `data`.
pub fn write_if_changed(path: &Path, data: &[u8], mode: u32) -> MachineResult<()> {
    if let Ok(existing) = fs::read(path)
        && existing == data
    {
        #[cfg(unix)]
        {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(mode));
        }
        return Ok(());
    }
    write_file_atomic(path, data, mode)
}

#[derive(Debug)]
pub enum LockError {
    Busy,
    Io(std::io::Error),
}

impl std::fmt::Display for LockError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy => f.write_str("Outpost is busy on this machine. Try again shortly."),
            Self::Io(err) => write!(f, "Could not acquire lock: {err}"),
        }
    }
}

impl std::error::Error for LockError {}

impl From<LockError> for MachineError {
    fn from(err: LockError) -> Self {
        match err {
            LockError::Busy => MachineError::conflict(err.to_string()),
            LockError::Io(e) => MachineError::internal(e.to_string()),
        }
    }
}

/// Native OS cross-process exclusive file lock (`flock` on Unix, `LockFileEx` on Windows).
/// Holding this guard keeps the lock; dropping it releases it automatically (including on crash).
pub struct ProcessLock {
    _file: File,
}

impl ProcessLock {
    fn open_lock_file(dir: &Path, name: &str) -> Result<File, LockError> {
        ensure_private_dir(dir).map_err(|e| LockError::Io(std::io::Error::other(e.message)))?;
        let path = dir.join(format!("{name}.lock"));
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true);
        #[cfg(unix)]
        opts.mode(0o600);
        let file = opts.open(&path).map_err(LockError::Io)?;
        #[cfg(unix)]
        {
            let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
        }
        Ok(file)
    }

    pub fn acquire_blocking(dir: &Path, name: &str, timeout: Duration) -> Result<Self, LockError> {
        let file = Self::open_lock_file(dir, name)?;
        let deadline = Instant::now() + timeout;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(std::fs::TryLockError::WouldBlock) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(LockError::Busy);
                    }
                    std::thread::sleep((deadline - now).min(Duration::from_millis(10)));
                }
                Err(std::fs::TryLockError::Error(err)) => return Err(LockError::Io(err)),
            }
        }
    }

    pub async fn acquire(dir: &Path, name: &str, timeout: Duration) -> Result<Self, LockError> {
        let file = Self::open_lock_file(dir, name)?;
        let deadline = Instant::now() + timeout;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(std::fs::TryLockError::WouldBlock) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return Err(LockError::Busy);
                    }
                    tokio::time::sleep((deadline - now).min(Duration::from_millis(10))).await;
                }
                Err(std::fs::TryLockError::Error(err)) => return Err(LockError::Io(err)),
            }
        }
    }
}

/// Environment binding passed to Outpost session helper commands (`mcp`, `hook`, `publish`, `open`, `signal`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Binding {
    Session { session_id: String, driver: DriverKind, state_dir: StateDir },
    SshStandalone { state_dir: StateDir },
}

impl Binding {
    pub fn state_dir(&self) -> &StateDir {
        match self {
            Self::Session { state_dir, .. } | Self::SshStandalone { state_dir } => state_dir,
        }
    }

    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::Session { session_id, .. } => Some(session_id.as_str()),
            Self::SshStandalone { .. } => None,
        }
    }
}

pub fn read_session_binding() -> MachineResult<Option<Binding>> {
    let session = std::env::var("OUTPOST_SESSION_ID").ok();
    let driver = std::env::var("OUTPOST_DRIVER").ok();
    let dir = std::env::var("OUTPOST_STATE_DIRECTORY").ok();
    if session.is_none() && driver.is_none() && dir.is_none() {
        return Ok(None);
    }
    let session_id = session.filter(|s| is_uuid_lower(s)).ok_or_else(|| {
        MachineError::bad_request("Run this command inside an Outpost session.")
    })?;
    let driver = match driver.as_deref() {
        Some("terminal") => DriverKind::Terminal,
        Some("chat") => DriverKind::Chat,
        _ => return Err(MachineError::bad_request("Run this command inside an Outpost session.")),
    };
    let dir_path = dir.map(PathBuf::from).filter(|p| p.is_absolute()).ok_or_else(|| {
        MachineError::bad_request("Run this command inside an Outpost session.")
    })?;
    Ok(Some(Binding::Session { session_id, driver, state_dir: StateDir::from_path(dir_path) }))
}

pub fn read_mcp_binding() -> MachineResult<Option<Binding>> {
    let session = std::env::var("OUTPOST_SESSION_ID").ok();
    let driver = std::env::var("OUTPOST_DRIVER").ok();
    let dir = std::env::var("OUTPOST_STATE_DIRECTORY").ok();
    if driver.as_deref() == Some("ssh")
        && session.is_none()
        && let Some(dir_str) = dir
    {
        let p = PathBuf::from(dir_str);
        if p.is_absolute() {
            return Ok(Some(Binding::SshStandalone { state_dir: StateDir::from_path(p) }));
        }
    }
    read_session_binding()
}

/// POSIX single-quote escaping for shell commands.
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn shell_join(args: &[impl AsRef<str>]) -> String {
    args.iter().map(|a| shell_quote(a.as_ref())).collect::<Vec<_>>().join(" ")
}

/// Locate an executable on `path_env` (falling back to current `PATH`).
pub fn which(command: &str, path_env: Option<&str>) -> Option<PathBuf> {
    if command.is_empty() {
        return None;
    }
    let cmd_path = Path::new(command);
    if cmd_path.components().count() > 1 {
        return is_executable_file(cmd_path).then(|| cmd_path.to_path_buf());
    }
    let env_owned;
    let raw_path = match path_env {
        Some(p) => p,
        None => {
            env_owned = std::env::var("PATH").unwrap_or_default();
            &env_owned
        }
    };
    #[allow(unused_mut)]
    let mut dirs: Vec<PathBuf> = std::env::split_paths(raw_path).collect();
    #[cfg(windows)]
    {
        let extra = [
            StateDir::default_user().path("bin"),
            home_dir().join(".local").join("bin"),
        ];
        for dir in extra {
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    let extensions: &[&str] = if cfg!(windows) && cmd_path.extension().is_none() {
        &[".exe", ".com", ".cmd", ".bat", ".ps1"]
    } else {
        &[""]
    };
    for dir in dirs {
        if dir.as_os_str().is_empty() {
            continue;
        }
        for ext in extensions {
            let candidate = dir.join(format!("{command}{ext}"));
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        true
    }
}

/// Split a Windows CLI argument string into an argv vector without invoking PowerShell.
///
/// Uses Win32 `CommandLineToArgvW` backslash/double-quote rules (so unquoted and
/// double-quoted Windows paths like `C:\Users\me\dev` and `"C:\My Dir"` keep literal
/// backslashes) plus single-quoted literal strings (`'...'`, with `''` escaping a literal
/// `'`, so JSON flags like `--settings '{"a":1}'` work verbatim).
pub fn split_windows_args(args: &str) -> Result<Vec<String>, String> {
    if args.contains('\0') {
        return Err("Session arguments cannot contain NUL characters.".into());
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_token = false;
    let mut chars = args.chars().peekable();

    while let Some(c) = chars.next() {
        if c.is_ascii_whitespace() {
            if in_token {
                out.push(std::mem::take(&mut cur));
                in_token = false;
            }
            continue;
        }
        in_token = true;
        match c {
            '\'' => loop {
                match chars.next() {
                    Some('\'') => {
                        if chars.peek() == Some(&'\'') {
                            chars.next();
                            cur.push('\'');
                        } else {
                            break;
                        }
                    }
                    Some(ch) => cur.push(ch),
                    None => return Err("Unclosed single quote in session arguments.".into()),
                }
            },
            '"' => loop {
                match chars.next() {
                    Some('"') => break,
                    Some('\\') => {
                        let mut slashes = 1usize;
                        while chars.peek() == Some(&'\\') {
                            chars.next();
                            slashes += 1;
                        }
                        if chars.peek() == Some(&'"') {
                            for _ in 0..(slashes / 2) {
                                cur.push('\\');
                            }
                            if slashes % 2 == 1 {
                                chars.next();
                                cur.push('"');
                            } else {
                                chars.next();
                                break;
                            }
                        } else {
                            for _ in 0..slashes {
                                cur.push('\\');
                            }
                        }
                    }
                    Some(ch) => cur.push(ch),
                    None => return Err("Unclosed double quote in session arguments.".into()),
                }
            },
            '\\' => {
                let mut slashes = 1usize;
                while chars.peek() == Some(&'\\') {
                    chars.next();
                    slashes += 1;
                }
                if chars.peek() == Some(&'"') {
                    for _ in 0..(slashes / 2) {
                        cur.push('\\');
                    }
                    if slashes % 2 == 1 {
                        chars.next();
                        cur.push('"');
                    }
                } else {
                    for _ in 0..slashes {
                        cur.push('\\');
                    }
                }
            }
            other => cur.push(other),
        }
    }

    if in_token {
        out.push(cur);
    }
    Ok(out)
}

/// Validate shell argument syntax (`bash -n` on Unix, `split_windows_args` on Windows).
pub enum ShellArgsProblem {
    MissingShell,
    SyntaxError(String),
}

pub fn validate_shell_args(args: &str, bash_override: Option<&Path>) -> Option<ShellArgsProblem> {
    if args.trim().is_empty() {
        return None;
    }
    #[cfg(unix)]
    {
        let bash = bash_override
            .map(Path::to_path_buf)
            .or_else(|| which("bash", None))
            .unwrap_or_else(|| PathBuf::from("bash"));
        let out = std::process::Command::new(bash)
            .args(["-n", "-c", &format!("exec \"$1\" {args}")])
            .output();
        match out {
            Err(_) => Some(ShellArgsProblem::MissingShell),
            Ok(o) if o.status.success() => None,
            Ok(o) => Some(ShellArgsProblem::SyntaxError(
                String::from_utf8_lossy(&o.stderr).trim().to_owned(),
            )),
        }
    }
    #[cfg(windows)]
    {
        let _ = bash_override;
        split_windows_args(args)
            .err()
            .map(ShellArgsProblem::SyntaxError)
    }
}

/// Read bounded JSON launch configuration from stdin (max 1 MiB).
pub fn read_stdin_json_bounded<T: serde::de::DeserializeOwned>(limit: usize) -> MachineResult<T> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::io::stdin()
        .take((limit + 1) as u64)
        .read_to_end(&mut buf)?;
    if buf.len() > limit {
        return Err(MachineError::payload_too_large("Launch configuration is too large."));
    }
    Ok(serde_json::from_slice(&buf)?)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn random_hex(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    getrandom::fill(&mut buf).expect("OS CSPRNG");
    hex_encode(&buf)
}

pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    hex_encode(&h.finalize())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn process_lock_is_exclusive_and_releases_on_drop() {
        let tmp = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(tmp.path());
        let guard = state.lock("test-lock", Duration::from_secs(1)).await.unwrap();
        // Second acquisition immediately times out as Busy.
        let second = state.lock("test-lock", Duration::from_millis(40)).await;
        assert!(matches!(second, Err(LockError::Busy)));
        drop(guard);
        // After drop, acquisition succeeds immediately.
        let _third = state.lock("test-lock", Duration::from_secs(1)).await.unwrap();
    }

    #[test]
    fn atomic_file_write_and_shell_quote_work() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("sub/file.txt");
        write_file_atomic(&target, b"hello", 0o600).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"hello");
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }

    #[test]
    fn split_windows_args_handles_paths_quotes_json_and_errors() {
        assert_eq!(split_windows_args("").unwrap(), Vec::<String>::new());
        assert_eq!(split_windows_args("  \t\r\n ").unwrap(), Vec::<String>::new());
        assert_eq!(
            split_windows_args("--dangerously-skip-permissions").unwrap(),
            vec!["--dangerously-skip-permissions"]
        );
        assert_eq!(
            split_windows_args(r#"--add-dir C:\Users\ke-wang\dev --out "C:\Users\ke-wang\My Dir""#)
                .unwrap(),
            vec!["--add-dir", r"C:\Users\ke-wang\dev", "--out", r"C:\Users\ke-wang\My Dir"]
        );
        assert_eq!(
            split_windows_args(r#"--dir "C:\My Dir\\" --json "{\"k\":\"v\"}""#).unwrap(),
            vec!["--dir", r"C:\My Dir\", "--json", r#"{"k":"v"}"#]
        );
        assert_eq!(
            split_windows_args(r#"--settings '{"hooks":{"a":"b\\c"}}' --msg 'it''s ok' '' """#)
                .unwrap(),
            vec!["--settings", r#"{"hooks":{"a":"b\\c"}}"#, "--msg", "it's ok", "", ""]
        );
        assert_eq!(
            split_windows_args(r#"--model="claude opus" --raw='a b' foo=\"bar\" x=\\"y z""#)
                .unwrap(),
            vec!["--model=claude opus", "--raw=a b", r#"foo="bar""#, r"x=\y z"]
        );
        assert_eq!(split_windows_args("'''' '''a'").unwrap(), vec!["'", "'a"]);

        assert!(split_windows_args(r#"--flag "unclosed"#).is_err());
        assert!(split_windows_args(r#"--flag "unclosed\""#).is_err());
        assert!(split_windows_args("--flag 'unclosed").is_err());
        assert!(split_windows_args("--flag 'a''").is_err());
        assert!(split_windows_args("--flag\0bad").is_err());
    }
}
