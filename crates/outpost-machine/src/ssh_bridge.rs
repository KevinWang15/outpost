//! Interactive SSH bridge (`ssh-shell` and `ssh-wrap`):
//! - Post-rc shell initialization for bash, zsh, and fish so user aliases/PATH stay intact.
//! - Native raw-mode PTY wrapper (`termios` + `portable-pty` + `SIGWINCH`), zero Bun/Node split.
//! - Zero-latency PUA input scanner, chunked image paste over SSH, OSC 7501 query answering &
//!   forwarding, private Xvfb clipboard + OSC 52, and standalone MCP injection.

use crate::clipboard::{configure_clipboard_env, paste_terminal_image, TerminalClipboard};
use crate::error::{MachineError, MachineResult};
use crate::files::save_image_in_dir;
use crate::harnesses::{all_harnesses, get_harness, StdioLaunchServer};
use crate::inline_images::{TerminalImage, TerminalImages};
use crate::installation::read_installation;
use crate::state::{shell_quote, which, write_if_changed, StateDir};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use outpost_protocol::harness::{HarnessId, HarnessImagePaste};
use outpost_protocol::osc::{
    encode_ssh_bridge_osc, SshBridgeInputScanner, SshDesktopMessage, SshRemoteMessage,
    SSH_IMAGE_CHUNK_BYTES,
};
use outpost_protocol::terminal::ImagePasteMode;
use outpost_vt::osc7501::{
    format_program_status_report, format_query_reply, Osc7501Event, Osc7501Scanner,
    Osc7501Segment, ProgramStatusReport, ProgramStatusState,
};
use outpost_vt::sequences::Sequences;
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use std::collections::{BTreeMap, HashSet};
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

pub fn ssh_bridge_enabled() -> bool {
    std::env::var("OUTPOST_DISABLE_SSH_BRIDGE").as_deref() != Ok("1")
}

pub fn ssh_bin_dir(state: &StateDir) -> PathBuf {
    state.path("ssh-bin")
}

pub fn ssh_init_dir(state: &StateDir) -> PathBuf {
    state.path("ssh-init")
}

/// Strip wrapper directories (both raw and canonical) from `path_env` before resolving the real binary.
pub fn resolve_real_executable(
    command: &str,
    path_env: &str,
    excluded_dirs: &[PathBuf],
) -> (Option<PathBuf>, String) {
    let mut excluded: HashSet<PathBuf> = HashSet::new();
    for dir in excluded_dirs {
        excluded.insert(dir.clone());
        if let Ok(canon) = std::fs::canonicalize(dir) {
            excluded.insert(canon);
        }
    }
    let clean_entries: Vec<PathBuf> = std::env::split_paths(path_env)
        .filter(|entry| !entry.as_os_str().is_empty())
        .filter(|entry| {
            if excluded.contains(entry) {
                return false;
            }
            if let Ok(canon) = std::fs::canonicalize(entry)
                && excluded.contains(&canon)
            {
                return false;
            }
            true
        })
        .collect();
    let clean_path = std::env::join_paths(&clean_entries)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let executable = which(command, Some(&clean_path));
    (executable, clean_path)
}

/// Install `~/.outpost/bin/ssh-shell` and `~/.outpost/ssh-bin/<tool>` wrappers.
pub fn install_ssh_helpers(state: &StateDir) -> MachineResult<()> {
    state.ensure_private()?;
    let exe = state.executable_path();
    let quoted_exe = shell_quote(&exe.to_string_lossy());
    write_if_changed(
        &state.path("bin/ssh-shell"),
        format!("#!/bin/sh\nexec {quoted_exe} ssh-shell \"$@\"\n").as_bytes(),
        0o700,
    )?;
    let bin_dir = ssh_bin_dir(state);
    for adapter in all_harnesses().into_iter().filter(|a| a.terminal()) {
        let shim = format!(
            "#!/bin/sh\nexec {quoted_exe} ssh-wrap {} \"$@\"\n",
            shell_quote(adapter.id().as_str())
        );
        write_if_changed(&bin_dir.join(adapter.command()), shim.as_bytes(), 0o700)?;
    }
    Ok(())
}

/// Build deterministic post-rc init files for bash, zsh, and fish that run AFTER user dotfiles.
pub fn build_shell_init_files(executable: &Path, bin_dir: &Path) -> BTreeMap<String, String> {
    let shell_osc = encode_ssh_bridge_osc(&SshRemoteMessage::Shell { v: 1 }, false);
    let quoted_exec = shell_quote(&executable.to_string_lossy());
    let quoted_bin = shell_quote(&bin_dir.to_string_lossy());
    let quoted_osc = shell_quote(&shell_osc);

    let terminal_adapters: Vec<_> = all_harnesses()
        .into_iter()
        .filter(|a| a.terminal())
        .collect();

    let posix_functions = terminal_adapters
        .iter()
        .map(|a| {
            format!(
                "function {} {{\n  {quoted_exec} ssh-wrap {} \"$@\"\n}}",
                a.command(),
                shell_quote(a.id().as_str())
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let fish_functions = terminal_adapters
        .iter()
        .map(|a| {
            format!(
                "function {} --wraps {}\n  {quoted_exec} ssh-wrap {} $argv\nend",
                a.command(),
                a.command(),
                shell_quote(a.id().as_str())
            )
        })
        .collect::<Vec<_>>()
        .join("\n");

    let path_prepend_posix = format!(
        "case \":${{PATH:-}}:\" in\n  *:{quoted_bin}:*) ;;\n  *) export PATH={quoted_bin}${{PATH:+\":$PATH\"}} ;;\nesac"
    );

    let bash_rc = [
        "export OUTPOST_SSH_BRIDGE=1",
        "[ -r /etc/profile ] && . /etc/profile",
        "if [ -r \"$HOME/.bash_profile\" ]; then",
        "  . \"$HOME/.bash_profile\"",
        "elif [ -r \"$HOME/.bash_login\" ]; then",
        "  . \"$HOME/.bash_login\"",
        "elif [ -r \"$HOME/.profile\" ]; then",
        "  . \"$HOME/.profile\"",
        "elif [ -r \"$HOME/.bashrc\" ]; then",
        "  . \"$HOME/.bashrc\"",
        "fi",
        &path_prepend_posix,
        &posix_functions,
        "__outpost_ssh_prompt() {",
        &format!("  [ -t 1 ] && printf '%s' {quoted_osc}"),
        "}",
        "if [ \"${BASH_VERSINFO[0]:-0}\" -ge 5 ] && declare -p PROMPT_COMMAND 2>/dev/null | grep -q \"declare -a\"; then",
        "  PROMPT_COMMAND+=(__outpost_ssh_prompt)",
        "elif [ -n \"${PROMPT_COMMAND:-}\" ]; then",
        "  PROMPT_COMMAND=\"__outpost_ssh_prompt; $PROMPT_COMMAND\"",
        "else",
        "  PROMPT_COMMAND=\"__outpost_ssh_prompt\"",
        "fi",
        "",
    ]
    .join("\n");

    let zsh_zshenv = [
        "export OUTPOST_SSH_BRIDGE=1",
        "__outpost_zdotdir=\"${OUTPOST_ORIG_ZDOTDIR:-$HOME}\"",
        "if [ -r \"$__outpost_zdotdir/.zshenv\" ]; then",
        "  ZDOTDIR=\"$__outpost_zdotdir\" . \"$__outpost_zdotdir/.zshenv\"",
        "fi",
        "",
    ]
    .join("\n");

    let zsh_zprofile = [
        "__outpost_zdotdir=\"${OUTPOST_ORIG_ZDOTDIR:-$HOME}\"",
        "if [ -r \"$__outpost_zdotdir/.zprofile\" ]; then",
        "  ZDOTDIR=\"$__outpost_zdotdir\" . \"$__outpost_zdotdir/.zprofile\"",
        "fi",
        "",
    ]
    .join("\n");

    let zsh_zshrc = [
        "__outpost_zdotdir=\"${OUTPOST_ORIG_ZDOTDIR:-$HOME}\"",
        "if [ -r \"$__outpost_zdotdir/.zshrc\" ]; then",
        "  ZDOTDIR=\"$__outpost_zdotdir\" . \"$__outpost_zdotdir/.zshrc\"",
        "fi",
        &path_prepend_posix,
        &posix_functions,
        "__outpost_ssh_prompt() {",
        &format!("  [ -t 1 ] && printf '%s' {quoted_osc}"),
        "}",
        "precmd_functions+=(__outpost_ssh_prompt)",
        "",
    ]
    .join("\n");

    let zsh_zlogin = [
        "__outpost_zdotdir=\"${OUTPOST_ORIG_ZDOTDIR:-$HOME}\"",
        "if [ -n \"${OUTPOST_ORIG_ZDOTDIR:-}\" ]; then",
        "  export ZDOTDIR=\"$OUTPOST_ORIG_ZDOTDIR\"",
        "else",
        "  unset ZDOTDIR",
        "fi",
        "unset OUTPOST_ORIG_ZDOTDIR",
        "if [ -r \"$__outpost_zdotdir/.zlogin\" ]; then",
        "  . \"$__outpost_zdotdir/.zlogin\"",
        "fi",
        "unset __outpost_zdotdir",
        "",
    ]
    .join("\n");

    let fish_conf = [
        "set -gx OUTPOST_SSH_BRIDGE 1",
        &format!("fish_add_path -p {quoted_bin}"),
        &fish_functions,
        "function __outpost_ssh_prompt --on-event fish_prompt",
        &format!("  if isatty stdout; printf '%s' {quoted_osc}; end"),
        "end",
        "",
    ]
    .join("\n");

    let mut files = BTreeMap::new();
    files.insert("bash.rc".into(), bash_rc);
    files.insert("zsh/.zshenv".into(), zsh_zshenv);
    files.insert("zsh/.zprofile".into(), zsh_zprofile);
    files.insert("zsh/.zshrc".into(), zsh_zshrc);
    files.insert("zsh/.zlogin".into(), zsh_zlogin);
    files.insert("fish/vendor_conf.d/outpost-ssh.fish".into(), fish_conf);
    files
}

/// Build the wrapped launch argv + environment (attaching standalone read-only MCP if enrolled).
pub async fn prepare_ssh_wrap_launch(
    state: &StateDir,
    tool: HarnessId,
    user_args: &[String],
    cwd: &Path,
    base_env: &BTreeMap<String, String>,
    enrolled: bool,
    clean_path: &str,
) -> (Vec<String>, BTreeMap<String, String>) {
    let adapter = get_harness(tool);
    let mut env = base_env.clone();
    env.insert("PATH".into(), clean_path.to_owned());
    env.insert("OUTPOST_SSH_WRAP_ACTIVE".into(), adapter.id().as_str().to_owned());
    env.entry("TERM".into()).or_insert_with(|| "xterm-256color".into());
    crate::launch::configure_terminal_colors(&mut env, false);

    let mut argv = user_args.to_vec();
    if enrolled {
        env.remove("OUTPOST_SESSION_ID");
        env.insert("OUTPOST_DRIVER".into(), "ssh".into());
        let state_str = state.root().to_string_lossy().into_owned();
        env.insert("OUTPOST_STATE_DIRECTORY".into(), state_str.clone());
        let mut mcp_env = BTreeMap::new();
        mcp_env.insert("OUTPOST_DRIVER".into(), "ssh".into());
        mcp_env.insert("OUTPOST_STATE_DIRECTORY".into(), state_str);
        let exe = state.executable_path().to_string_lossy().into_owned();
        let outpost_server = StdioLaunchServer {
            name: "outpost".into(),
            command: exe.clone(),
            args: vec!["mcp".into()],
            env: mcp_env,
        };
        let hook = vec![exe, "hook".into()];
        if let Ok(updated) = adapter
            .attach_standalone_mcp(state, &mut env, cwd, &outpost_server, &hook, user_args)
            .await
        {
            argv = updated;
        }
    }
    (argv, env)
}

fn spawn_passthrough(
    executable: &Path,
    args: &[String],
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> i32 {
    let mut cmd = std::process::Command::new(executable);
    cmd.args(args).current_dir(cwd).env_clear().envs(env);
    match cmd.status() {
        Ok(status) => status.code().unwrap_or(128),
        Err(err) => {
            eprintln!("outpost: {err}");
            127
        }
    }
}

/// Launch the user's real login shell with Outpost SSH harness wrappers activated.
pub fn run_ssh_shell(state: &StateDir, initial_cwd: &Path) -> MachineResult<i32> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    if !ssh_bridge_enabled() {
        return Ok(spawn_passthrough(
            Path::new(&shell),
            &["-l".into()],
            initial_cwd,
            &env,
        ));
    }

    install_ssh_helpers(state)?;
    env.remove("NO_COLOR");
    let init_dir = ssh_init_dir(state);
    let bin_dir = ssh_bin_dir(state);
    for (rel, content) in build_shell_init_files(&state.executable_path(), &bin_dir) {
        write_if_changed(&init_dir.join(rel), content.as_bytes(), 0o600)?;
    }

    env.insert("OUTPOST_SSH_BRIDGE".into(), "1".into());
    let shell_name = Path::new(&shell)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let args = match shell_name {
        "bash" => vec![
            "--rcfile".into(),
            init_dir.join("bash.rc").to_string_lossy().into_owned(),
            "-i".into(),
        ],
        "zsh" => {
            if let Some(orig) = env.get("ZDOTDIR").cloned() {
                env.insert("OUTPOST_ORIG_ZDOTDIR".into(), orig);
            }
            env.insert(
                "ZDOTDIR".into(),
                init_dir.join("zsh").to_string_lossy().into_owned(),
            );
            vec!["-l".into()]
        }
        "fish" => {
            let existing = env
                .get("XDG_DATA_DIRS")
                .cloned()
                .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
            env.insert(
                "XDG_DATA_DIRS".into(),
                format!("{}:{existing}", init_dir.display()),
            );
            vec!["-l".into()]
        }
        _ => {
            let cur_path = env.get("PATH").cloned().unwrap_or_default();
            let sep = if cfg!(windows) { ";" } else { ":" };
            env.insert("PATH".into(), format!("{}{sep}{cur_path}", bin_dir.display()));
            vec!["-l".into()]
        }
    };
    Ok(spawn_passthrough(Path::new(&shell), &args, initial_cwd, &env))
}

#[cfg(unix)]
struct RawTerminalGuard {
    fd: libc::c_int,
    saved: libc::termios,
}

#[cfg(unix)]
impl RawTerminalGuard {
    fn enter() -> Option<Self> {
        let fd = libc::STDIN_FILENO;
        unsafe {
            let mut saved: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(fd, &mut saved) != 0 {
                return None;
            }
            let mut raw = saved;
            libc::cfmakeraw(&mut raw);
            if libc::tcsetattr(fd, libc::TCSANOW, &raw) != 0 {
                return None;
            }
            Some(Self { fd, saved })
        }
    }
}

#[cfg(unix)]
impl Drop for RawTerminalGuard {
    fn drop(&mut self) {
        unsafe {
            libc::tcsetattr(self.fd, libc::TCSANOW, &self.saved);
        }
    }
}

fn current_tty_size() -> (u16, u16) {
    #[cfg(unix)]
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0
            && ws.ws_col > 0
            && ws.ws_row > 0
        {
            return (ws.ws_col.clamp(2, 400), ws.ws_row.clamp(2, 200));
        }
    }
    (80, 24)
}

struct ActiveSshImage {
    id: String,
    mime: String,
    size: usize,
    mode: ImagePasteMode,
    offset: usize,
}

enum WrapEvent {
    StdinBytes(Vec<u8>),
    PtyBytes(Vec<u8>),
    #[cfg(unix)]
    Resize(u16, u16),
    ChildExited(i32),
    ClipboardOsc52(Vec<u8>),
    PasteKey(oneshot::Sender<MachineResult<()>>),
    PastePath(TerminalImage, oneshot::Sender<MachineResult<()>>),
    PasteDone(String, MachineResult<outpost_protocol::terminal::ImagePasteDelivery>),
}

/// Wrap one manually invoked coding harness inside an interactive SSH session.
pub async fn run_ssh_wrap(
    state: &StateDir,
    tool_arg: Option<&str>,
    user_args: &[String],
    initial_cwd: &Path,
) -> MachineResult<i32> {
    let Some(tool) = tool_arg.and_then(HarnessId::from_str_id) else {
        return Err(MachineError::bad_request(
            "Usage: outpost ssh-wrap <tool> [ARGS...]",
        ));
    };
    let adapter = get_harness(tool);
    let path_env = std::env::var("PATH").unwrap_or_default();
    let (executable, clean_path) =
        resolve_real_executable(adapter.command(), &path_env, &[ssh_bin_dir(state)]);
    let Some(executable) = executable else {
        eprintln!("{}: command not found", adapter.command());
        return Ok(127);
    };

    let base_env: BTreeMap<String, String> = std::env::vars().collect();
    let should_bypass = !ssh_bridge_enabled()
        || std::env::var("OUTPOST_SSH_WRAP_ACTIVE").is_ok()
        || std::env::var("OUTPOST_SESSION_ID").is_ok()
        || !std::io::stdin().is_terminal()
        || !std::io::stdout().is_terminal()
        || !adapter.is_interactive_invocation(user_args);

    if should_bypass {
        let mut bypass_env = base_env;
        bypass_env.insert("PATH".into(), clean_path);
        return Ok(spawn_passthrough(&executable, user_args, initial_cwd, &bypass_env));
    }

    state.ensure_private()?;
    let enrolled = read_installation(state).ok().flatten().is_some();
    let (argv, mut agent_env) = prepare_ssh_wrap_launch(
        state,
        tool,
        user_args,
        initial_cwd,
        &base_env,
        enrolled,
        &clean_path,
    )
    .await;

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<WrapEvent>();

    let image_strategy = adapter.definition().image_paste;
    let clipboard: Option<Arc<TerminalClipboard>> = if image_strategy == HarnessImagePaste::Clipboard
    {
        let tx = ev_tx.clone();
        let on_copy: Arc<dyn Fn(Vec<u8>) + Send + Sync> = Arc::new(move |osc52| {
            let _ = tx.send(WrapEvent::ClipboardOsc52(osc52));
        });
        TerminalClipboard::open(state, agent_env.get("PATH").map(String::as_str), Some(on_copy))
            .await
            .map(Arc::new)
    } else {
        None
    };
    if let Some(ref cb) = clipboard {
        configure_clipboard_env(&mut agent_env, cb.x11_env());
    }

    let (cols, rows) = current_tty_size();
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
        .map_err(|e| MachineError::internal(format!("Could not open SSH wrapper PTY: {e}")))?;

    let mut cmd = CommandBuilder::new(&executable);
    for arg in &argv {
        cmd.arg(arg);
    }
    cmd.cwd(initial_cwd);
    cmd.env_clear();
    for (k, v) in &agent_env {
        cmd.env(k, v);
    }

    let mut pty_reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| MachineError::internal(e.to_string()))?;
    let mut pty_writer = pair
        .master
        .take_writer()
        .map_err(|e| MachineError::internal(e.to_string()))?;
    let mut child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| MachineError::internal(e.to_string()))?;
    drop(pair.slave);
    let child_killer = child.clone_killer();
    let _pty_master = pair.master;

    // Enter raw mode on stdin (automatically restored when guard drops).
    #[cfg(unix)]
    let _raw_guard = RawTerminalGuard::enter();

    let (pty_tx, pty_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(512);
    std::thread::spawn(move || {
        for bytes in pty_rx {
            if pty_writer.write_all(&bytes).and_then(|_| pty_writer.flush()).is_err() {
                break;
            }
        }
    });

    let pr_tx = ev_tx.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 16 * 1024];
        loop {
            match pty_reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if pr_tx.send(WrapEvent::PtyBytes(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });

    let cw_tx = ev_tx.clone();
    std::thread::spawn(move || {
        let code = child
            .wait()
            .map(|s| s.exit_code() as i32)
            .unwrap_or(1);
        let _ = cw_tx.send(WrapEvent::ChildExited(code));
    });

    let stdin_done = Arc::new(AtomicBool::new(false));
    let st_tx = ev_tx.clone();
    let st_done = stdin_done.clone();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = [0u8; 4096];
        while !st_done.load(Ordering::Relaxed) {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if st_tx.send(WrapEvent::StdinBytes(buf[..n].to_vec())).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });

    // SIGWINCH resize forwarding + SIGTERM/SIGHUP forwarding on Unix.
    #[cfg(unix)]
    {
        let rw_tx = ev_tx.clone();
        tokio::spawn(async move {
            if let Ok(mut sigwinch) =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())
            {
                while sigwinch.recv().await.is_some() {
                    let (c, r) = current_tty_size();
                    if rw_tx.send(WrapEvent::Resize(c, r)).is_err() {
                        break;
                    }
                }
            }
        });
        let mut killer = child_killer;
        tokio::spawn(async move {
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            let mut sighup =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();
            tokio::select! {
                _ = async {
                    if let Some(ref mut s) = sigterm { s.recv().await; }
                    else { std::future::pending::<()>().await; }
                } => { let _ = killer.kill(); }
                _ = async {
                    if let Some(ref mut s) = sighup { s.recv().await; }
                    else { std::future::pending::<()>().await; }
                } => { let _ = killer.kill(); }
            }
        });
    }
    #[cfg(not(unix))]
    let _ = child_killer;

    let session_nonce = Uuid::new_v4().simple().to_string();
    let write_outer = |bytes: &[u8]| {
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(bytes);
        let _ = stdout.flush();
    };
    let send_bridge = |msg: &SshRemoteMessage| {
        let encoded = encode_ssh_bridge_osc(msg, false);
        write_outer(encoded.as_bytes());
    };

    send_bridge(&SshRemoteMessage::Ready {
        v: 1,
        session: session_nonce.clone(),
        tool,
        clipboard: clipboard.is_some(),
    });

    let mut sequences = Sequences::default();
    let mut osc7501 = Osc7501Scanner::default();
    let mut input_scanner = SshBridgeInputScanner::default();
    let mut images = TerminalImages::default();
    let mut active_img: Option<ActiveSshImage> = None;
    let mut bracketed_paste = false;
    let mut exit_code = 0;

    while let Some(ev) = ev_rx.recv().await {
        match ev {
            WrapEvent::ChildExited(code) => {
                exit_code = code;
                break;
            }
            #[cfg(unix)]
            WrapEvent::Resize(c, r) => {
                let _ = _pty_master.resize(PtySize {
                    rows: r,
                    cols: c,
                    pixel_width: 0,
                    pixel_height: 0,
                });
            }
            WrapEvent::ClipboardOsc52(bytes) => {
                write_outer(&bytes);
            }
            WrapEvent::PtyBytes(raw) => {
                let complete = sequences.feed(&raw);
                if complete.is_empty() {
                    continue;
                }
                let on_idx = complete.rfind("\x1b[?2004h");
                let off_idx = complete.rfind("\x1b[?2004l");
                match (on_idx, off_idx) {
                    (Some(a), Some(b)) => bracketed_paste = a > b,
                    (Some(_), None) => bracketed_paste = true,
                    (None, Some(_)) => bracketed_paste = false,
                    (None, None) => {}
                }
                match osc7501.scan_ordered(complete.as_bytes()) {
                    None => write_outer(complete.as_bytes()),
                    Some(segments) => {
                        let mut out = Vec::new();
                        for seg in segments {
                            match seg {
                                Osc7501Segment::Bytes(b) => out.extend_from_slice(&b),
                                Osc7501Segment::Event(Osc7501Event::Query { bel }) => {
                                    let _ = pty_tx.try_send(format_query_reply(bel));
                                }
                                Osc7501Segment::Event(Osc7501Event::Report(report)) => {
                                    out.extend_from_slice(&format_program_status_report(&report, false));
                                }
                            }
                        }
                        if !out.is_empty() {
                            write_outer(&out);
                        }
                    }
                }
            }
            WrapEvent::StdinBytes(chunk) => {
                let (passthrough, messages) = input_scanner.scan(&chunk);
                if !passthrough.is_empty() {
                    let _ = pty_tx.try_send(passthrough);
                }
                for msg in messages {
                    match msg {
                        SshDesktopMessage::ImgCancel { id, .. } => {
                            if active_img.as_ref().is_some_and(|a| a.id == id) {
                                active_img = None;
                                images.close();
                            }
                        }
                        SshDesktopMessage::ImgBegin { session, id, mime, size, mode, .. } => {
                            if session != session_nonce {
                                continue;
                            }
                            images.close();
                            active_img = Some(ActiveSshImage {
                                id: id.clone(),
                                mime: mime.as_str().to_owned(),
                                size,
                                mode,
                                offset: 0,
                            });
                            send_bridge(&SshRemoteMessage::ImgAck {
                                v: 1,
                                id,
                                next: 0,
                                chunk_size: Some(SSH_IMAGE_CHUNK_BYTES),
                            });
                        }
                        SshDesktopMessage::ImgData { id, offset, data, .. } => {
                            let Some(mut cur) = active_img.take() else {
                                continue;
                            };
                            if cur.id != id {
                                active_img = Some(cur);
                                continue;
                            }
                            if offset != cur.offset {
                                images.close();
                                send_bridge(&SshRemoteMessage::ImgDone {
                                    v: 1,
                                    id,
                                    ok: false,
                                    delivery: None,
                                    message: Some("Image transfer out of order.".into()),
                                });
                                continue;
                            }
                            let decoded = STANDARD.decode(data.as_bytes());
                            match decoded.and_then(|bytes| {
                                images
                                    .write_bytes(&cur.id, &cur.mime, cur.size, offset, &bytes)
                                    .map(|()| bytes.len())
                                    .map_err(|_| base64::DecodeError::InvalidLength(0))
                            }) {
                                Err(_) => {
                                    images.close();
                                    send_bridge(&SshRemoteMessage::ImgDone {
                                        v: 1,
                                        id: cur.id,
                                        ok: false,
                                        delivery: None,
                                        message: Some("Invalid image chunk.".into()),
                                    });
                                }
                                Ok(n) => {
                                    cur.offset += n;
                                    send_bridge(&SshRemoteMessage::ImgAck {
                                        v: 1,
                                        id: cur.id.clone(),
                                        next: cur.offset,
                                        chunk_size: None,
                                    });
                                    if cur.offset == cur.size {
                                        match images.take_ready(&cur.id) {
                                            Err(err) => {
                                                send_bridge(&SshRemoteMessage::ImgDone {
                                                    v: 1,
                                                    id: cur.id,
                                                    ok: false,
                                                    delivery: None,
                                                    message: Some(err.message),
                                                });
                                            }
                                            Ok((img, guard)) => {
                                                let cb = clipboard.clone();
                                                let mode = cur.mode;
                                                let done_id = cur.id;
                                                let tx_key = ev_tx.clone();
                                                let tx_path = ev_tx.clone();
                                                let tx_done = ev_tx.clone();
                                                tokio::spawn(async move {
                                                    let _keep = guard;
                                                    let res = paste_terminal_image(
                                                        &img,
                                                        mode,
                                                        image_strategy,
                                                        || false,
                                                        || false,
                                                        cb.as_deref(),
                                                        move || {
                                                            let (rtx, rrx) = oneshot::channel();
                                                            let _ = tx_key.send(WrapEvent::PasteKey(rtx));
                                                            rrx.blocking_recv().unwrap_or_else(|_| {
                                                                Err(MachineError::conflict("The coding tool exited."))
                                                            })
                                                        },
                                                        move |i| {
                                                            let (rtx, rrx) = oneshot::channel();
                                                            let _ = tx_path.send(WrapEvent::PastePath(i.clone(), rtx));
                                                            tokio::task::block_in_place(|| {
                                                                rrx.blocking_recv().unwrap_or_else(|_| {
                                                                    Err(MachineError::conflict("The coding tool exited."))
                                                                })
                                                            })
                                                        },
                                                    )
                                                    .await;
                                                    let _ = tx_done.send(WrapEvent::PasteDone(done_id, res));
                                                });
                                            }
                                        }
                                    } else {
                                        active_img = Some(cur);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            WrapEvent::PasteKey(reply) => {
                let _ = pty_tx.try_send(vec![0x16]);
                let _ = reply.send(Ok(()));
            }
            WrapEvent::PastePath(img, reply) => {
                let dir = state.path("clipboard/ssh");
                let res = save_image_in_dir(&dir, img.mime, &img.bytes).map(|p| {
                    let s = p.to_string_lossy().into_owned();
                    let payload = if bracketed_paste {
                        format!("\x1b[200~{s}\x1b[201~").into_bytes()
                    } else {
                        s.into_bytes()
                    };
                    let _ = pty_tx.try_send(payload);
                });
                let _ = reply.send(res);
            }
            WrapEvent::PasteDone(id, res) => {
                images.finish_paste();
                match res {
                    Ok(delivery) => send_bridge(&SshRemoteMessage::ImgDone {
                        v: 1,
                        id,
                        ok: true,
                        delivery: Some(delivery),
                        message: None,
                    }),
                    Err(err) => send_bridge(&SshRemoteMessage::ImgDone {
                        v: 1,
                        id,
                        ok: false,
                        delivery: None,
                        message: Some(err.message),
                    }),
                }
            }
        }
    }

    stdin_done.store(true, Ordering::Relaxed);
    images.close();
    if let Some(cb) = clipboard {
        cb.close();
    }
    send_bridge(&SshRemoteMessage::Bye { v: 1, session: session_nonce });
    let clear = ProgramStatusReport {
        state: ProgramStatusState::Clear,
        id: None,
        app: None,
        kind: None,
        progress: None,
        title: None,
        msg: None,
    };
    write_outer(&format_program_status_report(&clear, false));
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_init_files_generate_clean_bash_zsh_fish_hooks() {
        let files = build_shell_init_files(Path::new("/home/u/.outpost/bin/outpost-terminal"), Path::new("/home/u/.outpost/ssh-bin"));
        assert!(files.contains_key("bash.rc"));
        assert!(files.contains_key("zsh/.zshrc"));
        assert!(files.contains_key("fish/vendor_conf.d/outpost-ssh.fish"));
        assert!(files["bash.rc"].contains("ssh-wrap 'claude'"));
        assert!(files["zsh/.zshrc"].contains("precmd_functions+=(__outpost_ssh_prompt)"));
        assert!(files["fish/vendor_conf.d/outpost-ssh.fish"].contains("fish_add_path"));
    }

    #[test]
    fn resolve_real_executable_strips_excluded_wrapper_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let shim_dir = tmp.path().join("shim");
        let real_dir = tmp.path().join("real");
        std::fs::create_dir_all(&shim_dir).unwrap();
        std::fs::create_dir_all(&real_dir).unwrap();
        let shim = shim_dir.join("mytool");
        let real = real_dir.join("mytool");
        std::fs::write(&shim, "#!/bin/sh\n").unwrap();
        std::fs::write(&real, "#!/bin/sh\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
            std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path_env = format!("{}:{}", shim_dir.display(), real_dir.display());
        let (found, clean) = resolve_real_executable("mytool", &path_env, &[shim_dir]);
        assert_eq!(found.as_deref(), Some(real.as_path()));
        assert!(!clean.contains("shim"));
    }
}
