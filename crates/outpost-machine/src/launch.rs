//! Preparing and launching a session's detached `serve` (terminal PTY) or `chat-serve` (ACP) daemon.

use crate::db::{MachineDb, StoredSession};
use crate::drivers::driver_status;
use crate::error::{MachineError, MachineResult};
use crate::harnesses::{
    get_harness, Harness, LaunchContext, LaunchMcpServer, ProviderLaunch, StdioLaunchServer,
};
use crate::installation::install_helper_scripts;
use crate::providers::{resolve_provider_tls_env, session_provider};
use crate::proxies::session_proxy;
use crate::sessions::switch_conversation_in_list;
#[cfg(unix)]
use crate::ssh_bridge::install_ssh_helpers;
#[cfg(unix)]
use crate::state::{shell_join, shell_quote};
use crate::state::{ensure_private_dir, validate_shell_args, which, StateDir};
use outpost_protocol::harness::{args_select_session, DriverKind};
use outpost_protocol::session::McpServer;
use outpost_protocol::terminal::Scrollback;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;

/// Launch payload piped on stdin to `outpost-terminal serve`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalServeConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrollback: Option<Scrollback>,
    pub socket: String,
    pub session: String,
    pub revision: u64,
    pub conversation: String,
    pub command: Vec<String>,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub cols: u16,
    pub rows: u16,
    pub proxy: Option<String>,
}

/// Launch payload piped on stdin to `outpost-terminal chat-serve`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatServeConfig {
    pub socket: String,
    pub session: String,
    pub revision: u64,
    pub command: Vec<String>,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub resume: Option<String>,
    pub mcp_servers: Vec<Value>,
    pub instructions: Option<String>,
    #[serde(default)]
    pub instructions_configured: bool,
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    pub mode: Option<String>,
    pub proxy: Option<String>,
}

pub struct PreparedLaunch {
    pub adapter: &'static dyn Harness,
    pub launch: LaunchContext,
    pub provider_config: ProviderLaunch,
}

fn binding_env(state: &StateDir, session: &StoredSession, driver: DriverKind) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("OUTPOST_SESSION_ID".into(), session.id.clone());
    map.insert(
        "OUTPOST_STATE_DIRECTORY".into(),
        state.root().to_string_lossy().into_owned(),
    );
    map.insert(
        "OUTPOST_DRIVER".into(),
        match driver {
            DriverKind::Terminal => "terminal".into(),
            DriverKind::Chat => "chat".into(),
        },
    );
    map
}

fn outpost_mcp_server(
    state: &StateDir,
    session: &StoredSession,
    driver: DriverKind,
) -> StdioLaunchServer {
    StdioLaunchServer {
        name: "outpost".into(),
        command: state.executable_path().to_string_lossy().into_owned(),
        args: vec!["mcp".into()],
        env: binding_env(state, session, driver),
    }
}

fn session_mcp_servers(session: &StoredSession) -> Vec<LaunchMcpServer> {
    session
        .config
        .launch
        .mcp_servers
        .iter()
        .map(|(name, server)| match server {
            McpServer::Http(h) => LaunchMcpServer::Http {
                name: name.clone(),
                url: h.url.clone(),
                headers: h.headers.clone().unwrap_or_default(),
            },
            McpServer::Stdio(s) => LaunchMcpServer::Stdio(StdioLaunchServer {
                name: name.clone(),
                command: s.command.clone(),
                args: s.args.clone().unwrap_or_default(),
                env: s.env.clone().unwrap_or_default(),
            }),
        })
        .collect()
}

fn base_environment_for(session: &StoredSession) -> BTreeMap<String, String> {
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    env.remove("TMUX");
    env.remove("TMUX_PANE");
    // Never inherit an outer Outpost session's image protocol choice; each session picks its own
    // default (Kitty for Kimi, iTerm2 otherwise) unless explicitly overridden in session launch env.
    env.remove("PI_IMAGE_PROTOCOL");
    env.remove("PI_FORCE_IMAGE_PROTOCOL");
    #[cfg(windows)]
    {
        if let Some(alt_key) = env
            .keys()
            .find(|k| k.eq_ignore_ascii_case("PATH") && k.as_str() != "PATH")
            .cloned()
            && let Some(val) = env.remove(&alt_key)
        {
            env.insert("PATH".into(), val);
        }
    }
    for (k, v) in &session.config.launch.env {
        env.insert(k.clone(), v.clone());
    }
    for (k, v) in &session.storage {
        env.insert(k.clone(), v.clone());
    }
    env
}

fn apply_provider_env(
    env: &mut BTreeMap<String, String>,
    provider_config: &ProviderLaunch,
    include_chat_env: bool,
) {
    for key in &provider_config.unset {
        #[cfg(windows)]
        {
            let matching: Vec<String> = env
                .keys()
                .filter(|k| k.eq_ignore_ascii_case(key))
                .cloned()
                .collect();
            for m in matching {
                env.remove(&m);
            }
        }
        #[cfg(not(windows))]
        {
            env.remove(key);
        }
    }
    for (k, v) in &provider_config.env {
        env.insert(k.clone(), v.clone());
    }
    if include_chat_env {
        for (k, v) in &provider_config.chat_env {
            env.insert(k.clone(), v.clone());
        }
    }
}

/// Resolve the full environment (base env + session env + storage + optional provider/TLS env)
/// for harnesses whose `create()` spawns the coding tool.
pub(crate) async fn create_environment_for(
    state: &StateDir,
    session: &StoredSession,
    adapter: &'static dyn Harness,
    executable: &Path,
) -> MachineResult<BTreeMap<String, String>> {
    let mut env = base_environment_for(session);
    if !adapter.create_uses_provider_env() {
        return Ok(env);
    }
    let Some(ref pid) = session.config.launch.provider else {
        return Ok(env);
    };
    let prov = session_provider(state, pid)?;
    let launch = LaunchContext {
        state: state.clone(),
        session: session.clone(),
        conversation: String::new(),
        executable: executable.to_path_buf(),
        environment: env.clone(),
        outpost: outpost_mcp_server(state, session, DriverKind::Terminal),
        servers: session_mcp_servers(session),
        hook: vec![
            state.executable_path().to_string_lossy().into_owned(),
            "hook".into(),
        ],
        provider: Some(prov.clone()),
    };
    let mut provider_config = adapter.provider(&launch, &prov).await?;
    if prov.skip_tls_verify {
        let mut merged = resolve_provider_tls_env(state, &prov).await;
        for (k, v) in provider_config.env {
            merged.insert(k, v);
        }
        provider_config.env = merged;
    }
    apply_provider_env(&mut env, &provider_config, true);
    Ok(env)
}

pub async fn prepare(
    state: &StateDir,
    session: &StoredSession,
    driver: DriverKind,
) -> MachineResult<PreparedLaunch> {
    if !Path::new(&session.root_dir).is_dir() {
        return Err(MachineError::conflict(
            "Session root directory no longer exists",
        ));
    }
    let active = session.current_conversation();
    if let Some(moved_id) = active.and_then(|c| c.moved_to.as_deref()) {
        let owner_name = MachineDb::open(state)
            .ok()
            .and_then(|db| db.get_session(moved_id).ok().flatten())
            .map(|s| s.name)
            .unwrap_or_else(|| "another session".into());
        return Err(MachineError::conflict(format!(
            "This conversation moved to {owner_name}. Choose what to resume in this session."
        )));
    }
    let adapter = get_harness(session.tool);
    if let Some(ref proxy_id) = session.config.launch.proxy {
        let _ = session_proxy(state, proxy_id)?;
    }
    let provider = match session.config.launch.provider {
        Some(ref pid) => Some(session_provider(state, pid)?),
        None => None,
    };
    let environment = base_environment_for(session);
    let executable = which(adapter.command(), environment.get("PATH").map(String::as_str))
        .ok_or_else(|| {
            MachineError::conflict(format!(
                "{} is not on the login PATH. Check Software on the machine page and your shell startup files.",
                adapter.command()
            ))
        })?;

    install_helper_scripts(state)?;
    #[cfg(unix)]
    let _ = install_ssh_helpers(state);

    let conversation = active.map(|c| c.id.clone()).unwrap_or_default();
    let mut launch_env = environment;
    for (k, v) in binding_env(state, session, driver) {
        launch_env.insert(k, v);
    }

    let mut launch = LaunchContext {
        state: state.clone(),
        session: session.clone(),
        conversation,
        executable,
        environment: launch_env,
        outpost: outpost_mcp_server(state, session, driver),
        servers: session_mcp_servers(session),
        hook: vec![
            state.executable_path().to_string_lossy().into_owned(),
            "hook".into(),
        ],
        provider: provider.clone(),
    };

    let mut provider_config = if let Some(ref prov) = provider {
        adapter.provider(&launch, prov).await?
    } else {
        ProviderLaunch::default()
    };
    if let Some(ref prov) = provider
        && prov.skip_tls_verify
    {
        let tls_env = resolve_provider_tls_env(state, prov).await;
        let mut merged = tls_env;
        for (k, v) in provider_config.env {
            merged.insert(k, v);
        }
        provider_config.env = merged;
    }
    apply_provider_env(&mut launch.environment, &provider_config, false);

    if launch.conversation.is_empty()
        && driver == DriverKind::Terminal
        && !args_select_session(session.tool, &session.config.launch.args)
    {
        let mut create_env = launch.environment.clone();
        if adapter.create_uses_provider_env() {
            for (k, v) in &provider_config.chat_env {
                create_env.insert(k.clone(), v.clone());
            }
        }
        if let Some(created) = adapter
            .create(&session.root_dir, &create_env, &launch.executable)
            .await?
        {
            launch.conversation = created.clone();
            let _reg = state.lock("registry", Duration::from_secs(15)).await?;
            let mut db = MachineDb::open(state)?;
            let mut all = db.list_sessions()?;
            if switch_conversation_in_list(&mut all, &session.id, &created, false)? {
                db.save_sessions_atomic(&all)?;
            }
        }
    }

    adapter.configure_launch(&mut launch, driver)?;
    Ok(PreparedLaunch { adapter, launch, provider_config })
}

#[cfg(unix)]
fn build_posix_launch_script(
    state: &StateDir,
    adapter: &dyn Harness,
    launch: &LaunchContext,
    options: &[String],
    provider_config: &ProviderLaunch,
) -> String {
    let mut cmd_args = options.to_vec();
    if !launch.conversation.is_empty() {
        cmd_args.extend(adapter.resume(&launch.session, &launch.conversation));
    }

    let mut lines = vec![
        format!("cd -- {}", shell_quote(&launch.session.root_dir)),
        format!(
            "export PATH={}:\"$PATH\"",
            shell_quote(&state.path("bin").to_string_lossy())
        ),
        format!(
            "export -- COLORTERM=truecolor BROWSER={}",
            shell_quote(&state.path("bin/outpost-browser").to_string_lossy())
        ),
    ];
    if !provider_config.unset.is_empty() {
        lines.push(format!("unset -- {}", provider_config.unset.join(" ")));
    }
    lines.push(format!(
        "launch_coding_tool() {{\nexec {} {} \"$@\"\n}}",
        shell_quote(&launch.executable.to_string_lossy()),
        shell_join(&cmd_args),
    ));
    lines.push(format!("launch_coding_tool {}", launch.session.config.launch.args));
    lines.join(" &&\n")
}

/// Spawn a detached `outpost-terminal <role>` daemon piping its JSON config on stdin.
async fn spawn_detached_daemon<T: Serialize, F, Fut>(
    state: &StateDir,
    role: &str,
    config: &T,
    log_rel: &str,
    ready: F,
    failure_prefix: &str,
) -> MachineResult<()>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let logs_dir = state.path("logs");
    ensure_private_dir(&logs_dir)?;
    let log_path = state.path(log_rel);
    let mut log_opts = OpenOptions::new();
    log_opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    log_opts.mode(0o600);
    let log_stdout = log_opts.open(&log_path)?;
    let log_stderr = log_stdout.try_clone()?;

    let payload = serde_json::to_vec(config)?;
    let exe = state.executable_path();
    let mut cmd = Command::new(&exe);
    cmd.arg(role)
        .stdin(Stdio::piped())
        .stdout(Stdio::from(log_stdout))
        .stderr(Stdio::from(log_stderr));

    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS | CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().map_err(|e| {
        MachineError::internal(format!("{failure_prefix}: failed to spawn {role}: {e}"))
    })?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&payload);
    }

    for _ in 0..200 {
        if ready().await {
            return Ok(());
        }
        if let Ok(Some(_)) = child.try_wait() {
            let content = std::fs::read_to_string(&log_path).unwrap_or_default();
            let lines: Vec<&str> = content.lines().filter(|l| !l.is_empty()).collect();
            let own = lines.iter().rev().find(|l| l.starts_with("outpost: "));
            let detail = if let Some(o) = own {
                o[9..].to_owned()
            } else {
                let tail = lines
                    .iter()
                    .rev()
                    .take(3)
                    .copied()
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect::<Vec<_>>()
                    .join(" ");
                tail.chars()
                    .rev()
                    .take(2000)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect()
            };
            return Err(MachineError::conflict(format!("{failure_prefix}: {detail}")));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let _ = child.kill();
    let _ = child.wait();
    Err(MachineError::conflict(format!(
        "{failure_prefix}: it did not become ready. Open Software on the machine page to reinstall Outpost machine service."
    )))
}

/// A non-interactive launcher may disable colors for its own output. Only an
/// explicit session setting should disable them in an Outpost terminal.
pub(crate) fn configure_terminal_colors(
    env: &mut BTreeMap<String, String>,
    explicit_no_color: bool,
) {
    env.insert("COLORTERM".into(), "truecolor".into());
    if !explicit_no_color {
        env.remove("NO_COLOR");
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn build_windows_launch_command(
    executable: &Path,
    base_args: &[String],
    extra: &str,
) -> Result<Vec<String>, String> {
    let mut all_args = base_args.to_vec();
    let trimmed = extra.trim();
    if !trimmed.is_empty() {
        all_args.extend(crate::state::split_windows_args(trimmed)?);
    }
    let (prog, argv) = crate::processes::platform_command(executable, &all_args);
    let mut full = Vec::with_capacity(argv.len() + 1);
    full.push(prog.to_string_lossy().into_owned());
    full.extend(argv);
    Ok(full)
}

pub async fn start_terminal(
    state: &StateDir,
    session: &StoredSession,
    cols: u16,
    rows: u16,
    scrollback: Option<Scrollback>,
) -> MachineResult<()> {
    let PreparedLaunch { adapter, launch, provider_config } =
        prepare(state, session, DriverKind::Terminal).await?;
    if !adapter.terminal() {
        return Err(MachineError::conflict(
            "This coding tool has no terminal interface. Open this session in Outpost Chat.",
        ));
    }

    if validate_shell_args(&session.config.launch.args, None).is_some() {
        return Err(MachineError::conflict(
            "The session arguments are not valid shell syntax. Edit the session to fix them.",
        ));
    }

    let mut options = adapter.mcp(&launch).await?;
    options.extend(adapter.settings(&launch));
    options.extend(provider_config.args.iter().cloned());
    if let Ok(hooks) = adapter.hooks(&launch).await {
        options.extend(hooks);
    }

    ensure_private_dir(&state.path("terminals"))?;
    let sock_rel = StateDir::terminal_socket_rel(&session.id);
    let _ = std::fs::remove_file(state.path(&sock_rel));

    let mut env = BTreeMap::new();
    env.insert(
        "PI_IMAGE_PROTOCOL".into(),
        if session.tool == outpost_protocol::harness::HarnessId::Kimi {
            "kitty".into()
        } else {
            "iterm2".into()
        },
    );
    env.insert("PI_FORCE_IMAGE_PROTOCOL".into(), "iterm2".into());
    // Pass credentials and MCP configuration through the PTY environment only.
    // Re-exporting them in the shell command would expose them in process listings.
    env.extend(launch.environment.clone());
    for (key, value) in adapter.terminal_environment(&launch) {
        if !session.config.launch.env.contains_key(&key) && !provider_config.env.contains_key(&key) {
            env.insert(key, value);
        }
    }
    env.insert("TERM".into(), "xterm-256color".into());
    configure_terminal_colors(&mut env, session.config.launch.env.contains_key("NO_COLOR"));

    #[cfg(unix)]
    let command = {
        let bash = which("bash", launch.environment.get("PATH").map(String::as_str)).ok_or_else(
            || {
                MachineError::conflict(
                    "Bash is missing on this machine. Ask an administrator to install it.",
                )
            },
        )?;
        let script = build_posix_launch_script(state, adapter, &launch, &options, &provider_config);
        vec![bash.to_string_lossy().into_owned(), "-c".into(), script]
    };

    #[cfg(windows)]
    let command = {
        let path_val = format!(
            "{};{}",
            state.path("bin").to_string_lossy(),
            launch.environment.get("PATH").map(String::as_str).unwrap_or("")
        );
        env.insert("PATH".into(), path_val);
        env.insert(
            "BROWSER".into(),
            state.path("bin/outpost-browser.cmd").to_string_lossy().into_owned(),
        );
        let mut all_args = options;
        if !launch.conversation.is_empty() {
            all_args.extend(adapter.resume(&launch.session, &launch.conversation));
        }
        build_windows_launch_command(&launch.executable, &all_args, &session.config.launch.args)
            .map_err(|err| {
                MachineError::conflict(format!(
                    "The session arguments are not valid shell syntax: {err}"
                ))
            })?
    };

    let config = TerminalServeConfig {
        scrollback,
        socket: sock_rel,
        session: session.id.clone(),
        revision: session.config.revision,
        conversation: launch.conversation,
        command,
        cwd: session.root_dir.clone(),
        env,
        cols,
        rows,
        proxy: session.config.launch.proxy.clone(),
    };

    let sid = session.id.clone();
    spawn_detached_daemon(
        state,
        "serve",
        &config,
        &format!("logs/{}.log", session.id),
        || {
            let st = state.clone();
            let sid = sid.clone();
            async move { driver_status(&st, &sid).await.ok().is_some_and(|d| d.terminal.is_some()) }
        },
        "The terminal could not start",
    )
    .await
}

pub async fn start_chat(state: &StateDir, session: &StoredSession) -> MachineResult<()> {
    let PreparedLaunch { adapter, launch, provider_config } =
        prepare(state, session, DriverKind::Chat).await?;
    let chat = adapter.chat(state, &launch.executable, Some(&launch))?;
    ensure_private_dir(&state.path("chats"))?;
    let sock_rel = StateDir::chat_socket_rel(&session.id);
    let _ = std::fs::remove_file(state.path(&sock_rel));

    let mut command = chat.command;
    command.extend(provider_config.chat_args.iter().cloned());

    let mut env = launch.environment.clone();
    for (k, v) in chat.env {
        env.insert(k, v);
    }
    for (k, v) in provider_config.chat_env {
        env.insert(k, v);
    }
    let sep = if cfg!(windows) { ";" } else { ":" };
    let path_val = format!(
        "{}{sep}{}",
        state.path("bin").to_string_lossy(),
        launch.environment.get("PATH").map(String::as_str).unwrap_or("")
    );
    env.insert("PATH".into(), path_val);

    let resume = if !launch.conversation.is_empty()
        && adapter.chat_resumable(&launch.session, &launch.conversation)
    {
        Some(launch.conversation.clone())
    } else {
        None
    };

    let model = match provider_config.chat_model {
        Some(override_m) => override_m,
        None => session
            .config
            .launch
            .model
            .clone()
            .or_else(|| launch.provider.as_ref().and_then(|p| p.model.clone())),
    };

    let config = ChatServeConfig {
        socket: sock_rel,
        session: session.id.clone(),
        revision: session.config.revision,
        command,
        cwd: session.root_dir.clone(),
        env,
        resume,
        mcp_servers: adapter.chat_servers(&launch).await?,
        instructions: session.config.launch.instructions.clone(),
        instructions_configured: session.tool == outpost_protocol::harness::HarnessId::Opencode,
        model,
        reasoning_effort: session.config.launch.reasoning_effort.clone(),
        mode: session.config.launch.mode.clone(),
        proxy: session.config.launch.proxy.clone(),
    };

    let sid = session.id.clone();
    spawn_detached_daemon(
        state,
        "chat-serve",
        &config,
        &format!("logs/{}.chat.log", session.id),
        || {
            let st = state.clone();
            let sid = sid.clone();
            async move { driver_status(&st, &sid).await.ok().is_some_and(|d| d.chat.is_some()) }
        },
        "The chat could not start",
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_drops_inherited_no_color_but_keeps_session_opt_out() {
        let mut env = BTreeMap::from([("NO_COLOR".into(), "1".into())]);
        configure_terminal_colors(&mut env, false);
        assert!(!env.contains_key("NO_COLOR"));
        assert_eq!(env["COLORTERM"], "truecolor");

        env.insert("NO_COLOR".into(), "1".into());
        configure_terminal_colors(&mut env, true);
        assert_eq!(env["NO_COLOR"], "1");
    }

    #[test]
    fn windows_launch_command_spawns_directly_without_powershell_mangling_json() {
        let exe = Path::new(r"C:\Users\ke-wang\.local\bin\claude.exe");
        let settings = r#"{"hooks":{"SessionStart":[{"hooks":[{"command":"\"C:\\Users\\ke-wang\\.outpost\\bin\\outpost-terminal.exe\" hook","timeout":2,"type":"command"}]}]}}"#;
        let mcp = r#"{"mcpServers":{"outpost":{"command":"C:\\Users\\ke-wang\\.outpost\\bin\\outpost-terminal.exe","args":["mcp"]}}}"#;
        let base = vec![
            "--mcp-config".into(),
            mcp.into(),
            "--settings".into(),
            settings.into(),
            "--session-id".into(),
            "e773b505-a840-4558-b3a8-5a879bc194a7".into(),
        ];

        let cmd = build_windows_launch_command(
            exe,
            &base,
            r#"--dangerously-skip-permissions --add-dir "C:\Users\ke-wang\My Dir""#,
        )
        .unwrap();

        assert_eq!(cmd[0], r"C:\Users\ke-wang\.local\bin\claude.exe");
        assert!(!cmd[0].eq_ignore_ascii_case("powershell.exe"));
        assert_eq!(cmd[2], mcp);
        assert_eq!(cmd[4], settings);
        assert_eq!(
            &cmd[7..],
            &[
                "--dangerously-skip-permissions".to_string(),
                "--add-dir".to_string(),
                r"C:\Users\ke-wang\My Dir".to_string(),
            ]
        );
        assert!(build_windows_launch_command(exe, &base, r#"--flag "unclosed"#).is_err());
    }
}
