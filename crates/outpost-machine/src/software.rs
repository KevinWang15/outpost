//! Software inspection and installation on a managed Outpost machine.
//!
//! Uses POSIX login shells on Unix and native direct probes / installers on Windows.
//! Because Linux clipboard uses pure-Rust `x11rb` + private `Xvfb` (zero Python/GTK),
//! Linux only checks for `Xvfb` rather than `python3-gi`/`gir1.2-gtk-3.0`.

use crate::error::{MachineError, MachineResult};
use crate::processes::platform_command;
use crate::state::{home_dir, which, StateDir};
use outpost_protocol::harness::HarnessInstaller;
pub use outpost_protocol::software::{
    claude_agent_meta, posix_inspection_script as inspection_script, software_command,
    software_id_str, ClaudeAgentMeta, CHAT_AGENTS_JSON,
};
use outpost_protocol::target::SoftwareId;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommandOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// POSIX login shell wrapper loading interactive (inspection) or non-interactive (install) profiles.
pub fn login_shell(interactive: bool, command: &str) -> String {
    outpost_protocol::software::posix_login_shell(interactive, Some(command))
}

/// POSIX sh tool installer script for `id` (delegates to `outpost_protocol::software`).
pub fn tool_installer_script(id: SoftwareId) -> MachineResult<String> {
    outpost_protocol::software::posix_tool_installer(id).map_err(MachineError::bad_request)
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
