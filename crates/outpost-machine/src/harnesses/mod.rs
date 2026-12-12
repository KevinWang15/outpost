//! Coding harness adapter trait and registry.
//!
//! Each coding tool (`claude`, `codex`, `kimi`, `deepseek`, `antigravity`, `pi`, `omp`, `opencode`, `nex`)
//! implements [`Harness`] to own its native conversation IDs, transcript store format, hooks,
//! MCP server injection, 3rd-party provider wiring, and ACP chat adapter.

pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod deepseek;
pub mod kimi;
pub mod opencode;
pub mod nex;
pub mod pi;

use crate::db::StoredSession;
use crate::error::MachineResult;
use crate::state::{ensure_private_dir, home_dir, shell_join, write_if_changed, StateDir};
use crate::stores::{Scan, ScanCache};
use futures_util::future::BoxFuture;
use outpost_protocol::harness::{DriverKind, HarnessDef, HarnessId};
use outpost_protocol::provider::Provider;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

    /// Resolve the native store path for this harness from `environment` and optional `cwd`.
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

    fn store_of(&self, session: &StoredSession) -> PathBuf {
        if let Some(dir) = session
            .storage
            .get(&self.definition().storage_key)
            .filter(|s| !s.is_empty())
        {
            return PathBuf::from(dir);
        }
        let mut env: BTreeMap<String, String> = std::env::vars().collect();
        for (k, v) in &session.config.launch.env {
            env.insert(k.clone(), v.clone());
        }
        PathBuf::from(self.home(&env, Some(Path::new(&session.root_dir))))
    }

    fn create<'a>(
        &'a self,
        _root: &'a str,
        _environment: &'a BTreeMap<String, String>,
        _executable: &'a Path,
    ) -> BoxFuture<'a, MachineResult<Option<String>>> {
        Box::pin(async { Ok(None) })
    }

    /// Whether `create()` spawns the coding tool and therefore requires the session's resolved
    /// provider and TLS environment (not just base env/storage) before creating a conversation.
    fn create_uses_provider_env(&self) -> bool {
        false
    }

    fn transcript(&self, _session: &StoredSession, _conversation: &str) -> Option<PathBuf> {
        None
    }

    /// First unread byte for files, or the last native sequence number for a database.
    fn transcript_offset(&self, session: &StoredSession, conversation: &str) -> u64 {
        self.transcript(session, conversation)
            .and_then(|path| std::fs::symlink_metadata(path).ok())
            .map(|meta| meta.len())
            .unwrap_or(0)
    }

    /// Committed records after a live cursor for non-file transcripts.
    fn transcript_records(
        &self,
        _session: &StoredSession,
        _conversation: &str,
        _after: u64,
    ) -> Option<Vec<(u64, Map<String, Value>)>> {
        None
    }

    fn open_conversation(&self, _pid: u32, _session: &StoredSession) -> Option<String> {
        None
    }

    fn hook_payload(&self, _session: &StoredSession, payload: Value) -> Option<Value> {
        Some(payload)
    }

    fn history_paths(&self, _home: &Path) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Validate the source against this configured store before any cached lookup or read.
    fn history_stat(&self, path: &Path, home: &Path, _cache: &ScanCache) -> MachineResult<(u64, String)> {
        crate::stores::confined(home, path)?;
        let meta = std::fs::symlink_metadata(path)?;
        Ok((meta.len(), crate::stores::file_mtime_ns(&meta)))
    }

    fn history_session(
        &self,
        _path: &Path,
        _home: &Path,
        _scan: &Scan,
        _cache: &ScanCache,
    ) -> MachineResult<NativeConversation>;

    fn ends_turn(&self, _record: &Map<String, Value>, _format: &str) -> bool {
        false
    }

    fn history_messages(&self, _record: &Map<String, Value>, _format: &str) -> Vec<HistoryMessage> {
        Vec::new()
    }

    fn history_bytes(&self, _path: &Path) -> MachineResult<Option<HistoryBytes>> {
        Ok(None)
    }

    fn mcp<'a>(&'a self, _launch: &'a LaunchContext) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Apply driver-specific configuration after provider environment resolution.
    fn configure_launch(&self, _launch: &mut LaunchContext, _driver: DriverKind) -> MachineResult<()> {
        Ok(())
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

    fn chat(
        &self,
        _state: &StateDir,
        executable: &Path,
        _launch: Option<&LaunchContext>,
    ) -> MachineResult<ChatLaunch> {
        let mut command = vec![executable.to_string_lossy().into_owned()];
        if let Some(ref acp) = self.definition().acp_args {
            command.extend(acp.iter().cloned());
        } else {
            command.push("acp".into());
        }
        Ok(ChatLaunch { command, env: BTreeMap::new() })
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
        _state: &'a StateDir,
        _environment: &'a mut BTreeMap<String, String>,
        _cwd: &'a Path,
        _outpost: &'a StdioLaunchServer,
        _hook: &'a [String],
        user_args: &'a [String],
    ) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async move { Ok(user_args.to_vec()) })
    }
}

static CLAUDE_ADAPTER: claude::ClaudeHarness = claude::ClaudeHarness;
static CODEX_ADAPTER: codex::CodexHarness = codex::CodexHarness;
static KIMI_ADAPTER: kimi::KimiHarness = kimi::KimiHarness;
static DEEPSEEK_ADAPTER: deepseek::DeepSeekHarness = deepseek::DeepSeekHarness;
static ANTIGRAVITY_ADAPTER: antigravity::AntigravityHarness = antigravity::AntigravityHarness;
static PI_ADAPTER: pi::PiHarness = pi::PiHarness;
static OMP_ADAPTER: pi::OmpHarness = pi::OmpHarness;
static OPENCODE_ADAPTER: opencode::OpenCodeHarness = opencode::OpenCodeHarness;
static NEX_ADAPTER: nex::NexHarness = nex::NexHarness;

pub fn get_harness(id: HarnessId) -> &'static dyn Harness {
    match id {
        HarnessId::Claude => &CLAUDE_ADAPTER,
        HarnessId::Codex => &CODEX_ADAPTER,
        HarnessId::Kimi => &KIMI_ADAPTER,
        HarnessId::Deepseek => &DEEPSEEK_ADAPTER,
        HarnessId::Antigravity => &ANTIGRAVITY_ADAPTER,
        HarnessId::Pi => &PI_ADAPTER,
        HarnessId::Omp => &OMP_ADAPTER,
        HarnessId::Opencode => &OPENCODE_ADAPTER,
        HarnessId::Nex => &NEX_ADAPTER,
    }
}

pub fn all_harnesses() -> [&'static dyn Harness; HarnessId::ALL.len()] {
    HarnessId::ALL.map(get_harness)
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

#[cfg(test)]
mod context_window_tests {
    use super::*;
    use outpost_protocol::provider::ProviderApi;
    use outpost_protocol::session::{DeliveryMode, LaunchSettings, SessionConfig};

    fn make_ctx(
        tmp: &Path,
        tool: HarnessId,
        model: Option<&str>,
        context_window: Option<u64>,
        provider: Option<Provider>,
    ) -> LaunchContext {
        let mut storage = BTreeMap::new();
        storage.insert(
            tool.storage_key().to_owned(),
            tmp.join("store").to_string_lossy().into_owned(),
        );
        LaunchContext {
            state: StateDir::from_path(tmp.join("state")),
            session: StoredSession {
                id: "sess-ctx".into(),
                name: "ctx-test".into(),
                tool,
                root_dir: tmp.to_string_lossy().into_owned(),
                created_at: "2026-12-25T00:00:00Z".into(),
                last_connected_at: None,
                storage,
                delivery: DeliveryMode::Auto,
                config: SessionConfig {
                    revision: 1,
                    launch: LaunchSettings {
                        model: model.map(str::to_owned),
                        context_window,
                        ..Default::default()
                    },
                },
                conversation: None,
                conversations: Vec::new(),
            },
            conversation: String::new(),
            executable: PathBuf::from(format!("/usr/bin/{}", tool.definition().command)),
            environment: BTreeMap::new(),
            outpost: StdioLaunchServer {
                name: "outpost".into(),
                command: "/usr/bin/outpost-terminal".into(),
                args: vec!["mcp".into()],
                env: BTreeMap::new(),
            },
            servers: Vec::new(),
            hook: vec!["/usr/bin/outpost-terminal".into(), "hook".into()],
            provider,
        }
    }

    fn sample_provider(api: ProviderApi, model: Option<&str>) -> Provider {
        Provider {
            id: "11111111111111111111111111111111".into(),
            name: "Gateway".into(),
            api,
            base_url: "https://gw.example.com/v1".into(),
            model: model.map(str::to_owned),
            skip_tls_verify: false,
            api_key: "sk-test-key-1234567890".into(),
        }
    }

    #[tokio::test]
    async fn all_eight_harnesses_wire_context_window_override() {
        let tmp = tempfile::tempdir().unwrap();

        // 1. Claude: sets CLAUDE_CODE_MAX_CONTEXT_TOKENS always, plus CLAUDE_CODE_AUTO_COMPACT_WINDOW in 100k..=1M.
        let claude = get_harness(HarnessId::Claude);
        let mut ctx = make_ctx(tmp.path(), HarnessId::Claude, Some("custom-model"), Some(500_000), None);
        claude.configure_launch(&mut ctx, DriverKind::Terminal).unwrap();
        assert_eq!(ctx.environment.get("CLAUDE_CODE_MAX_CONTEXT_TOKENS").map(String::as_str), Some("500000"));
        assert_eq!(ctx.environment.get("CLAUDE_CODE_AUTO_COMPACT_WINDOW").map(String::as_str), Some("500000"));

        let mut ctx_large = make_ctx(tmp.path(), HarnessId::Claude, None, Some(2_000_000), None);
        claude.configure_launch(&mut ctx_large, DriverKind::Chat).unwrap();
        assert_eq!(ctx_large.environment.get("CLAUDE_CODE_MAX_CONTEXT_TOKENS").map(String::as_str), Some("2000000"));
        assert!(!ctx_large.environment.contains_key("CLAUDE_CODE_AUTO_COMPACT_WINDOW"));

        // 2. Codex: Terminal -c model_context_window (+ content-hashed model_catalog_json when > 272K
        //    on custom models or above cached max_context_window), Chat CODEX_CONFIG (with and without provider).
        let codex = get_harness(HarnessId::Codex);

        // Fresh CODEX_HOME (no models_cache.json) + default provider: do NOT synthesize a stub over
        // Codex's compiled-in bundled OpenAI catalog.
        let mut ctx_fresh_default = make_ctx(tmp.path(), HarnessId::Codex, Some("gpt-6.2-sol"), Some(500_000), None);
        let fresh_args = codex.settings(&ctx_fresh_default);
        assert!(fresh_args.windows(2).any(|w| w == ["-c", "model_context_window=500000"]), "{fresh_args:?}");
        assert!(!fresh_args.iter().any(|a| a.starts_with("model_catalog_json=")), "{fresh_args:?}");
        codex.configure_launch(&mut ctx_fresh_default, DriverKind::Chat).unwrap();
        let fresh_cfg: Value = serde_json::from_str(&ctx_fresh_default.environment["CODEX_CONFIG"]).unwrap();
        assert_eq!(fresh_cfg["model_context_window"], 500_000);
        assert!(fresh_cfg.get("model_catalog_json").is_none());
        assert!(fresh_cfg.get("features").is_none());
        assert!(!fresh_args.iter().any(|a| a.starts_with("features.apps=")));

        // 3rd-party provider + custom model > 272K (even on fresh CODEX_HOME): emits content-hashed
        // model_catalog_json carrying Codex's embedded fallback system prompt.
        let ds_prov = sample_provider(ProviderApi::OpenAiResponses, Some("DeepSeek-V4.1-Flash-1214"));
        let ctx_custom = make_ctx(tmp.path(), HarnessId::Codex, Some("DeepSeek-V4.1-Flash-1214"), Some(800_000), Some(ds_prov.clone()));
        let args = codex.settings(&ctx_custom);
        assert!(args.windows(2).any(|w| w == ["-c", "model_context_window=800000"]), "{args:?}");
        let catalog_arg = args
            .iter()
            .find_map(|a| a.strip_prefix("model_catalog_json="))
            .expect("expected model_catalog_json for custom provider model > 272k");
        let catalog_path: String = serde_json::from_str(catalog_arg).unwrap();
        assert!(catalog_path.contains("model-catalog.") && catalog_path.ends_with(".json"), "{catalog_path}");
        let catalog_val: Value = serde_json::from_str(&std::fs::read_to_string(&catalog_path).unwrap()).unwrap();
        assert_eq!(catalog_val["models"][0]["slug"], "DeepSeek-V4.1-Flash-1214");
        assert_eq!(catalog_val["models"][0]["context_window"], 800_000);
        assert_eq!(catalog_val["models"][0]["max_context_window"], 800_000);
        let tmpl = catalog_val["models"][0]["model_messages"]["instructions_template"].as_str().unwrap();
        assert!(tmpl.contains("# AGENTS.md spec") && tmpl.contains("update_plan"), "missing full fallback prompt");

        // Content-addressed: repeated launch (provider Chat path) writes the exact same hashed file (zero duplicates).
        let ds_launch = codex.provider(&ctx_custom, &ds_prov).await.unwrap();
        assert!(ds_launch.args.windows(2).any(|w| w == ["-c", "features.apps=false"]), "{:?}", ds_launch.args);
        let ds_cfg: Value = serde_json::from_str(&ds_launch.chat_env["CODEX_CONFIG"]).unwrap();
        assert_eq!(ds_cfg["model_context_window"], 800_000);
        assert_eq!(ds_cfg["model_catalog_json"].as_str(), Some(catalog_path.as_str()));
        assert_eq!(ds_cfg["features"]["apps"], false);
        let codex_provider_files: Vec<_> = std::fs::read_dir(tmp.path().join("state/providers/codex"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(codex_provider_files.len(), 1, "expected deduplicated single hashed catalog file");

        // Smaller overrides (<= 272k) on custom models do not need model_catalog_json.
        let ctx_small = make_ctx(tmp.path(), HarnessId::Codex, Some("DeepSeek-V4.1-Flash-1214"), Some(200_000), Some(ds_prov));
        let args_small = codex.settings(&ctx_small);
        assert!(args_small.windows(2).any(|w| w == ["-c", "model_context_window=200000"]), "{args_small:?}");
        assert!(!args_small.iter().any(|a| a.starts_with("model_catalog_json=")), "{args_small:?}");

        // Cached built-in models: preserve cache, synthesize unknown slugs when cache confirms not built-in,
        // and bump cached model max_context_window only when exceeded.
        let cached_home = tmp.path().join("codex-cached");
        std::fs::create_dir_all(&cached_home).unwrap();
        std::fs::write(
            cached_home.join("models_cache.json"),
            serde_json::to_string(&json!({
                "models": [{
                    "slug": "gpt-6.2-sol",
                    "display_name": "GPT-6.2-Sol",
                    "description": null,
                    "supported_reasoning_levels": [],
                    "shell_type": "unified_exec",
                    "visibility": "list",
                    "supported_in_api": true,
                    "priority": 1,
                    "availability_nux": null,
                    "upgrade": null,
                    "model_messages": { "instructions_template": "cached-prompt" },
                    "support_verbosity": false,
                    "default_verbosity": null,
                    "apply_patch_tool_type": null,
                    "truncation_policy": { "mode": "tokens", "limit": 10000 },
                    "context_window": 500_000,
                    "max_context_window": 872_000,
                    "effective_context_window_percent": 95,
                    "experimental_supported_tools": []
                }]
            }))
            .unwrap(),
        )
        .unwrap();
        let mut ctx_within = make_ctx(tmp.path(), HarnessId::Codex, Some("gpt-6.2-sol"), Some(600_000), None);
        ctx_within.environment.insert("CODEX_HOME".into(), cached_home.to_string_lossy().into_owned());
        assert!(!codex.settings(&ctx_within).iter().any(|a| a.starts_with("model_catalog_json=")));

        let mut ctx_above = make_ctx(tmp.path(), HarnessId::Codex, Some("gpt-6.2-sol"), Some(1_000_000), None);
        ctx_above.environment.insert("CODEX_HOME".into(), cached_home.to_string_lossy().into_owned());
        let above_args = codex.settings(&ctx_above);
        let above_cat: String = serde_json::from_str(
            above_args.iter().find_map(|a| a.strip_prefix("model_catalog_json=")).unwrap(),
        )
        .unwrap();
        let above_val: Value = serde_json::from_str(&std::fs::read_to_string(&above_cat).unwrap()).unwrap();
        assert_eq!(above_val["models"][0]["max_context_window"], 1_000_000);
        assert_eq!(above_val["models"][0]["model_messages"]["instructions_template"], "cached-prompt");

        // Default provider with cache present + unknown slug > 272K -> synthesizes safely.
        let mut ctx_cached_custom = make_ctx(tmp.path(), HarnessId::Codex, Some("custom-lab-model"), Some(800_000), None);
        ctx_cached_custom.environment.insert("CODEX_HOME".into(), cached_home.to_string_lossy().into_owned());
        codex.configure_launch(&mut ctx_cached_custom, DriverKind::Chat).unwrap();
        let cached_custom_cfg: Value = serde_json::from_str(&ctx_cached_custom.environment["CODEX_CONFIG"]).unwrap();
        assert!(cached_custom_cfg["model_catalog_json"].as_str().is_some_and(|p| p.ends_with(".json")));

        let prov = sample_provider(ProviderApi::OpenAiResponses, Some("gpt-5"));
        let ctx_prov = make_ctx(tmp.path(), HarnessId::Codex, None, Some(1_000_000), Some(prov.clone()));
        let prov_launch = codex.provider(&ctx_prov, &prov).await.unwrap();
        let prov_cfg: Value = serde_json::from_str(&prov_launch.chat_env["CODEX_CONFIG"]).unwrap();
        assert_eq!(prov_cfg["model_context_window"], 1_000_000);
        assert!(prov_cfg["model_catalog_json"].as_str().is_some_and(|p| p.ends_with(".json")));

        // 3. Kimi: sets KIMI_MODEL_MAX_CONTEXT_SIZE in provider() and configure_launch().
        let kimi = get_harness(HarnessId::Kimi);
        let kimi_prov = sample_provider(ProviderApi::OpenAiCompletions, Some("kimi-k3"));
        let mut ctx = make_ctx(tmp.path(), HarnessId::Kimi, None, Some(500_000), Some(kimi_prov.clone()));
        let prov_launch = kimi.provider(&ctx, &kimi_prov).await.unwrap();
        assert_eq!(prov_launch.env.get("KIMI_MODEL_MAX_CONTEXT_SIZE").map(String::as_str), Some("500000"));
        kimi.configure_launch(&mut ctx, DriverKind::Terminal).unwrap();
        assert_eq!(ctx.environment.get("KIMI_MODEL_MAX_CONTEXT_SIZE").map(String::as_str), Some("500000"));

        // 4. DeepSeek: embeds contextWindow in provider patch AND generates default-provider patch when provider is None.
        let dsh = get_harness(HarnessId::Deepseek);
        let mut ctx_default = make_ctx(tmp.path(), HarnessId::Deepseek, Some("deepseek-chat"), Some(500_000), None);
        dsh.configure_launch(&mut ctx_default, DriverKind::Chat).unwrap();
        let default_patch = std::fs::read_to_string(&ctx_default.environment["OUTPOST_DSH_PATCH"]).unwrap();
        assert!(default_patch.contains("defaultContextWindow: 500000"), "{default_patch}");
        assert!(default_patch.contains("deepseek-flash") && default_patch.contains("deepseek-v4-pro"), "{default_patch}");
        assert!(default_patch.contains("deepseek-chat"), "{default_patch}");

        let dsh_prov = sample_provider(ProviderApi::OpenAiCompletions, Some("my-model"));
        let ctx_prov = make_ctx(tmp.path(), HarnessId::Deepseek, None, Some(1_000_000), Some(dsh_prov.clone()));
        let prov_launch = dsh.provider(&ctx_prov, &dsh_prov).await.unwrap();
        let prov_patch = std::fs::read_to_string(&prov_launch.chat_env["OUTPOST_DSH_PATCH"]).unwrap();
        assert!(prov_patch.contains("contextWindow: 1000000"), "{prov_patch}");

        let gem_prov = sample_provider(ProviderApi::Gemini, Some("gemini-2.5-pro"));
        let gem_patch = deepseek::deepseek_provider_patch(&gem_prov, Some("gemini-2.5-pro"), Some(200_000), None);
        assert!(gem_patch.contains("contextWindow: 200000"), "{gem_patch}");

        // 5. Antigravity: sets AGY_CLI_AUTO_COMPACT_OVERRIDE.
        let agy = get_harness(HarnessId::Antigravity);
        let mut ctx = make_ctx(tmp.path(), HarnessId::Antigravity, None, Some(500_000), None);
        agy.configure_launch(&mut ctx, DriverKind::Terminal).unwrap();
        assert_eq!(ctx.environment.get("AGY_CLI_AUTO_COMPACT_OVERRIDE").map(String::as_str), Some("500000"));

        // 6. Pi: sets OUTPOST_PI_CONTEXT_WINDOW and contextWindow in OUTPOST_PI_PROVIDER.
        let pi_h = get_harness(HarnessId::Pi);
        let pi_prov = sample_provider(ProviderApi::Anthropic, Some("my-claude"));
        let mut ctx = make_ctx(tmp.path(), HarnessId::Pi, None, Some(500_000), Some(pi_prov.clone()));
        let prov_launch = pi_h.provider(&ctx, &pi_prov).await.unwrap();
        let spec: Value = serde_json::from_str(&prov_launch.env["OUTPOST_PI_PROVIDER"]).unwrap();
        assert_eq!(spec["contextWindow"], 500_000);
        pi_h.configure_launch(&mut ctx, DriverKind::Terminal).unwrap();
        assert_eq!(ctx.environment.get("OUTPOST_PI_CONTEXT_WINDOW").map(String::as_str), Some("500000"));

        // 7. omp: sets OUTPOST_PI_CONTEXT_WINDOW AND loads -e outpost.js in Chat even without a provider!
        let omp = get_harness(HarnessId::Omp);
        let mut ctx = make_ctx(tmp.path(), HarnessId::Omp, None, Some(1_000_000), None);
        omp.configure_launch(&mut ctx, DriverKind::Chat).unwrap();
        assert_eq!(ctx.environment.get("OUTPOST_PI_CONTEXT_WINDOW").map(String::as_str), Some("1000000"));
        let chat = omp.chat(&ctx.state, &ctx.executable, Some(&ctx)).unwrap();
        assert!(chat.command.contains(&"--mode".to_owned()) && chat.command.contains(&"-e".to_owned()), "{:?}", chat.command);

        // 8. OpenCode: sets limit.{context,input,output} for both 3rd-party provider and built-in provider/model.
        let oc = get_harness(HarnessId::Opencode);
        let oc_prov = sample_provider(ProviderApi::Anthropic, Some("my-model"));
        let ctx_prov = make_ctx(tmp.path(), HarnessId::Opencode, None, Some(500_000), Some(oc_prov.clone()));
        let prov_launch = oc.provider(&ctx_prov, &oc_prov).await.unwrap();
        let cfg: Value = serde_json::from_str(&prov_launch.env["OPENCODE_CONFIG_CONTENT"]).unwrap();
        assert_eq!(cfg["provider"]["outpost"]["models"]["my-model"]["limit"]["context"], 500_000);
        assert_eq!(cfg["provider"]["outpost"]["models"]["my-model"]["limit"]["output"], 65_536);

        let mut ctx_builtin = make_ctx(
            tmp.path(),
            HarnessId::Opencode,
            Some("anthropic/claude-sonnet-4-5"),
            Some(200_000),
            None,
        );
        oc.configure_launch(&mut ctx_builtin, DriverKind::Terminal).unwrap();
        let cfg_b: Value = serde_json::from_str(&ctx_builtin.environment["OPENCODE_CONFIG_CONTENT"]).unwrap();
        assert_eq!(cfg_b["provider"]["anthropic"]["models"]["claude-sonnet-4-5"]["limit"]["context"], 200_000);
        assert_eq!(cfg_b["provider"]["anthropic"]["models"]["claude-sonnet-4-5"]["limit"]["output"], 50_000);
        assert!(cfg_b["provider"]["anthropic"]["models"]["claude-sonnet-4-5"]["limit"].get("input").is_none());

        // 9. Nex: writes provider.context_windows {".*": tokens} into overlay HOME (with and without provider).
        let nex = get_harness(HarnessId::Nex);
        let nex_prov = sample_provider(ProviderApi::OpenAiResponses, Some("nex-model"));
        let ctx_nex_prov = make_ctx(tmp.path(), HarnessId::Nex, None, Some(500_000), Some(nex_prov.clone()));
        let nex_launch = nex.provider(&ctx_nex_prov, &nex_prov).await.unwrap();
        let nex_cfg: Value = serde_json::from_str(
            &std::fs::read_to_string(Path::new(&nex_launch.env["HOME"]).join(".config/nex/config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(nex_cfg["provider"]["context_windows"][".*"], 500_000);

        let mut ctx_nex_def = make_ctx(tmp.path(), HarnessId::Nex, Some("my-nex"), Some(256_000), None);
        nex.configure_launch(&mut ctx_nex_def, DriverKind::Terminal).unwrap();
        let nex_def_cfg: Value = serde_json::from_str(
            &std::fs::read_to_string(Path::new(&ctx_nex_def.environment["HOME"]).join(".config/nex/config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(nex_def_cfg["provider"]["model"], "my-nex");
        assert_eq!(nex_def_cfg["provider"]["context_windows"][".*"], 256_000);

        // Outpost-private plumbing vars must not leak into sessions without a context window override.
        let mut pi_clean = make_ctx(tmp.path(), HarnessId::Pi, None, None, None);
        pi_clean.environment.insert("OUTPOST_PI_CONTEXT_WINDOW".into(), "999999".into());
        pi_h.configure_launch(&mut pi_clean, DriverKind::Terminal).unwrap();
        assert!(!pi_clean.environment.contains_key("OUTPOST_PI_CONTEXT_WINDOW"));

        let mut dsh_clean = make_ctx(tmp.path(), HarnessId::Deepseek, None, None, None);
        dsh_clean.environment.insert("OUTPOST_DSH_PATCH".into(), "/tmp/stale.yml".into());
        dsh.configure_launch(&mut dsh_clean, DriverKind::Chat).unwrap();
        assert!(!dsh_clean.environment.contains_key("OUTPOST_DSH_PATCH"));
    }

    #[tokio::test]
    async fn all_eight_harnesses_wire_reasoning_effort_override() {
        let tmp = tempfile::tempdir().unwrap();
        let make_eff_ctx = |tool: HarnessId,
                            model: Option<&str>,
                            effort: Option<&str>,
                            provider: Option<Provider>| {
            let mut ctx = make_ctx(tmp.path(), tool, model, None, provider);
            ctx.session.config.launch.reasoning_effort = effort.map(str::to_owned);
            ctx
        };

        // 1. Claude: Terminal passes --effort <level>.
        let claude = get_harness(HarnessId::Claude);
        let ctx = make_eff_ctx(HarnessId::Claude, Some("opus"), Some("max"), None);
        let args = claude.settings(&ctx);
        assert!(args.windows(2).any(|w| w == ["--effort", "max"]), "{args:?}");

        // 2. Codex: Terminal -c model_reasoning_effort, Chat CODEX_CONFIG (with & without provider), off -> none.
        let codex = get_harness(HarnessId::Codex);
        let mut ctx = make_eff_ctx(HarnessId::Codex, Some("o3"), Some("xhigh"), None);
        let args = codex.settings(&ctx);
        assert!(args.windows(2).any(|w| w == ["-c", "model_reasoning_effort=\"xhigh\""]), "{args:?}");
        codex.configure_launch(&mut ctx, DriverKind::Chat).unwrap();
        let cfg: Value = serde_json::from_str(&ctx.environment["CODEX_CONFIG"]).unwrap();
        assert_eq!(cfg["model_reasoning_effort"], "xhigh");

        let ctx_off = make_eff_ctx(HarnessId::Codex, None, Some("off"), None);
        let args_off = codex.settings(&ctx_off);
        assert!(args_off.windows(2).any(|w| w == ["-c", "model_reasoning_effort=\"none\""]), "{args_off:?}");

        let prov = sample_provider(ProviderApi::OpenAiResponses, Some("gpt-5"));
        let ctx_prov = make_eff_ctx(HarnessId::Codex, None, Some("high"), Some(prov.clone()));
        let prov_launch = codex.provider(&ctx_prov, &prov).await.unwrap();
        let prov_cfg: Value = serde_json::from_str(&prov_launch.chat_env["CODEX_CONFIG"]).unwrap();
        assert_eq!(prov_cfg["model_reasoning_effort"], "high");

        // 3. Kimi: sets KIMI_MODEL_THINKING_EFFORT in configure_launch() and provider(), none -> off.
        let kimi = get_harness(HarnessId::Kimi);
        let kimi_prov = sample_provider(ProviderApi::OpenAiCompletions, Some("kimi-k3"));
        let mut ctx = make_eff_ctx(HarnessId::Kimi, None, Some("low"), Some(kimi_prov.clone()));
        let prov_launch = kimi.provider(&ctx, &kimi_prov).await.unwrap();
        assert_eq!(prov_launch.env.get("KIMI_MODEL_THINKING_EFFORT").map(String::as_str), Some("low"));
        kimi.configure_launch(&mut ctx, DriverKind::Terminal).unwrap();
        assert_eq!(ctx.environment.get("KIMI_MODEL_THINKING_EFFORT").map(String::as_str), Some("low"));

        let mut ctx_none = make_eff_ctx(HarnessId::Kimi, None, Some("none"), None);
        kimi.configure_launch(&mut ctx_none, DriverKind::Terminal).unwrap();
        assert_eq!(ctx_none.environment.get("KIMI_MODEL_THINKING_EFFORT").map(String::as_str), Some("off"));

        // 4. DeepSeek: default patch supports off/low/high/max (none -> off); unsupported official value
        // skips patch safely so ACP warns cleanly; 3rd-party provider declares reasoningEfforts.
        let dsh = get_harness(HarnessId::Deepseek);
        let mut ctx_default = make_eff_ctx(HarnessId::Deepseek, None, Some("none"), None);
        dsh.configure_launch(&mut ctx_default, DriverKind::Chat).unwrap();
        let default_patch = std::fs::read_to_string(&ctx_default.environment["OUTPOST_DSH_PATCH"]).unwrap();
        assert!(default_patch.contains("reasoningEffort: \"off\""), "{default_patch}");

        let mut ctx_unsupported = make_eff_ctx(HarnessId::Deepseek, None, Some("medium"), None);
        dsh.configure_launch(&mut ctx_unsupported, DriverKind::Chat).unwrap();
        assert!(!ctx_unsupported.environment.contains_key("OUTPOST_DSH_PATCH"));

        let dsh_prov = sample_provider(ProviderApi::OpenAiCompletions, Some("my-model"));
        let ctx_prov = make_eff_ctx(HarnessId::Deepseek, None, Some("xhigh"), Some(dsh_prov.clone()));
        let prov_launch = dsh.provider(&ctx_prov, &dsh_prov).await.unwrap();
        let prov_patch = std::fs::read_to_string(&prov_launch.chat_env["OUTPOST_DSH_PATCH"]).unwrap();
        assert!(prov_patch.contains("reasoningEfforts:"), "{prov_patch}");
        assert!(prov_patch.contains("reasoningEffort: \"xhigh\""), "{prov_patch}");

        // 5. Antigravity: Terminal passes --effort (off -> none).
        let agy = get_harness(HarnessId::Antigravity);
        let ctx = make_eff_ctx(HarnessId::Antigravity, Some("gemini-4-neon"), Some("xhigh"), None);
        let args = agy.settings(&ctx);
        assert!(args.windows(2).any(|w| w == ["--effort", "xhigh"]), "{args:?}");
        let ctx_off = make_eff_ctx(HarnessId::Antigravity, None, Some("off"), None);
        assert!(agy.settings(&ctx_off).windows(2).any(|w| w == ["--effort", "none"]));

        // 6. Pi: Terminal passes --thinking (none -> off), Chat sets OUTPOST_PI_THINKING, no env leakage.
        let pi_h = get_harness(HarnessId::Pi);
        let mut ctx = make_eff_ctx(HarnessId::Pi, None, Some("none"), None);
        let args = pi_h.settings(&ctx);
        assert!(args.windows(2).any(|w| w == ["--thinking", "off"]), "{args:?}");
        pi_h.configure_launch(&mut ctx, DriverKind::Chat).unwrap();
        assert_eq!(ctx.environment.get("OUTPOST_PI_THINKING").map(String::as_str), Some("off"));

        let mut pi_clean = make_eff_ctx(HarnessId::Pi, None, None, None);
        pi_clean.environment.insert("OUTPOST_PI_THINKING".into(), "high".into());
        pi_h.configure_launch(&mut pi_clean, DriverKind::Chat).unwrap();
        assert!(!pi_clean.environment.contains_key("OUTPOST_PI_THINKING"));

        // 7. omp: Terminal passes --thinking (none -> off) AND Chat passes --mode acp --thinking=<level>.
        let omp = get_harness(HarnessId::Omp);
        let ctx = make_eff_ctx(HarnessId::Omp, None, Some("high"), None);
        assert!(omp.settings(&ctx).windows(2).any(|w| w == ["--thinking", "high"]));
        let chat = omp.chat(&ctx.state, &ctx.executable, Some(&ctx)).unwrap();
        assert!(chat.command.contains(&"--mode".to_owned()) && chat.command.contains(&"--thinking=high".to_owned()), "{:?}", chat.command);

        // 8. OpenCode: sets reasoning, options, variants, and agent.{build,plan}.variant for 3rd-party
        // providers and agent.{build,plan}.variant for built-in models.
        let oc = get_harness(HarnessId::Opencode);
        for (api, expected_key) in [
            (ProviderApi::OpenAiCompletions, "reasoningEffort"),
            (ProviderApi::OpenAiResponses, "reasoningEffort"),
            (ProviderApi::Anthropic, "effort"),
            (ProviderApi::Gemini, "thinkingConfig"),
        ] {
            let oc_prov = sample_provider(api, Some("my-model"));
            let ctx_prov = make_eff_ctx(HarnessId::Opencode, None, Some("high"), Some(oc_prov.clone()));
            let prov_launch = oc.provider(&ctx_prov, &oc_prov).await.unwrap();
            let cfg: Value = serde_json::from_str(&prov_launch.env["OPENCODE_CONFIG_CONTENT"]).unwrap();
            let model_cfg = &cfg["provider"]["outpost"]["models"]["my-model"];
            assert_eq!(model_cfg["reasoning"], true);
            assert!(model_cfg["options"].get(expected_key).is_some(), "{api:?}: {model_cfg}");
            assert!(model_cfg["variants"].get("high").is_some(), "{api:?}: {model_cfg}");
            assert_eq!(cfg["agent"]["build"]["variant"], "high");
            assert_eq!(cfg["agent"]["plan"]["variant"], "high");
        }

        // OpenCode "off" maps to OpenAI "none" and omits reasoningSummary on Responses.
        let oc_resp_prov = sample_provider(ProviderApi::OpenAiResponses, Some("gpt-5"));
        let ctx_oc_off = make_eff_ctx(HarnessId::Opencode, None, Some("off"), Some(oc_resp_prov.clone()));
        let prov_off = oc.provider(&ctx_oc_off, &oc_resp_prov).await.unwrap();
        let cfg_off: Value = serde_json::from_str(&prov_off.env["OPENCODE_CONFIG_CONTENT"]).unwrap();
        let off_opts = &cfg_off["provider"]["outpost"]["models"]["gpt-5"]["options"];
        assert_eq!(off_opts["reasoningEffort"], "none");
        assert!(off_opts.get("reasoningSummary").is_none(), "{off_opts}");

        let mut ctx_builtin = make_eff_ctx(
            HarnessId::Opencode,
            Some("anthropic/claude-sonnet-4-6"),
            Some("max"),
            None,
        );
        oc.configure_launch(&mut ctx_builtin, DriverKind::Terminal).unwrap();
        let cfg_b: Value = serde_json::from_str(&ctx_builtin.environment["OPENCODE_CONFIG_CONTENT"]).unwrap();
        assert_eq!(cfg_b["agent"]["build"]["model"], "anthropic/claude-sonnet-4-6");
        assert_eq!(cfg_b["agent"]["build"]["variant"], "max");
        assert_eq!(cfg_b["agent"]["plan"]["variant"], "max");

        // 9. Nex: writes `model[effort]` in overlay HOME `.config/nex/config.json` (off -> none,
        // replacing any prior `[effort]` suffix).
        let nex = get_harness(HarnessId::Nex);
        let mut ctx_nex = make_eff_ctx(HarnessId::Nex, Some("glm-5.2[medium]"), Some("low"), None);
        nex.configure_launch(&mut ctx_nex, DriverKind::Terminal).unwrap();
        let nex_cfg: Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::PathBuf::from(&ctx_nex.environment["HOME"]).join(".config/nex/config.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(nex_cfg["provider"]["model"], "glm-5.2[low]");

        let nex_prov = sample_provider(ProviderApi::OpenAiResponses, Some("gpt-5"));
        let ctx_nex_prov = make_eff_ctx(HarnessId::Nex, None, Some("off"), Some(nex_prov.clone()));
        let prov_nex = nex.provider(&ctx_nex_prov, &nex_prov).await.unwrap();
        let nex_prov_cfg: Value = serde_json::from_str(
            &std::fs::read_to_string(
                std::path::PathBuf::from(&prov_nex.env["HOME"]).join(".config/nex/config.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(nex_prov_cfg["provider"]["model"], "gpt-5[none]");
    }
}
