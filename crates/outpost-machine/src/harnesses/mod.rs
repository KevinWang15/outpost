//! Coding harness adapter trait and registry.
//!
//! Each coding tool (`claude`, `codex`, `kimi`, `deepseek`, `antigravity`, `pi`, `omp`, `nex`)
//! implements [`Harness`] to own its native conversation IDs, transcript store format, hooks,
//! MCP server injection, 3rd-party provider wiring, and ACP chat adapter.

use crate::db::StoredSession;
use crate::error::MachineResult;
use crate::state::{ensure_private_dir, home_dir, shell_join, write_if_changed, StateDir};
use futures_util::future::BoxFuture;
use outpost_protocol::harness::{HarnessDef, HarnessId};
use outpost_protocol::provider::Provider;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NativeConversation {
    pub id: String,
    pub root: String,
    pub created: Option<String>,
    pub updated: Option<String>,
    pub history: Vec<PathBuf>,
    pub storage: BTreeMap<String, String>,
    pub format: String,
    pub forked_from: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryMessageRole {
    User,
    Assistant,
    Tool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryMessageKind {
    Message,
    ToolResult,
    Summary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryMessage {
    pub role: HistoryMessageRole,
    pub text: String,
    pub timestamp: Option<String>,
    pub turn_id: Option<String>,
    pub kind: HistoryMessageKind,
    pub identity: Option<String>,
}

impl HistoryMessage {
    pub fn new(
        role: HistoryMessageRole,
        text: String,
        timestamp: Option<String>,
        turn_id: Option<String>,
        kind: HistoryMessageKind,
        identity: Option<String>,
    ) -> Self {
        let identity = identity.filter(|s| !s.is_empty() && s.len() <= 200);
        Self { role, text, timestamp, turn_id, kind, identity }
    }
}

#[derive(Clone, Debug)]
pub struct HistoryBytes {
    pub data: Vec<u8>,
    pub incomplete: bool,
    pub source_size: u64,
    pub modified: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StdioLaunchServer {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchMcpServer {
    Stdio(StdioLaunchServer),
    Http { name: String, url: String, headers: BTreeMap<String, String> },
}

impl LaunchMcpServer {
    pub fn to_acp_json(&self) -> Value {
        match self {
            Self::Stdio(s) => {
                let env: Vec<Value> = s
                    .env
                    .iter()
                    .map(|(name, value)| json!({ "name": name, "value": value }))
                    .collect();
                json!({
                    "name": s.name,
                    "command": s.command,
                    "args": s.args,
                    "env": env,
                })
            }
            Self::Http { name, url, headers } => {
                let hdrs: Vec<Value> = headers
                    .iter()
                    .map(|(name, value)| json!({ "name": name, "value": value }))
                    .collect();
                json!({
                    "type": "http",
                    "name": name,
                    "url": url,
                    "headers": hdrs,
                })
            }
        }
    }
}

/// Complete launch context constructed by `launch::prepare` and handed to harness adapters.
#[derive(Clone, Debug)]
pub struct LaunchContext {
    pub state: StateDir,
    pub session: StoredSession,
    pub conversation: String,
    pub executable: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub outpost: StdioLaunchServer,
    pub servers: Vec<LaunchMcpServer>,
    pub hook: Vec<String>,
    pub provider: Option<Provider>,
}

/// How a harness adapter enables a 3rd-party provider for one launch.
#[derive(Clone, Debug, Default)]
pub struct ProviderLaunch {
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub unset: Vec<String>,
    pub chat_env: BTreeMap<String, String>,
    pub chat_args: Vec<String>,
    /// `Some(None)` explicitly skips ACP model selection; `Some(Some(m))` overrides model; `None` uses default.
    pub chat_model: Option<Option<String>>,
}

/// Command & environment used to spawn a tool's ACP server for Outpost Chat.
#[derive(Clone, Debug, Default)]
pub struct ChatLaunch {
    pub command: Vec<String>,
    pub env: BTreeMap<String, String>,
}

pub trait Harness: Send + Sync {
    fn id(&self) -> HarnessId;

    fn definition(&self) -> &'static HarnessDef {
        self.id().definition()
    }

    fn command(&self) -> &'static str {
        &self.definition().command
    }

    fn terminal(&self) -> bool {
        self.definition().terminal
    }

    fn valid_id(&self, value: &str) -> bool {
        self.id().valid_native_id(value)
    }

    /// Resolve the native store directory for this harness from `environment` and optional `cwd`.
    fn home(&self, environment: &BTreeMap<String, String>, cwd: Option<&Path>) -> String {
        let def = self.definition();
        let user_home = environment
            .get("HOME")
            .filter(|s| !s.is_empty())
            .or_else(|| environment.get("USERPROFILE").filter(|s| !s.is_empty()))
            .map(PathBuf::from)
            .unwrap_or_else(home_dir);
        let raw = environment
            .get(&def.storage_key)
            .filter(|s| !s.is_empty())
            .cloned();
        let expanded = match raw {
            Some(ref p) if p == "~" => user_home,
            Some(ref p) if let Some(rest) = p.strip_prefix("~/") => user_home.join(rest),
            Some(ref p) if cfg!(windows) && p.starts_with("~\\") => user_home.join(&p[2..]),
            Some(p) => PathBuf::from(p),
            None => user_home.join(&def.storage_directory),
        };
        let resolved = if expanded.is_absolute() {
            expanded
        } else {
            let base = cwd
                .map(Path::to_path_buf)
                .or_else(|| std::env::current_dir().ok())
                .unwrap_or_else(|| PathBuf::from("."));
            base.join(expanded)
        };
        normalize_lexical(&resolved).to_string_lossy().into_owned()
    }

    fn storage(&self, home: String) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        map.insert(self.definition().storage_key.clone(), home);
        map
    }

    fn create<'a>(
        &'a self,
        _root: &'a str,
        _environment: &'a BTreeMap<String, String>,
        _executable: &'a Path,
    ) -> BoxFuture<'a, MachineResult<Option<String>>> {
        Box::pin(async { Ok(None) })
    }

    fn transcript(&self, _session: &StoredSession, _conversation: &str) -> Option<PathBuf> {
        None
    }

    fn open_conversation(&self, _pid: u32, _session: &StoredSession) -> Option<String> {
        None
    }

    fn hook_payload(&self, _session: &StoredSession, payload: Value) -> Option<Value> {
        Some(payload)
    }

    fn ends_turn(&self, _record: &Value, _format: &str) -> bool {
        false
    }

    fn history_messages(&self, _record: &Value, _format: &str) -> Vec<HistoryMessage> {
        Vec::new()
    }

    fn history_bytes(&self, _path: &Path) -> Option<HistoryBytes> {
        None
    }

    fn mcp<'a>(&'a self, _launch: &'a LaunchContext) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn settings(&self, _launch: &LaunchContext) -> Vec<String> {
        Vec::new()
    }

    fn terminal_environment(&self, _launch: &LaunchContext) -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    fn hooks<'a>(&'a self, _launch: &'a LaunchContext) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn resume(&self, _session: &StoredSession, _conversation: &str) -> Vec<String> {
        Vec::new()
    }

    fn provider<'a>(
        &'a self,
        _launch: &'a LaunchContext,
        _provider: &'a Provider,
    ) -> BoxFuture<'a, MachineResult<ProviderLaunch>> {
        Box::pin(async { Ok(ProviderLaunch::default()) })
    }

    fn chat(&self, executable: &Path, _launch: Option<&LaunchContext>) -> ChatLaunch {
        let mut command = vec![executable.to_string_lossy().into_owned()];
        if let Some(ref acp) = self.definition().acp_args {
            command.extend(acp.iter().cloned());
        } else {
            command.push("acp".into());
        }
        ChatLaunch { command, env: BTreeMap::new() }
    }

    fn chat_resumable(&self, _session: &StoredSession, _conversation: &str) -> bool {
        true
    }

    fn chat_servers<'a>(
        &'a self,
        launch: &'a LaunchContext,
    ) -> BoxFuture<'a, MachineResult<Vec<Value>>> {
        Box::pin(async move {
            let mut out = Vec::with_capacity(launch.servers.len() + 1);
            out.push(LaunchMcpServer::Stdio(launch.outpost.clone()).to_acp_json());
            for server in &launch.servers {
                out.push(server.to_acp_json());
            }
            Ok(out)
        })
    }

    fn is_interactive_invocation(&self, args: &[String]) -> bool {
        !args
            .iter()
            .any(|a| matches!(a.as_str(), "-h" | "--help" | "-V" | "--version"))
    }

    fn attach_standalone_mcp<'a>(
        &'a self,
        _environment: &'a mut BTreeMap<String, String>,
        _cwd: &'a Path,
        _outpost: &'a StdioLaunchServer,
        _hook: &'a [String],
        user_args: &'a [String],
    ) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async move { Ok(user_args.to_vec()) })
    }
}

/// Phase 3 baseline adapter providing declarative metadata, native ID validation, storage
/// resolution, and basic launch defaults until Phase 4 replaces each with its dedicated module.
struct DefaultHarness(HarnessId);

impl Harness for DefaultHarness {
    fn id(&self) -> HarnessId {
        self.0
    }

    fn create<'a>(
        &'a self,
        _root: &'a str,
        _environment: &'a BTreeMap<String, String>,
        _executable: &'a Path,
    ) -> BoxFuture<'a, MachineResult<Option<String>>> {
        let id = self.0;
        Box::pin(async move {
            match id {
                HarnessId::Claude | HarnessId::Pi => Ok(Some(uuid::Uuid::new_v4().to_string())),
                _ => Ok(None),
            }
        })
    }

    fn resume(&self, _session: &StoredSession, conversation: &str) -> Vec<String> {
        match self.0 {
            HarnessId::Claude | HarnessId::Omp => vec!["--resume".into(), conversation.into()],
            HarnessId::Codex => vec!["resume".into(), conversation.into()],
            HarnessId::Kimi => vec!["--session".into(), conversation.into()],
            HarnessId::Antigravity => vec!["--conversation".into(), conversation.into()],
            HarnessId::Pi => vec!["--session-id".into(), conversation.into()],
            HarnessId::Nex => vec!["-r".into(), conversation.into()],
            HarnessId::Deepseek => Vec::new(),
        }
    }
}

static CLAUDE_ADAPTER: DefaultHarness = DefaultHarness(HarnessId::Claude);
static CODEX_ADAPTER: DefaultHarness = DefaultHarness(HarnessId::Codex);
static KIMI_ADAPTER: DefaultHarness = DefaultHarness(HarnessId::Kimi);
static DEEPSEEK_ADAPTER: DefaultHarness = DefaultHarness(HarnessId::Deepseek);
static ANTIGRAVITY_ADAPTER: DefaultHarness = DefaultHarness(HarnessId::Antigravity);
static PI_ADAPTER: DefaultHarness = DefaultHarness(HarnessId::Pi);
static OMP_ADAPTER: DefaultHarness = DefaultHarness(HarnessId::Omp);
static NEX_ADAPTER: DefaultHarness = DefaultHarness(HarnessId::Nex);

pub fn get_harness(id: HarnessId) -> &'static dyn Harness {
    match id {
        HarnessId::Claude => &CLAUDE_ADAPTER,
        HarnessId::Codex => &CODEX_ADAPTER,
        HarnessId::Kimi => &KIMI_ADAPTER,
        HarnessId::Deepseek => &DEEPSEEK_ADAPTER,
        HarnessId::Antigravity => &ANTIGRAVITY_ADAPTER,
        HarnessId::Pi => &PI_ADAPTER,
        HarnessId::Omp => &OMP_ADAPTER,
        HarnessId::Nex => &NEX_ADAPTER,
    }
}

pub fn all_harnesses() -> [&'static dyn Harness; 8] {
    [
        &CLAUDE_ADAPTER,
        &CODEX_ADAPTER,
        &KIMI_ADAPTER,
        &DEEPSEEK_ADAPTER,
        &ANTIGRAVITY_ADAPTER,
        &PI_ADAPTER,
        &OMP_ADAPTER,
        &NEX_ADAPTER,
    ]
}

/// Format a hook command line for the target OS shell (POSIX `sh` vs Windows `cmd.exe`).
pub fn hook_command(words: &[String]) -> String {
    if cfg!(windows) {
        words
            .iter()
            .map(|w| {
                if !w.is_empty()
                    && w.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                {
                    w.clone()
                } else {
                    format!("\"{}\"", w.replace('"', "\\\""))
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        shell_join(words)
    }
}

/// Materialize a plugin-local `./` entry for a stdio MCP server whose host requires commands
/// inside the plugin directory (Kimi Code, omp).
pub fn plugin_mcp_command(
    plugin_root: &Path,
    base_name: &str,
    server: &StdioLaunchServer,
) -> MachineResult<(String, Vec<String>)> {
    ensure_private_dir(plugin_root)?;
    #[cfg(not(windows))]
    {
        let dest = plugin_root.join(base_name);
        let mut argv = vec![server.command.clone()];
        argv.extend(server.args.iter().cloned());
        let content = format!("#!/bin/sh\nexec {} \"$@\"\n", shell_join(&argv));
        write_if_changed(&dest, content.as_bytes(), 0o700)?;
        Ok((format!("./{base_name}"), Vec::new()))
    }
    #[cfg(windows)]
    {
        let src = Path::new(&server.command);
        if server.command.to_ascii_lowercase().ends_with(".exe") && src.is_file() {
            let meta = std::fs::metadata(src);
            if let Ok(m) = meta {
                let key = format!("{}:{}:{:?}", server.command, m.len(), m.modified().ok());
                let hash = &crate::state::sha256_hex(key.as_bytes())[..8];
                let filename = format!("{base_name}-{hash}.exe");
                let dest = plugin_root.join(&filename);
                if !dest.exists() && std::fs::hard_link(src, &dest).is_ok() {
                    if let Ok(entries) = std::fs::read_dir(plugin_root) {
                        for entry in entries.flatten() {
                            let name = entry.file_name().to_string_lossy().into_owned();
                            if name != filename
                                && name.starts_with(&format!("{base_name}-"))
                                && name.ends_with(".exe")
                            {
                                let _ = std::fs::remove_file(entry.path());
                            }
                        }
                    }
                    return Ok((format!("./{filename}"), server.args.clone()));
                }
            }
        }
        let filename = format!("{base_name}.cmd");
        let dest = plugin_root.join(&filename);
        let target = if !server.command.is_empty()
            && server
                .command
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            server.command.clone()
        } else {
            format!("\"{}\"", server.command.replace('%', "%%"))
        };
        let content = format!("@echo off\r\n{target} %*\r\n");
        write_if_changed(&dest, content.as_bytes(), 0o700)?;
        Ok((format!("./{filename}"), server.args.clone()))
    }
}

/// Lexically normalize `.` and `..` components without requiring the path to exist on disk.
pub fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
