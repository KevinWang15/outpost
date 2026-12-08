//! Target transports (`SshTransport`, `LocalTransport`, `WslTransport`), OpenSSH multiplexing
//! safety invariants, WSL discovery/keepalive, login-shell wrapper, and async command runner.

use crate::auth::SshIdentity;
use crate::db::sha256_hex;
use crate::error::{ServerError, ServerResult};
use outpost_protocol::target::Target;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginMode {
    Interactive,
    NonInteractive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandResult {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Clone)]
pub struct RetrySpec {
    pub args: Vec<String>,
    pub when: fn(&CommandResult) -> bool,
}

#[derive(Clone)]
pub struct CommandSpec {
    pub executable: String,
    pub args: Vec<String>,
    pub label: &'static str,
    pub retry: Option<RetrySpec>,
}

#[derive(Debug, Clone)]
pub struct TransportOptions {
    /// Directory for OpenSSH ControlMaster sockets (None disables sharing).
    pub multiplex: Option<PathBuf>,
    /// Distinguishes owners so connection sharing never crosses accounts.
    pub scope: String,
}

pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn shell_join(args: &[String]) -> String {
    args.iter().map(|s| shell_quote(s)).collect::<Vec<_>>().join(" ")
}

/// Login-shell invocation snippet matching `shared/node/loginShell.ts` so probes,
/// installers, and machine nodes enter the exact same target user login PATH.
pub fn login_shell_script(mode: LoginMode, command: Option<&str>) -> String {
    let flags = match mode {
        LoginMode::Interactive => "-lic",
        LoginMode::NonInteractive => "-lc",
    };
    let run = command.unwrap_or("exec sh -s");
    format!(
        "shell=${{SHELL:-/bin/sh}}\n\
         case \"$shell\" in /*) [ -x \"$shell\" ] || shell=/bin/sh ;; *) shell=/bin/sh ;; esac\n\
         name=${{shell##*/}}\n\
         case \"$name\" in\n\
           bash|zsh|ksh|mksh|fish) exec \"$shell\" {flags} {} ;;\n\
           *) exec \"$shell\" -lc {} ;;\n\
         esac",
        shell_quote(run),
        shell_quote(run),
    )
}

pub fn supports_ssh_multiplexing() -> bool {
    !cfg!(windows)
}

/// OpenSSH appends a 17-byte temporary suffix when binding a master socket.
/// Verify `sun_path` stays under `<104` (macOS) / `<108` (Linux) bytes.
pub fn can_share(directory: Option<&Path>) -> bool {
    let Some(dir) = directory else { return false };
    if !supports_ssh_multiplexing() {
        return false;
    }
    let sample = dir.join("a".repeat(12 + 1 + 40 + 17));
    let limit = if cfg!(target_os = "macos") { 104 } else { 108 };
    sample.to_string_lossy().len() < limit
}

fn home_dir() -> PathBuf {
    if let Ok(h) = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"))
        && !h.is_empty()
    {
        return PathBuf::from(h);
    }
    directories::BaseDirs::new()
        .map(|b| b.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn expand_home(value: &str) -> String {
    if let Some(rest) = value.strip_prefix("~/") {
        home_dir().join(rest).to_string_lossy().into_owned()
    } else {
        value.to_owned()
    }
}

fn mux_diag_patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        vec![
            Regex::new(r"^Failed to connect to new control master$").unwrap(),
            Regex::new(r"^Control master terminated unexpectedly$").unwrap(),
            Regex::new(r"^mux_client_[a-z_]+: (?:read from master failed|read packet failed|write packet:|send fds failed|master alive request failed)(?::? .*)?$").unwrap(),
            Regex::new(r"^muxclient: master hello exchange failed$").unwrap(),
        ]
    })
}

/// Fail-closed check: retry without ControlMaster ONLY when exit code is 255, stdout is empty,
/// and EVERY non-empty stderr line describes a pure OpenSSH mux failure.
pub fn is_multiplex_failure(result: &CommandResult) -> bool {
    if result.code != 255 || !result.stdout.is_empty() {
        return false;
    }
    let lines: Vec<&str> = result
        .stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    !lines.is_empty()
        && lines
            .iter()
            .all(|line| mux_diag_patterns().iter().any(|re| re.is_match(line)))
}

#[derive(Debug, Clone)]
pub struct SshTargetInfo {
    pub host: String,
    pub user: String,
    pub port: Option<u16>,
    pub jump: Option<outpost_protocol::target::SshAddress>,
    pub identity_file: Option<String>,
}

/// Build OpenSSH CLI args preserving every security & multiplexing invariant.
pub fn ssh_args(
    target: &SshTargetInfo,
    identity: Option<&SshIdentity>,
    options: &TransportOptions,
) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-T",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "ServerAliveCountMax=3",
        "-o",
        "StrictHostKeyChecking=accept-new",
        "-e",
        "none",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();

    if let Some(port) = target.port {
        args.push("-p".into());
        args.push(port.to_string());
    }
    if let Some(id) = identity {
        let kh = id
            .known_hosts_file
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%");
        args.extend(
            [
                "-F",
                "none",
                "-o",
                "IdentityAgent=none",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "ForwardAgent=no",
                "-o",
                "PasswordAuthentication=no",
                "-o",
                "KbdInteractiveAuthentication=no",
                "-o",
                &format!("UserKnownHostsFile=\"{kh}\""),
                "-o",
                "GlobalKnownHostsFile=none",
                "-i",
                &id.identity_file.to_string_lossy(),
            ]
            .into_iter()
            .map(str::to_owned),
        );
    } else if let Some(ref id_file) = target.identity_file {
        args.push("-i".into());
        args.push(expand_home(id_file));
    }

    if can_share(options.multiplex.as_deref()) {
        let dir = options.multiplex.as_deref().unwrap();
        let id_str = identity
            .map(|i| i.identity_file.to_string_lossy().into_owned())
            .or_else(|| target.identity_file.clone())
            .unwrap_or_default();
        let scope_json = serde_json::json!([options.scope, id_str, target.jump]).to_string();
        let scope_hash = &sha256_hex(scope_json.as_bytes())[..12];
        let ctrl_path = dir.join(format!("{scope_hash}-%C"));
        args.extend(
            [
                "-o",
                "ControlMaster=auto",
                "-o",
                &format!("ControlPath={}", ctrl_path.display()),
                "-o",
                "ControlPersist=120",
            ]
            .into_iter()
            .map(str::to_owned),
        );
    } else {
        args.extend(
            [
                "-o",
                "ControlMaster=no",
                "-o",
                "ControlPath=none",
                "-o",
                "ControlPersist=no",
            ]
            .into_iter()
            .map(str::to_owned),
        );
    }

    if let Some(ref jump) = target.jump {
        if let Some(id) = identity {
            let hop_target = SshTargetInfo {
                host: jump.host.clone(),
                user: jump.user.clone(),
                port: jump.port,
                jump: None,
                identity_file: None,
            };
            let mut hop = ssh_args(
                &hop_target,
                Some(id),
                &TransportOptions { multiplex: None, scope: options.scope.clone() },
            );
            if let Some(at) = hop.iter().position(|a| a == "--") {
                hop.insert(at, "[%h]:%p".into());
                hop.insert(at, "-W".into());
            }
            let mut cmd = Vec::with_capacity(hop.len() + 1);
            cmd.push("ssh".into());
            cmd.extend(hop);
            args.push("-o".into());
            args.push(format!("ProxyCommand={}", shell_join(&cmd)));
        } else {
            let host = if jump.host.contains(':') {
                format!("[{}]", jump.host)
            } else {
                jump.host.clone()
            };
            let dest = match jump.port {
                Some(p) => format!("{}@{host}:{p}", jump.user),
                None => format!("{}@{host}", jump.user),
            };
            args.push("-J".into());
            args.push(dest);
        }
    }

    args.push("-l".into());
    args.push(target.user.clone());
    args.push("--".into());
    args.push(target.host.clone());
    args
}

/// Transport abstraction for running shell/login/node commands on SSH, Local, or WSL targets.
#[derive(Clone)]
pub enum Transport {
    Ssh {
        target: SshTargetInfo,
        identity: Option<SshIdentity>,
        options: TransportOptions,
    },
    Local,
    Wsl {
        distro: String,
        user: Option<String>,
    },
}

impl Transport {
    pub fn for_target(
        target: &Target,
        identity: Option<SshIdentity>,
        options: TransportOptions,
    ) -> Option<Self> {
        match target {
            Target::Ssh { host, user, port, jump, identity_file, .. } => Some(Self::Ssh {
                target: SshTargetInfo {
                    host: host.clone(),
                    user: user.clone(),
                    port: *port,
                    jump: jump.clone(),
                    identity_file: identity_file.clone(),
                },
                identity,
                options,
            }),
            Target::Local { .. } => Some(Self::Local),
            Target::Wsl { distro, user, .. } => Some(Self::Wsl {
                distro: distro.clone(),
                user: user.clone(),
            }),
            Target::Outbound { .. } => None,
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Ssh { .. } => "SSH",
            Self::Local => "This computer",
            Self::Wsl { .. } => "WSL distribution",
        }
    }

    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }

    pub fn shell(&self, script: &str) -> CommandSpec {
        match self {
            Self::Ssh { target, identity, options } => {
                let op = format!("sh -c {}", shell_quote(script));
                let mut args = ssh_args(target, identity.as_ref(), options);
                args.push(op.clone());
                let retry = if can_share(options.multiplex.as_deref()) {
                    let mut no_mux = ssh_args(
                        target,
                        identity.as_ref(),
                        &TransportOptions { multiplex: None, scope: options.scope.clone() },
                    );
                    no_mux.push(op);
                    Some(RetrySpec { args: no_mux, when: is_multiplex_failure })
                } else {
                    None
                };
                CommandSpec { executable: "ssh".into(), args, label: self.label(), retry }
            }
            Self::Local => CommandSpec {
                executable: "sh".into(),
                args: vec!["-c".into(), script.to_owned()],
                label: self.label(),
                retry: None,
            },
            Self::Wsl { distro, user } => {
                let mut args = vec!["-d".into(), distro.clone()];
                if let Some(u) = user {
                    args.push("-u".into());
                    args.push(u.clone());
                }
                args.extend(["--exec".into(), "sh".into(), "-c".into(), script.to_owned()]);
                CommandSpec {
                    executable: wsl_executable(),
                    args,
                    label: self.label(),
                    retry: None,
                }
            }
        }
    }

    pub fn login(&self, mode: LoginMode, command: Option<&str>) -> CommandSpec {
        match self {
            Self::Local => {
                let cmd_owned;
                let effective = if let Ok(helpers) = std::env::var("OUTPOST_LOCAL_HELPER_BIN")
                    && !helpers.is_empty()
                {
                    cmd_owned = format!(
                        "export PATH=\"$PATH\":{}\n{}",
                        shell_quote(&helpers),
                        command.unwrap_or("exec sh -s")
                    );
                    Some(cmd_owned.as_str())
                } else {
                    command
                };
                self.shell(&login_shell_script(mode, effective))
            }
            Self::Wsl { .. } => {
                let cmd_owned;
                let effective = if let Some(cmd) = command {
                    cmd_owned = format!("export OUTPOST_WSL_KEEPALIVE=1\n{cmd}");
                    Some(cmd_owned.as_str())
                } else {
                    None
                };
                self.shell(&login_shell_script(mode, effective))
            }
            Self::Ssh { .. } => self.shell(&login_shell_script(mode, command)),
        }
    }

    pub fn machine_node_command(&self, socket: &str) -> CommandSpec {
        if self.is_local() && cfg!(windows) {
            return CommandSpec {
                executable: windows_machine_executable().to_string_lossy().into_owned(),
                args: vec!["node".into(), "--socket".into(), socket.to_owned()],
                label: self.label(),
                retry: None,
            };
        }
        self.login(
            LoginMode::Interactive,
            Some(&format!(
                "exec \"$HOME/.outpost/bin/outpost-terminal\" node --socket {socket}"
            )),
        )
    }
}

pub fn windows_machine_executable() -> PathBuf {
    home_dir().join(".outpost").join("bin").join("outpost-terminal.exe")
}

// ------------------------------------------------------------------------------------------------
// WSL detection, distro listing & windowless keepalive
// ------------------------------------------------------------------------------------------------

pub fn wsl_executable() -> String {
    if let Ok(sr) = std::env::var("SystemRoot").or_else(|_| std::env::var("SYSTEMROOT")) {
        let candidate = Path::new(&sr).join("System32").join("wsl.exe");
        if candidate.exists() {
            return candidate.to_string_lossy().into_owned();
        }
    }
    "wsl.exe".into()
}

pub fn is_wsl() -> bool {
    #[cfg(target_os = "linux")]
    {
        if std::env::var_os("WSL_DISTRO_NAME").is_some()
            || std::env::var_os("WSL_INTEROP").is_some()
        {
            return true;
        }
        if let Ok(v) = std::fs::read_to_string("/proc/version") {
            let lower = v.to_ascii_lowercase();
            return lower.contains("microsoft") || lower.contains("wsl");
        }
    }
    false
}

fn is_internal_wsl_distro(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower == "docker-desktop"
        || lower == "docker-desktop-data"
        || lower == "rancher-desktop"
        || lower == "rancher-desktop-data"
        || lower.starts_with("podman-machine-")
}

/// Parse `wsl.exe --list --quiet` output (UTF-16LE on Windows, or UTF-8) into user distro names.
pub fn parse_wsl_list_output(raw: &[u8]) -> Vec<String> {
    if raw.is_empty() {
        return Vec::new();
    }
    let is_utf16_le = (raw.len() >= 2 && raw[0] == 0xff && raw[1] == 0xfe)
        || (raw.len() >= 4 && raw[1] == 0 && raw[3] == 0);
    let text = if is_utf16_le {
        let units: Vec<u16> = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(raw).into_owned()
    };
    let clean = text.trim_start_matches('\u{feff}');
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in clean.lines() {
        let name = line.replace('\0', "").trim().to_owned();
        if name.is_empty()
            || !outpost_protocol::validate::is_valid_wsl_distro(&name)
            || is_internal_wsl_distro(&name)
        {
            continue;
        }
        let key = name.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(name);
        }
    }
    out
}

pub async fn list_wsl_distros() -> Vec<String> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let exe = wsl_executable();
    let mut cmd = Command::new(exe);
    cmd.args(["--list", "--quiet"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    match tokio::time::timeout(Duration::from_secs(5), cmd.output()).await {
        Ok(Ok(out)) if out.status.success() => parse_wsl_list_output(&out.stdout),
        _ => Vec::new(),
    }
}

/// FIFO-backed windowless WSL keepalive (deduped via `OUTPOST_WSL_KEEPALIVE=1`).
pub struct WslKeepalive {
    #[cfg(target_os = "linux")]
    child: Option<std::process::Child>,
    #[cfg(target_os = "linux")]
    fifo_path: Option<PathBuf>,
}

impl WslKeepalive {
    pub fn start(state_dir: &Path, label: &str) -> Self {
        #[cfg(target_os = "linux")]
        {
            if !is_wsl() || std::env::var("OUTPOST_WSL_KEEPALIVE").as_deref() == Ok("1") {
                return Self { child: None, fifo_path: None };
            }
            let Ok(distro) = std::env::var("WSL_DISTRO_NAME") else {
                return Self { child: None, fifo_path: None };
            };
            let wsl_exe = Path::new("/mnt/c/Windows/System32/wsl.exe");
            if !wsl_exe.is_file() {
                return Self { child: None, fifo_path: None };
            }
            let run_dir = state_dir.join("run");
            let _ = std::fs::create_dir_all(&run_dir);
            let fifo = run_dir.join(format!("wsl-keepalive-{label}-{}.fifo", std::process::id()));
            let _ = std::fs::remove_file(&fifo);
            let c_path = match std::ffi::CString::new(fifo.to_string_lossy().as_bytes()) {
                Ok(c) => c,
                Err(_) => return Self { child: None, fifo_path: None },
            };
            if unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) } != 0 {
                return Self { child: None, fifo_path: None };
            }
            let hold_cmd = format!(
                "exec < {} ; read -r _ || true",
                shell_quote(&fifo.to_string_lossy())
            );
            let child = std::process::Command::new(wsl_exe)
                .args(["-d", &distro, "--exec", "/bin/sh", "-c", &hold_cmd])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok();
            if child.is_some() {
                // SAFETY: called once at startup before spawning child processes.
                unsafe { std::env::set_var("OUTPOST_WSL_KEEPALIVE", "1") };
                Self { child, fifo_path: Some(fifo) }
            } else {
                let _ = std::fs::remove_file(&fifo);
                Self { child: None, fifo_path: None }
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (state_dir, label);
            Self {}
        }
    }

    pub fn stop(&mut self) {
        #[cfg(target_os = "linux")]
        {
            if let Some(ref mut child) = self.child {
                let _ = child.kill();
                let _ = child.wait();
            }
            self.child = None;
            if let Some(ref path) = self.fifo_path {
                let _ = std::fs::remove_file(path);
            }
            self.fifo_path = None;
        }
    }
}

impl Drop for WslKeepalive {
    fn drop(&mut self) {
        self.stop();
    }
}

// ------------------------------------------------------------------------------------------------
// Async command runner (stdin bytes or file stream, bounded output, cancellation, mux retry)
// ------------------------------------------------------------------------------------------------

pub type OutputCallback = Arc<dyn Fn(&str) + Send + Sync>;

pub struct RunOptions {
    pub env: Option<HashMap<String, String>>,
    pub timeout: Duration,
    pub cancel: Option<CancellationToken>,
    pub on_output: Option<OutputCallback>,
}

impl Default for RunOptions {
    fn default() -> Self {
        Self {
            env: None,
            timeout: Duration::from_secs(60),
            cancel: None,
            on_output: None,
        }
    }
}

pub enum CommandStdin {
    Empty,
    Bytes(Vec<u8>),
    File(PathBuf),
}

pub async fn run_command(
    spec: &CommandSpec,
    stdin: CommandStdin,
    options: &RunOptions,
) -> ServerResult<CommandResult> {
    let first = run_command_once(&spec.executable, &spec.args, &stdin, options).await?;
    if let Some(ref retry) = spec.retry
        && (retry.when)(&first)
    {
        return run_command_once(&spec.executable, &retry.args, &stdin, options).await;
    }
    Ok(first)
}

async fn run_command_once(
    executable: &str,
    args: &[String],
    stdin_src: &CommandStdin,
    options: &RunOptions,
) -> ServerResult<CommandResult> {
    if let Some(ref c) = options.cancel
        && c.is_cancelled()
    {
        return Err(ServerError::cancelled("The operation was cancelled."));
    }

    let mut cmd = Command::new(executable);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(ref env) = options.env {
        cmd.env_clear().envs(env);
    }
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().map_err(|e| {
        ServerError::bad_gateway(format!("Could not run {executable}: {e}"))
    })?;

    let mut child_stdin = child.stdin.take().expect("piped stdin");
    let child_stdout = child.stdout.take().expect("piped stdout");
    let child_stderr = child.stderr.take().expect("piped stderr");

    let stdin_task = match stdin_src {
        CommandStdin::Empty => {
            drop(child_stdin);
            tokio::spawn(async { Ok::<(), std::io::Error>(()) })
        }
        CommandStdin::Bytes(data) => {
            let bytes = data.clone();
            tokio::spawn(async move {
                let _ = child_stdin.write_all(&bytes).await;
                let _ = child_stdin.shutdown().await;
                Ok(())
            })
        }
        CommandStdin::File(path) => {
            let path = path.clone();
            tokio::spawn(async move {
                let mut f = tokio::fs::File::open(&path).await?;
                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    let n = f.read(&mut buf).await?;
                    if n == 0 {
                        break;
                    }
                    if child_stdin.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                }
                let _ = child_stdin.shutdown().await;
                Ok(())
            })
        }
    };

    let cb_out = options.on_output.clone();
    let stdout_task = tokio::spawn(read_bounded_stream(child_stdout, cb_out));
    let cb_err = options.on_output.clone();
    let stderr_task = tokio::spawn(read_bounded_stream(child_stderr, cb_err));

    let wait_fut = async {
        let status = child.wait().await?;
        let _ = stdin_task.await;
        let stdout = stdout_task.await.unwrap_or_default();
        let stderr = stderr_task.await.unwrap_or_default();
        Ok::<CommandResult, std::io::Error>(CommandResult {
            code: status.code().unwrap_or(1),
            stdout,
            stderr,
        })
    };

    let cancel_fut = async {
        if let Some(ref c) = options.cancel {
            c.cancelled().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    tokio::select! {
        res = tokio::time::timeout(options.timeout, wait_fut) => {
            match res {
                Ok(Ok(out)) => Ok(out),
                Ok(Err(e)) => Err(ServerError::bad_gateway(format!("Command failed: {e}"))),
                Err(_) => {
                    let _ = child.kill().await;
                    Err(ServerError::gateway_timeout("The machine did not answer in time."))
                }
            }
        }
        _ = cancel_fut => {
            let _ = child.kill().await;
            Err(ServerError::cancelled("The operation was cancelled."))
        }
    }
}

async fn read_bounded_stream<R: AsyncRead + Unpin>(
    mut reader: R,
    cb: Option<OutputCallback>,
) -> String {
    const MAX_CAPTURE: usize = 2 * 1024 * 1024;
    let mut buf = vec![0u8; 16 * 1024];
    let mut out = Vec::new();
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if let Some(ref f) = cb {
                    f(&String::from_utf8_lossy(&buf[..n]));
                }
                if out.len() < MAX_CAPTURE {
                    let take = (MAX_CAPTURE - out.len()).min(n);
                    out.extend_from_slice(&buf[..take]);
                }
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_args_and_mux_failure_and_wsl_parse() {
        let target = SshTargetInfo {
            host: "box.example.com".into(),
            user: "alice".into(),
            port: Some(2222),
            jump: Some(outpost_protocol::target::SshAddress {
                host: "bastion.example.com".into(),
                user: "jump".into(),
                port: None,
            }),
            identity_file: None,
        };
        let id = SshIdentity {
            identity_file: PathBuf::from("/data/users/u1/ssh-key"),
            known_hosts_file: PathBuf::from("/data/users/u1/known_hosts"),
        };
        let args = ssh_args(
            &target,
            Some(&id),
            &TransportOptions { multiplex: None, scope: "u1".into() },
        );
        // Hosted jump host must use ProxyCommand carrying the owner's identity.
        assert!(args.iter().any(|a| a.starts_with("ProxyCommand=") && a.contains("/data/users/u1/ssh-key")));
        assert!(args.contains(&"ControlMaster=no".to_owned()));

        assert!(is_multiplex_failure(&CommandResult {
            code: 255,
            stdout: String::new(),
            stderr: "mux_client_request_session: read from master failed: Broken pipe\n".into(),
        }));
        assert!(!is_multiplex_failure(&CommandResult {
            code: 255,
            stdout: String::new(),
            stderr: "mux_client_request_session: read from master failed\nPermission denied (publickey).\n".into(),
        }));

        let utf16: Vec<u8> = "\u{feff}Ubuntu-24.04\r\ndocker-desktop\r\nDebian\r\n"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        assert_eq!(parse_wsl_list_output(&utf16), vec!["Ubuntu-24.04", "Debian"]);
    }
}
