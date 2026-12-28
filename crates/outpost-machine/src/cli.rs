//! Machine CLI (`outpost new`, `outpost ls`, `outpost attach`, `outpost install-cli`)
//! and optional `~/.local/bin/outpost` symlink management.

use crate::db::{InstallationMode, MachineDb, StoredSession};
use crate::error::{MachineError, MachineResult};
use crate::installation::{install_helper_scripts, read_installation};
use crate::providers::list_providers;
use crate::proxies::list_proxies;
use crate::sessions::{create_session, list_sessions};
use crate::state::{
    expand_home_path, home_dir, shell_quote, which, write_file_atomic, StateDir,
};
use crate::tui::{run_new_session_tui, FieldId, NewSessionDraft, TuiOptions};
use outpost_protocol::harness::HarnessId;
use outpost_protocol::osc::{encode_open_session_osc, OpenSessionRequest};
use outpost_protocol::provider::{
    provider_compatibility_warning, provider_model_warning, provider_supports_tool, ProviderView,
};
use outpost_protocol::proxy::ProxyView;
use outpost_protocol::session::{McpServer, SessionInput, SessionStatus};
use outpost_protocol::validate::is_valid_env_name;
use std::collections::{BTreeMap, HashSet};
#[cfg(unix)]
use std::fs::OpenOptions;
use std::fs;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

fn new_usage() -> String {
    let tools = HarnessId::ALL
        .iter()
        .map(|h| h.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "\
Usage: outpost new [DIR] [OPTIONS]
   or: outpost <DIR> [OPTIONS]   (e.g. outpost .)

Create an Outpost session on this machine and open it in Outpost.
Without --yes (in a TTY), launches an interactive terminal UI pre-filled with
sensible defaults and the current directory.

Options:
  -d, --dir <PATH>           Project directory (default: current directory)
  -n, --name <NAME>          Session name (default: directory basename)
  -t, --tool <TOOL>          Coding tool ({tools})
      --provider <PROVIDER>  3rd-party provider (name, ID, or \"default\")
      --proxy <PROXY>        Network proxy (name, ID, or \"direct\")
      --create-dir           Create directory if it does not exist
      --no-create-dir        Do not create directory if missing
      --copy-from <SESSION>  Copy settings from an existing session (name or ID)
  -i, --instructions <TEXT>  Session instructions
  -m, --model <MODEL>            Model name override
      --context-window <N>       Max context window override (e.g. 200k, 500K, 1M)
      --reasoning-effort <LEVEL> Reasoning effort override (e.g. low, medium, high, xhigh, max)
      --mode <MODE>              Agent mode for Outpost Chat
  -a, --args <ARGS>          Extra CLI arguments (Bash syntax)
  -e, --env <KEY=VALUE>      Environment variable (repeatable)
      --mcp <JSON|@FILE>     MCP servers JSON object or @path/to/file.json
  -y, --yes                  Create non-interactively without the TUI
      --no-open              Do not send auto-open escape sequence to terminal
      --json                 Print created session as JSON
  -h, --help                 Show this help"
    )
}

/// Whether the first CLI token looks like a directory shorthand (`outpost .`,
/// `outpost ./app`, `outpost ~/proj`, `outpost /path`, or an existing subdirectory
/// in `initial_cwd`) rather than an unknown subcommand typo.
pub fn is_dir_shorthand(arg: &str, initial_cwd: &Path) -> bool {
    if arg.is_empty() || arg.starts_with('-') {
        return false;
    }
    if matches!(arg, "." | ".." | "~")
        || arg.starts_with("./")
        || arg.starts_with("../")
        || arg.starts_with(".\\")
        || arg.starts_with("..\\")
        || arg.starts_with("~/")
        || arg.starts_with("~\\")
        || arg.contains('/')
        || arg.contains('\\')
    {
        return true;
    }
    let bytes = arg.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return true;
    }
    initial_cwd.join(arg).is_dir()
}

#[derive(Debug, Default)]
pub struct ParsedNewArgs {
    pub help: bool,
    pub yes: bool,
    pub open: bool,
    pub json: bool,
    pub dir: Option<String>,
    pub name: Option<String>,
    pub tool: Option<HarnessId>,
    pub provider: Option<String>,
    pub proxy: Option<String>,
    pub create_directory: Option<bool>,
    pub copy_from: Option<String>,
    pub instructions: Option<String>,
    pub model: Option<String>,
    pub context_window: Option<String>,
    pub reasoning_effort: Option<String>,
    pub mode: Option<String>,
    pub args: Option<String>,
    pub env: BTreeMap<String, String>,
    pub mcp_text: Option<String>,
}

pub fn parse_env_assignment(raw: &str) -> MachineResult<(String, String)> {
    let Some((key, value)) = raw.split_once('=') else {
        return Err(MachineError::bad_request(format!(
            "Invalid --env value \"{raw}\". Use KEY=VALUE."
        )));
    };
    if key.is_empty() || !is_valid_env_name(key) || key.len() > 128 {
        return Err(MachineError::bad_request(format!(
            "Invalid environment variable name \"{key}\". Use letters, digits, and underscores."
        )));
    }
    if value.len() > 4096 || value.contains('\0') {
        return Err(MachineError::bad_request(format!(
            "Invalid environment variable value for \"{key}\"."
        )));
    }
    Ok((key.to_owned(), value.to_owned()))
}

pub fn parse_env_text(text: &str) -> MachineResult<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(out);
    }
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote_char: Option<char> = None;
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote_char {
            if ch == '\\' && q == '"' {
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
            } else if ch == q {
                quote_char = None;
            } else {
                current.push(ch);
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote_char = Some(ch),
            ' ' | '\t' | '\n' | '\r' | ',' | ';' => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            other => current.push(other),
        }
    }
    if quote_char.is_some() {
        return Err(MachineError::bad_request(
            "Unterminated quote in environment variables.",
        ));
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    if tokens.len() > 32 {
        return Err(MachineError::bad_request(
            "At most 32 environment variables are supported.",
        ));
    }
    for tok in tokens {
        let (k, v) = parse_env_assignment(&tok)?;
        out.insert(k, v);
    }
    Ok(out)
}

pub fn format_env_text(env: &BTreeMap<String, String>) -> String {
    env.iter()
        .map(|(k, v)| {
            if v.chars().any(|c| c.is_whitespace() || matches!(c, ',' | '"' | '\'' | ';')) {
                format!("{k}={}", serde_json::to_string(v).unwrap_or_else(|_| v.clone()))
            } else {
                format!("{k}={v}")
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn resolve_path_input(raw: &str, initial_cwd: &Path) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return initial_cwd.to_path_buf();
    }
    let expanded = expand_home_path(trimmed);
    let abs = if expanded.is_absolute() {
        expanded
    } else {
        initial_cwd.join(expanded)
    };
    crate::harnesses::normalize_lexical(&abs)
}

pub fn parse_mcp_text(raw: &str, base_dir: &Path) -> MachineResult<BTreeMap<String, McpServer>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(BTreeMap::new());
    }
    let json_text = if let Some(path_part) = trimmed.strip_prefix('@') {
        let path = resolve_path_input(path_part, base_dir);
        fs::read_to_string(&path)?
    } else {
        trimmed.to_owned()
    };
    let parsed: BTreeMap<String, McpServer> = serde_json::from_str(&json_text).map_err(|e| {
        MachineError::bad_request(format!("Invalid MCP servers JSON: {e}"))
    })?;
    if parsed.len() > 16 {
        return Err(MachineError::bad_request(
            "At most 16 MCP servers are supported.",
        ));
    }
    for name in parsed.keys() {
        let valid = name != "outpost"
            && !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !valid {
            return Err(MachineError::bad_request(format!(
                "Invalid MCP server name \"{name}\"."
            )));
        }
    }
    Ok(parsed)
}

pub fn parse_new_args(argv: &[String]) -> MachineResult<ParsedNewArgs> {
    let mut expanded: Vec<String> = Vec::with_capacity(argv.len());
    for arg in argv {
        if arg.starts_with("--")
            && let Some((flag, val)) = arg.split_once('=')
        {
            expanded.push(flag.to_owned());
            expanded.push(val.to_owned());
        } else {
            expanded.push(arg.clone());
        }
    }
    let mut parsed = ParsedNewArgs { open: true, ..Default::default() };
    let mut i = 0usize;
    while i < expanded.len() {
        let arg = expanded[i].as_str();
        let take = |idx: &mut usize, flag: &str| -> MachineResult<String> {
            *idx += 1;
            expanded
                .get(*idx)
                .cloned()
                .ok_or_else(|| MachineError::bad_request(format!("Missing value for {flag}.")))
        };
        match arg {
            "-h" | "--help" => parsed.help = true,
            "-y" | "--yes" | "--non-interactive" => parsed.yes = true,
            "--no-open" => parsed.open = false,
            "--open" => parsed.open = true,
            "--json" => parsed.json = true,
            "--create-dir" => parsed.create_directory = Some(true),
            "--no-create-dir" => parsed.create_directory = Some(false),
            "-d" | "--dir" => parsed.dir = Some(take(&mut i, arg)?),
            "-n" | "--name" => parsed.name = Some(take(&mut i, arg)?),
            "-t" | "--tool" => {
                let raw = take(&mut i, arg)?.to_ascii_lowercase();
                let Some(tool) = HarnessId::from_str_id(&raw) else {
                    let tools = HarnessId::ALL
                        .iter()
                        .map(|h| h.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(MachineError::bad_request(format!(
                        "Unknown coding tool \"{raw}\". Expected one of: {tools}."
                    )));
                };
                parsed.tool = Some(tool);
            }
            "--provider" => parsed.provider = Some(take(&mut i, arg)?),
            "--proxy" => parsed.proxy = Some(take(&mut i, arg)?),
            "--copy-from" => parsed.copy_from = Some(take(&mut i, arg)?),
            "-i" | "--instructions" => parsed.instructions = Some(take(&mut i, arg)?),
            "-m" | "--model" => parsed.model = Some(take(&mut i, arg)?),
            "--context-window" => parsed.context_window = Some(take(&mut i, arg)?),
            "--reasoning-effort" => parsed.reasoning_effort = Some(take(&mut i, arg)?),
            "--mode" => parsed.mode = Some(take(&mut i, arg)?),
            "-a" | "--args" => parsed.args = Some(take(&mut i, arg)?),
            "-e" | "--env" => {
                let (k, v) = parse_env_assignment(&take(&mut i, arg)?)?;
                parsed.env.insert(k, v);
            }
            "--mcp" => parsed.mcp_text = Some(take(&mut i, arg)?),
            other if other.starts_with('-') => {
                return Err(MachineError::bad_request(format!(
                    "Unknown option: {other}\n\n{}",
                    new_usage()
                )));
            }
            positional => {
                if parsed.dir.is_some() {
                    return Err(MachineError::bad_request(format!(
                        "Unexpected argument: {positional}\n\n{}",
                        new_usage()
                    )));
                }
                parsed.dir = Some(positional.to_owned());
            }
        }
        i += 1;
    }
    Ok(parsed)
}

pub fn unique_default_name(dir: &Path, existing_names: &[String]) -> String {
    let taken: HashSet<String> = existing_names.iter().map(|n| n.to_ascii_lowercase()).collect();
    let base: String = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .filter(|&c| c >= ' ' && c != '\x7f')
        .collect::<String>()
        .trim()
        .chars()
        .take(72)
        .collect();
    let base = if base.is_empty() { "session".to_owned() } else { base };
    if !taken.contains(&base.to_ascii_lowercase()) {
        return base;
    }
    for suffix in 2..10_000 {
        let candidate: String = format!("{base}-{suffix}").chars().take(80).collect();
        if !taken.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
    }
    let ts = jiff::Timestamp::now().as_millisecond();
    format!("{base}-{ts}").chars().take(80).collect()
}

fn detect_installed_tools() -> (Vec<HarnessId>, Vec<HarnessId>) {
    let mut installed = Vec::new();
    let mut missing = Vec::new();
    for h in HarnessId::ALL {
        if which(&h.definition().command, None).is_some() {
            installed.push(h);
        } else {
            missing.push(h);
        }
    }
    (installed, missing)
}

pub fn pick_default_tool(
    installed: &[HarnessId],
    existing: &[StoredSession],
) -> Option<HarnessId> {
    if installed.is_empty() {
        return None;
    }
    let newest = existing.iter().max_by(|a, b| a.created_at.cmp(&b.created_at));
    if let Some(n) = newest
        && installed.contains(&n.tool)
    {
        return Some(n.tool);
    }
    installed
        .iter()
        .copied()
        .find(|t| t.supports_terminal())
        .or_else(|| installed.first().copied())
}

fn find_session_match<'a>(sessions: &'a [StoredSession], needle: &str) -> Option<&'a StoredSession> {
    let trimmed = needle.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    sessions
        .iter()
        .find(|s| s.id == trimmed)
        .or_else(|| sessions.iter().find(|s| s.name.eq_ignore_ascii_case(trimmed)))
        .or_else(|| sessions.iter().find(|s| s.id.to_ascii_lowercase().starts_with(&lower)))
}

fn find_provider_match<'a>(providers: &'a [ProviderView], needle: &str) -> Option<&'a ProviderView> {
    let trimmed = needle.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    providers
        .iter()
        .find(|p| p.id == trimmed)
        .or_else(|| providers.iter().find(|p| p.name.eq_ignore_ascii_case(trimmed)))
        .or_else(|| providers.iter().find(|p| p.id.to_ascii_lowercase().starts_with(&lower)))
}

fn find_proxy_match<'a>(proxies: &'a [ProxyView], needle: &str) -> Option<&'a ProxyView> {
    let trimmed = needle.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    proxies
        .iter()
        .find(|p| p.id == trimmed)
        .or_else(|| proxies.iter().find(|p| p.name.eq_ignore_ascii_case(trimmed)))
        .or_else(|| proxies.iter().find(|p| p.id.to_ascii_lowercase().starts_with(&lower)))
}

fn machine_hostname() -> Option<String> {
    if let Ok(h) = std::env::var("HOSTNAME").or_else(|_| std::env::var("COMPUTERNAME"))
        && !h.trim().is_empty()
    {
        return Some(h.trim().to_owned());
    }
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        unsafe {
            if libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) == 0 {
                let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
                if let Ok(s) = std::str::from_utf8(&buf[..end])
                    && !s.is_empty()
                {
                    return Some(s.to_owned());
                }
            }
        }
    }
    None
}

fn write_terminal_osc(sequence: &str, allow_stdout: bool) -> bool {
    if std::env::var("OUTPOST_FORCE_OSC").as_deref() == Ok("1") {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(sequence.as_bytes());
        let _ = out.flush();
        return true;
    }
    #[cfg(unix)]
    if let Ok(mut tty) = OpenOptions::new().write(true).open("/dev/tty")
        && tty.write_all(sequence.as_bytes()).is_ok()
    {
        let _ = tty.flush();
        return true;
    }
    if allow_stdout && std::io::stdout().is_terminal() {
        let mut out = std::io::stdout().lock();
        let _ = out.write_all(sequence.as_bytes());
        let _ = out.flush();
        return true;
    }
    false
}

pub struct OpenSignalInfo {
    pub sent: bool,
    pub origin: Option<String>,
    pub target_id: Option<String>,
}

pub fn emit_open_session_sequence(
    state: &StateDir,
    session_id: &str,
    name: &str,
    tool: HarnessId,
    allow_stdout: bool,
) -> OpenSignalInfo {
    let mut origin = None;
    let mut target_id = None;
    if let Ok(Some(inst)) = read_installation(state)
        && inst.mode == InstallationMode::Outbound
    {
        origin = inst.server_origin;
        target_id = inst.target_id;
    }
    let in_tmux = std::env::var("TMUX").is_ok_and(|v| !v.is_empty());
    let in_screen = !in_tmux
        && (std::env::var("STY").is_ok_and(|v| !v.is_empty())
            || std::env::var("TERM")
                .is_ok_and(|t| t.starts_with("screen")));
    let seq = encode_open_session_osc(
        OpenSessionRequest {
            v: 1,
            session_id: session_id.to_owned(),
            name: Some(name.to_owned()),
            tool: Some(tool),
            origin: origin.clone(),
            target_id: target_id.clone(),
            hostname: machine_hostname(),
        },
        in_tmux,
        in_screen,
    );
    let sent = write_terminal_osc(&seq, allow_stdout);
    OpenSignalInfo { sent, origin, target_id }
}

fn print_session_summary(
    id: &str,
    name: &str,
    tool: HarnessId,
    root_dir: &str,
    verb: &str,
    open: Option<&OpenSignalInfo>,
) {
    println!("{verb} session \"{name}\" ({}) in {root_dir}", tool.label());
    println!("  ID: {id}");
    if open.is_some_and(|o| o.sent) {
        println!("  Sent auto-open signal to Outpost terminal.");
    }
    if let Some(o) = open
        && let (Some(origin), Some(tid)) = (&o.origin, &o.target_id)
    {
        let mut web = url::Url::parse(origin).ok();
        if let Some(ref mut u) = web {
            u.set_path("/terminal");
            u.query_pairs_mut()
                .append_pair("target", tid)
                .append_pair("session", id)
                .append_pair("title", name);
            println!("  Web: {u}");
        }
        let mut app = url::Url::parse("outpost://open").ok();
        if let Some(ref mut u) = app {
            u.query_pairs_mut().append_pair("server", origin);
            println!("  App: {u}");
        }
    }
}

pub async fn run_new_command(
    state: &StateDir,
    argv: &[String],
    initial_cwd: &Path,
) -> MachineResult<()> {
    let parsed = parse_new_args(argv)?;
    if parsed.help {
        println!("{}", new_usage());
        return Ok(());
    }

    let mut existing = MachineDb::open(state)?.list_sessions()?;
    existing.sort_by(|a, b| {
        let la = a.last_connected_at.as_deref().unwrap_or(&a.created_at);
        let lb = b.last_connected_at.as_deref().unwrap_or(&b.created_at);
        lb.cmp(la)
    });
    let providers = list_providers(state)?;
    let proxies = list_proxies(state)?;

    let (installed, missing) = detect_installed_tools();
    if installed.is_empty() {
        return Err(MachineError::conflict(
            "No supported coding tools are installed on this machine. Install one (e.g. claude, codex, kimi, agy, dsh) or set up Software in Outpost.",
        ));
    }

    let copied = match &parsed.copy_from {
        Some(ref_str) => Some(
            find_session_match(&existing, ref_str)
                .cloned()
                .ok_or_else(|| {
                    MachineError::not_found(format!(
                        "Could not find existing session \"{ref_str}\" to copy settings from."
                    ))
                })?,
        ),
        None => None,
    };

    let resolved_dir = parsed
        .dir
        .as_deref()
        .map(|d| resolve_path_input(d, initial_cwd))
        .unwrap_or_else(|| initial_cwd.to_path_buf());
    let dir_exists = resolved_dir.is_dir();

    let default_tool = parsed
        .tool
        .or_else(|| copied.as_ref().filter(|c| installed.contains(&c.tool)).map(|c| c.tool))
        .or_else(|| pick_default_tool(&installed, &existing))
        .unwrap();

    let existing_names: Vec<String> = existing.iter().map(|s| s.name.clone()).collect();
    let default_name = parsed
        .name
        .clone()
        .unwrap_or_else(|| unique_default_name(&resolved_dir, &existing_names));

    let mut merged_env = copied
        .as_ref()
        .map(|c| c.config.launch.env.clone())
        .unwrap_or_default();
    for (k, v) in &parsed.env {
        merged_env.insert(k.clone(), v.clone());
    }
    let initial_mcp_text = parsed.mcp_text.clone().unwrap_or_else(|| {
        copied
            .as_ref()
            .filter(|c| !c.config.launch.mcp_servers.is_empty())
            .and_then(|c| serde_json::to_string(&c.config.launch.mcp_servers).ok())
            .unwrap_or_default()
    });

    let interactive = !parsed.yes
        && !parsed.json
        && std::io::stdin().is_terminal()
        && std::io::stdout().is_terminal();

    let initial_provider_id = match parsed.provider.as_deref().map(str::trim) {
        Some(raw) if raw.eq_ignore_ascii_case("none") || raw.eq_ignore_ascii_case("default") => None,
        Some(raw) => Some(
            find_provider_match(&providers, raw)
                .ok_or_else(|| {
                    MachineError::not_found(format!(
                        "Could not find provider \"{raw}\" on this machine."
                    ))
                })?
                .id
                .clone(),
        ),
        None => copied
            .as_ref()
            .and_then(|c| c.config.launch.provider.as_deref())
            .and_then(|pid| providers.iter().find(|p| p.id == pid))
            .filter(|p| provider_supports_tool(p.api, default_tool))
            .map(|p| p.id.clone()),
    };

    let initial_proxy_id = match parsed.proxy.as_deref().map(str::trim) {
        Some(raw) if raw.eq_ignore_ascii_case("none") || raw.eq_ignore_ascii_case("direct") => None,
        Some(raw) => Some(
            find_proxy_match(&proxies, raw)
                .ok_or_else(|| {
                    MachineError::not_found(format!(
                        "Could not find proxy \"{raw}\" on this machine."
                    ))
                })?
                .id
                .clone(),
        ),
        None => copied
            .as_ref()
            .and_then(|c| c.config.launch.proxy.as_deref())
            .and_then(|pid| proxies.iter().find(|p| p.id == pid))
            .map(|p| p.id.clone()),
    };

    let initial_draft = NewSessionDraft {
        name: default_name,
        tool: default_tool,
        root_dir: resolved_dir.to_string_lossy().into_owned(),
        create_directory: parsed.create_directory.unwrap_or(interactive && !dir_exists),
        provider_id: initial_provider_id,
        proxy_id: initial_proxy_id,
        instructions: parsed
            .instructions
            .clone()
            .or_else(|| copied.as_ref().and_then(|c| c.config.launch.instructions.clone()))
            .unwrap_or_default(),
        model: parsed
            .model
            .clone()
            .or_else(|| copied.as_ref().and_then(|c| c.config.launch.model.clone()))
            .unwrap_or_default(),
        context_window: parsed
            .context_window
            .clone()
            .or_else(|| {
                copied
                    .as_ref()
                    .and_then(|c| c.config.launch.context_window)
                    .map(outpost_protocol::session::format_context_window)
            })
            .unwrap_or_default(),
        reasoning_effort: parsed
            .reasoning_effort
            .clone()
            .or_else(|| {
                copied
                    .as_ref()
                    .and_then(|c| c.config.launch.reasoning_effort.clone())
            })
            .unwrap_or_default(),
        mode: parsed
            .mode
            .clone()
            .or_else(|| copied.as_ref().and_then(|c| c.config.launch.mode.clone()))
            .unwrap_or_default(),
        args: parsed
            .args
            .clone()
            .or_else(|| copied.as_ref().map(|c| c.config.launch.args.clone()))
            .unwrap_or_default(),
        env_text: format_env_text(&merged_env),
        mcp_text: initial_mcp_text,
        copy_from_id: copied.as_ref().map(|c| c.id.clone()),
    };

    let validate = |draft: &NewSessionDraft| -> Option<(Option<FieldId>, String)> {
        let name = draft.name.trim();
        if name.is_empty() || name.chars().count() > 80 {
            return Some((Some(FieldId::Name), "Session name must be between 1 and 80 characters.".into()));
        }
        if existing.iter().any(|s| s.name.eq_ignore_ascii_case(name)) {
            return Some((Some(FieldId::Name), format!("A session named \"{name}\" already exists on this machine.")));
        }
        if !installed.contains(&draft.tool) {
            return Some((Some(FieldId::Tool), format!("{} is not installed on this machine.", draft.tool.label())));
        }
        if draft.root_dir.trim().is_empty() {
            return Some((Some(FieldId::RootDir), "Project directory is required.".into()));
        }
        let dir = resolve_path_input(&draft.root_dir, initial_cwd);
        if !draft.create_directory && !dir.is_dir() {
            return Some((
                Some(FieldId::CreateDirectory),
                "Directory does not exist. Check \"Create dir\" or enter an existing directory.".into(),
            ));
        }
        if let Some(ref pid) = draft.provider_id {
            let Some(p) = providers.iter().find(|p| p.id == *pid) else {
                return Some((Some(FieldId::Provider), "Selected provider no longer exists on this machine.".into()));
            };
            if let Some(msg) = provider_compatibility_warning(p.api, draft.tool) {
                return Some((Some(FieldId::Provider), msg));
            }
            if let Some(msg) = provider_model_warning(p.model.as_deref(), p.api, draft.tool, Some(&draft.model)) {
                return Some((Some(FieldId::Model), msg));
            }
        }
        if let Some(ref pid) = draft.proxy_id
            && !proxies.iter().any(|p| p.id == *pid)
        {
            return Some((Some(FieldId::Proxy), "Selected proxy no longer exists on this machine.".into()));
        }
        if draft.instructions.chars().count() > 32_000 {
            return Some((Some(FieldId::Instructions), "Instructions must fit within 32,000 characters.".into()));
        }
        if draft.model.trim().chars().count() > 200 {
            return Some((Some(FieldId::Model), "Model name must fit within 200 characters.".into()));
        }
        if let Err(err) = outpost_protocol::session::parse_opt_context_window(&draft.context_window) {
            return Some((Some(FieldId::ContextWindow), err.message));
        }
        if let Err(err) =
            outpost_protocol::session::parse_opt_reasoning_effort(&draft.reasoning_effort)
        {
            return Some((Some(FieldId::ReasoningEffort), err.message));
        }
        if draft.mode.trim().chars().count() > 200 {
            return Some((Some(FieldId::Mode), "Agent mode must fit within 200 characters.".into()));
        }
        if draft.args.len() > 8192 {
            return Some((Some(FieldId::Args), "Arguments must fit within 8,192 characters.".into()));
        }
        if let Err(e) = parse_env_text(&draft.env_text) {
            return Some((Some(FieldId::EnvText), e.message));
        }
        if let Err(e) = parse_mcp_text(&draft.mcp_text, initial_cwd) {
            return Some((Some(FieldId::McpText), e.message));
        }
        None
    };

    let final_draft = if interactive {
        let default_for_dir = |p: &Path| unique_default_name(p, &existing_names);
        let chosen = run_new_session_tui(TuiOptions {
            initial: initial_draft,
            initial_cwd,
            installed_tools: &installed,
            missing_tools: &missing,
            existing_sessions: &existing,
            providers: &providers,
            proxies: &proxies,
            default_name_for_dir: &default_for_dir,
            validate: &validate,
            format_env: &format_env_text,
        })?;
        match chosen {
            Some(d) => d,
            None => {
                println!("Cancelled.");
                return Ok(());
            }
        }
    } else {
        if let Some((_, msg)) = validate(&initial_draft) {
            return Err(MachineError::bad_request(msg));
        }
        initial_draft
    };

    let root_dir = resolve_path_input(&final_draft.root_dir, initial_cwd)
        .to_string_lossy()
        .into_owned();
    let env = parse_env_text(&final_draft.env_text)?;
    let mcp_servers = parse_mcp_text(&final_draft.mcp_text, initial_cwd)?;
    let context_window =
        outpost_protocol::session::parse_opt_context_window(&final_draft.context_window)
            .map_err(|e| MachineError::bad_request(e.message))?;
    let reasoning_effort =
        outpost_protocol::session::parse_opt_reasoning_effort(&final_draft.reasoning_effort)
            .map_err(|e| MachineError::bad_request(e.message))?;
    let input = SessionInput {
        name: final_draft.name.trim().to_owned(),
        root_dir,
        create_directory: Some(final_draft.create_directory),
        tool: final_draft.tool,
        instructions: (!final_draft.instructions.trim().is_empty())
            .then(|| final_draft.instructions.trim().to_owned()),
        model: (!final_draft.model.trim().is_empty())
            .then(|| final_draft.model.trim().to_owned()),
        context_window,
        reasoning_effort,
        mode: (!final_draft.mode.trim().is_empty())
            .then(|| final_draft.mode.trim().to_owned()),
        args: Some(final_draft.args),
        env: Some(env),
        mcp_servers: Some(mcp_servers),
        proxy: final_draft.proxy_id,
        provider: final_draft.provider_id,
        fork: None,
    };

    let session = create_session(state, input, None).await?;
    let open = parsed.open.then(|| {
        emit_open_session_sequence(state, &session.id, &session.name, session.tool, !parsed.json)
    });

    if parsed.json {
        println!("{}", serde_json::to_string(&session)?);
    } else {
        print_session_summary(
            &session.id,
            &session.name,
            session.tool,
            &session.root_dir,
            "Created",
            open.as_ref(),
        );
    }
    Ok(())
}

pub async fn run_list_command(state: &StateDir, argv: &[String]) -> MachineResult<()> {
    if argv.iter().any(|a| a == "-h" || a == "--help") {
        println!("Usage: outpost ls [--json]\n\nList Outpost sessions on this machine.");
        return Ok(());
    }
    let json_out = argv.iter().any(|a| a == "--json");
    let sessions = list_sessions(state).await?;
    if json_out {
        println!("{}", serde_json::to_string(&sessions)?);
        return Ok(());
    }
    if sessions.is_empty() {
        println!("No Outpost sessions on this machine. Run `outpost new` to create one.");
        return Ok(());
    }
    let name_w = sessions
        .iter()
        .map(|s| s.name.chars().count())
        .max()
        .unwrap_or(4)
        .clamp(4, 28);
    let tool_w = sessions
        .iter()
        .map(|s| s.tool.as_str().len())
        .max()
        .unwrap_or(4)
        .max(4);
    let status_str = |s: SessionStatus| match s {
        SessionStatus::Ready => "ready",
        SessionStatus::Attached => "attached",
        SessionStatus::Detached => "detached",
        SessionStatus::Stopped => "stopped",
    };
    let status_w = 8usize;
    println!(
        "{:<name_w$}  {:<tool_w$}  {:<status_w$}  DIRECTORY",
        "NAME", "TOOL", "STATUS"
    );
    for s in sessions {
        let name = if s.name.chars().count() > name_w {
            let mut cut: String = s.name.chars().take(name_w - 1).collect();
            cut.push('…');
            cut
        } else {
            s.name
        };
        println!(
            "{name:<name_w$}  {:<tool_w$}  {:<status_w$}  {}",
            s.tool.as_str(),
            status_str(s.status),
            s.root_dir
        );
    }
    Ok(())
}

pub fn run_attach_command(state: &StateDir, argv: &[String]) -> MachineResult<i32> {
    let help = argv.iter().any(|a| a == "-h" || a == "--help");
    if help || argv.is_empty() {
        println!(
            "Usage: outpost attach <NAME_OR_ID>\n\nAsk an enclosing Outpost terminal to open an existing session."
        );
        return Ok(if help { 0 } else { 1 });
    }
    let ref_arg = argv
        .iter()
        .find(|a| !a.starts_with('-'))
        .ok_or_else(|| MachineError::bad_request("Specify a session name or ID."))?;
    let sessions = MachineDb::open(state)?.list_sessions()?;
    let session = find_session_match(&sessions, ref_arg).ok_or_else(|| {
        MachineError::not_found(format!("Session \"{ref_arg}\" not found on this machine."))
    })?;
    let open = emit_open_session_sequence(state, &session.id, &session.name, session.tool, true);
    print_session_summary(
        &session.id,
        &session.name,
        session.tool,
        &session.root_dir,
        "Opening",
        Some(&open),
    );
    Ok(0)
}

pub fn run_install_cli_command(
    state: &StateDir,
    argv: &[String],
    initial_cwd: &Path,
) -> MachineResult<()> {
    if argv.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Usage: outpost install-cli [--dir PATH]\n\nInstall the `outpost` CLI wrapper onto PATH (default: ~/.local/bin)."
        );
        return Ok(());
    }
    let mut target_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        if a == "--dir" || a == "-d" {
            i += 1;
            let val = argv
                .get(i)
                .ok_or_else(|| MachineError::bad_request("Missing value for --dir."))?;
            target_dir = Some(resolve_path_input(val, initial_cwd));
        } else if let Some(val) = a.strip_prefix("--dir=") {
            target_dir = Some(resolve_path_input(val, initial_cwd));
        } else {
            return Err(MachineError::bad_request(format!("Unknown option: {a}")));
        }
        i += 1;
    }

    install_helper_scripts(state)?;
    let bin_dir = target_dir.unwrap_or_else(|| home_dir().join(".local").join("bin"));
    fs::create_dir_all(&bin_dir)?;
    let exe = state.executable_path().to_string_lossy().into_owned();
    let (wrapper, content) = if cfg!(windows) {
        (
            bin_dir.join("outpost.cmd"),
            format!("@echo off\r\n\"{}\" %*\r\n", exe.replace('%', "%%")),
        )
    } else {
        (
            bin_dir.join("outpost"),
            format!("#!/bin/sh\nexec {} \"$@\"\n", shell_quote(&exe)),
        )
    };
    write_file_atomic(&wrapper, content.as_bytes(), 0o755)?;
    println!("Installed Outpost CLI at {}", wrapper.display());

    let path_env = std::env::var("PATH").unwrap_or_default();
    let in_path = std::env::split_paths(&path_env).any(|p| p == bin_dir);
    if !in_path {
        if cfg!(windows) {
            println!("Add {} to your Windows user Path.", bin_dir.display());
        } else {
            println!("Add it to your shell PATH:\n  export PATH=\"{}:$PATH\"", bin_dir.display());
        }
    }
    Ok(())
}

/// Optional symlink `~/.local/bin/outpost` (or `~/bin/outpost`) created on enrollment.
#[cfg(unix)]
pub fn install_cli_link(state: &StateDir) {
    let Some(home) = state.root().parent() else { return };
    let wrapper = state.path("bin/outpost");
    let Ok(wrapper_real) = fs::canonicalize(&wrapper) else { return };
    if let Some(existing) = which("outpost", None)
        && fs::canonicalize(&existing).ok().as_ref() != Some(&wrapper_real)
    {
        eprintln!(
            "Keeping existing outpost command at {}. The machine CLI is at {}.",
            existing.display(),
            wrapper.display()
        );
        return;
    }
    let path_env = std::env::var("PATH").unwrap_or_default();
    let prefer_bin = std::env::split_paths(&path_env).any(|p| p == home.join("bin"));
    let rel = if prefer_bin { "bin" } else { ".local/bin" };
    let Ok(home_real) = fs::canonicalize(home) else { return };
    let dir = home_real.join(rel);
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(dir_real) = fs::canonicalize(&dir) else { return };
    if !dir_real.starts_with(&home_real) {
        return;
    }
    let link = dir_real.join("outpost");
    match fs::symlink_metadata(&link) {
        Err(_) => {
            if std::os::unix::fs::symlink(&wrapper, &link).is_ok() {
                println!(
                    "Outpost CLI: {}. If your shell cannot find outpost, use: export PATH=\"$PATH:$HOME/{rel}\"",
                    link.display()
                );
            }
        }
        Ok(m) if m.file_type().is_symlink() && fs::read_link(&link).ok().as_ref() == Some(&wrapper) => {}
        Ok(_) => {
            eprintln!(
                "Keeping existing {}. The machine CLI is at {}.",
                link.display(),
                wrapper.display()
            );
        }
    }
}

#[cfg(not(unix))]
pub fn install_cli_link(_state: &StateDir) {}

#[cfg(unix)]
pub fn remove_cli_links(state: &StateDir) {
    let Some(home) = state.root().parent() else { return };
    let wrapper = state.path("bin/outpost");
    for rel in [".local/bin", "bin"] {
        let link = home.join(rel).join("outpost");
        if let Ok(m) = fs::symlink_metadata(&link)
            && m.file_type().is_symlink()
            && fs::read_link(&link).ok().as_ref() == Some(&wrapper)
        {
            let _ = fs::remove_file(&link);
        }
    }
}

#[cfg(not(unix))]
pub fn remove_cli_links(_state: &StateDir) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dir_shorthand_recognizes_paths_and_existing_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let existing_sub = tmp.path().join("my-app");
        fs::create_dir_all(&existing_sub).unwrap();
        let regular_file = tmp.path().join("README.md");
        fs::write(&regular_file, "hi").unwrap();

        assert!(is_dir_shorthand(".", tmp.path()));
        assert!(is_dir_shorthand("..", tmp.path()));
        assert!(is_dir_shorthand("~", tmp.path()));
        assert!(is_dir_shorthand("~/dev/app", tmp.path()));
        assert!(is_dir_shorthand("./new-dir", tmp.path()));
        assert!(is_dir_shorthand("../sibling", tmp.path()));
        assert!(is_dir_shorthand("/tmp/project", tmp.path()));
        assert!(is_dir_shorthand("sub/dir", tmp.path()));
        assert!(is_dir_shorthand(r".\win-dir", tmp.path()));
        assert!(is_dir_shorthand(r"C:\Users\dev", tmp.path()));
        assert!(is_dir_shorthand("my-app", tmp.path()));

        // Unknown subcommand typos, flags, empty strings, and plain files must not trigger shorthand.
        assert!(!is_dir_shorthand("", tmp.path()));
        assert!(!is_dir_shorthand("-h", tmp.path()));
        assert!(!is_dir_shorthand("--help", tmp.path()));
        assert!(!is_dir_shorthand("nwe", tmp.path()));
        assert!(!is_dir_shorthand("statsu", tmp.path()));
        assert!(!is_dir_shorthand("README.md", tmp.path()));
    }

    #[test]
    fn parse_new_args_accepts_dot_shorthand_with_flags() {
        let argv: Vec<String> = [
            ".",
            "-t",
            "claude",
            "--context-window",
            "500K",
            "--reasoning-effort",
            "xhigh",
            "-y",
            "--no-open",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed = parse_new_args(&argv).unwrap();
        assert_eq!(parsed.dir.as_deref(), Some("."));
        assert_eq!(parsed.tool, Some(HarnessId::Claude));
        assert_eq!(parsed.context_window.as_deref(), Some("500K"));
        assert_eq!(parsed.reasoning_effort.as_deref(), Some("xhigh"));
        assert!(parsed.yes);
        assert!(!parsed.open);

        let cwd = Path::new("/workspace/demo");
        assert_eq!(resolve_path_input(".", cwd), PathBuf::from("/workspace/demo"));
        assert_eq!(resolve_path_input("..", cwd), PathBuf::from("/workspace"));
    }
}
