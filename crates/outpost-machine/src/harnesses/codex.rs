//! Codex harness adapter: `state_5.sqlite` read-only thread index + `rollout-*.jsonl`,
//! `codex app-server` `hooks/list` trusted-hash handshake, `-c mcp_servers` / `model_providers.outpost`,
//! `TERM_PROGRAM=Outpost`/`KITTY_WINDOW_ID=0`, and native `agent codex` ACP bridge.

pub(crate) mod visualization;

use crate::db::StoredSession;
use crate::error::{MachineError, MachineResult};
use crate::harnesses::{
    hook_command, ChatLaunch, Harness, HistoryMessage, HistoryMessageKind, HistoryMessageRole,
    LaunchContext, LaunchMcpServer, NativeConversation, ProviderLaunch, StdioLaunchServer,
};
use crate::providers::write_hashed_provider_file;
use crate::rpc::with_rpc;
use crate::state::{home_dir, StateDir};
use crate::stores::{
    glob_confined, join_extracted_strings, timestamp_from_system_time, timestamp_from_value,
    visit_lines, Scan, ScanCache,
};
use futures_util::future::BoxFuture;
use outpost_protocol::harness::{map_reasoning_effort_for_harness, DriverKind, HarnessId};
use outpost_protocol::provider::Provider;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct CodexHarness;

/// Codex's `model_info_from_slug` fallback sets `max_context_window = 272_000` for unknown models
/// and `with_config_overrides` clamps `-c model_context_window` against `max_context_window`.
/// Anything higher therefore requires a `model_catalog_json` entry raising `max_context_window`.
const CODEX_FALLBACK_MAX_CONTEXT_WINDOW: u64 = 272_000;

/// Workaround for Codex CLI's `model_catalog_json` schema requirement:
///
/// Upstream Codex (`0.180.0`, `codex-rs/models-manager/src/model_info.rs`) hardcodes
/// `max_context_window: Some(272_000)` inside `model_info_from_slug()` instead of `None`, so
/// `-c model_context_window=<N>` cannot raise an unknown/custom model above 272K (`258K` usable).
/// The only escape hatch Codex exposes is `-c model_catalog_json=<path>`, whose deserializer
/// (`ModelsResponse`) strictly requires every model entry to provide `base_instructions` or
/// `model_messages.instructions_template`, while Codex's own built-in fallback `prompt.md` is
/// compiled into the `codex` binary via `include_str!` and not readable at runtime.
///
/// To avoid losing Codex's full coding-agent system prompt (`AGENTS.md` scoping, `update_plan`,
/// `apply_patch`, shell guidelines) on new custom-model sessions with `context_window > 272_000`,
/// we embed a copy of Codex CLI's Apache-2.0 `models-manager/prompt.md` here. User-configured
/// `model_instructions_file` in `CODEX_HOME/config.toml` still overrides this automatically via
/// Codex's `with_config_overrides()`.
///
/// Removal condition: drop this file and synthetic catalog generation once upstream Codex stops
/// clamping `-c model_context_window` on `ModelOrigin::Synthetic` models (`max_context_window: None`).
const CODEX_CUSTOM_MODEL_BASE_INSTRUCTIONS: &str = include_str!("codex_fallback_prompt.md");

fn codex_home_for_launch(launch: &LaunchContext) -> PathBuf {
    if let Some(env_home) = launch
        .environment
        .get("CODEX_HOME")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        return PathBuf::from(env_home);
    }
    let stored = launch.session.primary_storage_home();
    if !stored.trim().is_empty() {
        return PathBuf::from(stored);
    }
    home_dir().join(".codex")
}

/// Read top-level `model = "..."` from `CODEX_HOME/config.toml` (ignoring table sections).
fn read_codex_config_model(codex_home: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(codex_home.join("config.toml")).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            break;
        }
        let Some((key, rest)) = trimmed.split_once('=') else {
            continue;
        };
        if key.trim() != "model" {
            continue;
        }
        let val = rest.trim();
        let unquoted = if let Some(inner) = val.strip_prefix('"') {
            inner.split('"').next()
        } else if let Some(inner) = val.strip_prefix('\'') {
            inner.split('\'').next()
        } else {
            None
        };
        if let Some(m) = unquoted.map(str::trim).filter(|s| !s.is_empty()) {
            return Some(m.to_owned());
        }
    }
    None
}

fn target_codex_model(launch: &LaunchContext, codex_home: &Path) -> Option<String> {
    launch
        .session
        .config
        .launch
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            launch
                .provider
                .as_ref()
                .and_then(|p| p.model.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .or_else(|| read_codex_config_model(codex_home))
}

fn has_valid_catalog_instructions(entry: &Value) -> bool {
    let has_base = entry
        .get("base_instructions")
        .and_then(Value::as_str)
        .is_some();
    let has_template = entry
        .get("model_messages")
        .and_then(Value::as_object)
        .and_then(|m| m.get("instructions_template"))
        .and_then(Value::as_str)
        .is_some();
    has_base || has_template
}

fn read_codex_cached_models(codex_home: &Path) -> Vec<Value> {
    let Ok(raw) = std::fs::read_to_string(codex_home.join("models_cache.json")) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return Vec::new();
    };
    let Some(models) = parsed.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    models
        .iter()
        .filter(|m| {
            m.get("slug")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
                && has_valid_catalog_instructions(m)
        })
        .cloned()
        .collect()
}

fn find_model_by_longest_prefix(models: &[Value], slug: &str) -> Option<(usize, bool)> {
    let mut best: Option<(usize, usize, bool)> = None;
    for (idx, cand) in models.iter().enumerate() {
        let Some(cslug) = cand.get("slug").and_then(Value::as_str) else {
            continue;
        };
        if !slug.starts_with(cslug) {
            continue;
        }
        let exact = slug == cslug;
        let better = match best {
            None => true,
            Some((_, best_len, best_exact)) => {
                (exact && !best_exact) || (exact == best_exact && cslug.len() > best_len)
            }
        };
        if better {
            best = Some((idx, cslug.len(), exact));
        }
    }
    best.map(|(idx, _, exact)| (idx, exact))
}

/// Mirror Codex's `find_model_from_candidates` (exact/longest-prefix, then single `ns/slug` suffix).
fn find_matching_cached_model(models: &[Value], slug: &str) -> Option<(usize, bool)> {
    if let Some(found) = find_model_by_longest_prefix(models, slug) {
        return Some(found);
    }
    let (ns, suffix) = slug.split_once('/')?;
    if suffix.contains('/')
        || ns.is_empty()
        || !ns
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    find_model_by_longest_prefix(models, suffix).map(|(idx, _)| (idx, false))
}

fn synthetic_codex_model_info(slug: &str, context_window: u64) -> Value {
    json!({
        "slug": slug,
        "display_name": slug,
        "description": Value::Null,
        "default_reasoning_level": Value::Null,
        "supported_reasoning_levels": [
            { "effort": "minimal", "description": "Fast responses with minimal reasoning" },
            { "effort": "low", "description": "Fast responses with lighter reasoning" },
            { "effort": "medium", "description": "Balances speed and reasoning depth" },
            { "effort": "high", "description": "Greater reasoning depth" },
            { "effort": "xhigh", "description": "Extra high reasoning depth" },
            { "effort": "max", "description": "Maximum reasoning depth" }
        ],
        "shell_type": "unified_exec",
        "visibility": "list",
        "supported_in_api": true,
        "priority": 1,
        "availability_nux": Value::Null,
        "upgrade": Value::Null,
        "model_messages": {
            "instructions_template": CODEX_CUSTOM_MODEL_BASE_INSTRUCTIONS
        },
        "include_skills_usage_instructions": false,
        "include_plugin_usage_instructions": false,
        "include_apps_usage_instructions": false,
        "supports_reasoning_summary_parameter": true,
        "default_reasoning_summary": "auto",
        "support_verbosity": false,
        "default_verbosity": Value::Null,
        "apply_patch_tool_type": Value::Null,
        "web_search_tool_type": "text",
        "truncation_policy": { "mode": "bytes", "limit": 10_000 },
        "supports_image_detail_original": false,
        "context_window": context_window,
        "max_context_window": context_window,
        "auto_compact_token_limit": Value::Null,
        "effective_context_window_percent": 95,
        "experimental_supported_tools": []
    })
}

/// Generate a content-addressed `model_catalog_json` file under `~/.outpost/providers/codex/`
/// whenever `context_window` would otherwise be clamped by Codex's `max_context_window`
/// (e.g., `272_000` for custom/unknown models, or a cached model's smaller `max_context_window`).
pub fn codex_model_catalog_override(launch: &LaunchContext) -> MachineResult<Option<PathBuf>> {
    let Some(tokens) = launch.session.config.launch.context_window else {
        return Ok(None);
    };
    let codex_home = codex_home_for_launch(launch);
    let target_model = target_codex_model(launch, &codex_home);
    let mut models = read_codex_cached_models(&codex_home);
    let has_cache = !models.is_empty();

    let needs_override = match target_model.as_deref() {
        Some(slug) => {
            if let Some((idx, is_exact)) = find_matching_cached_model(&models, slug) {
                let existing_cap = models[idx]
                    .get("max_context_window")
                    .and_then(Value::as_u64);
                if existing_cap.is_some_and(|cap| cap < tokens) {
                    if is_exact {
                        if let Some(obj) = models[idx].as_object_mut() {
                            obj.insert("context_window".into(), json!(tokens));
                            obj.insert("max_context_window".into(), json!(tokens));
                        }
                    } else {
                        let mut cloned = models[idx].clone();
                        if let Some(obj) = cloned.as_object_mut() {
                            obj.insert("slug".into(), json!(slug));
                            obj.insert("display_name".into(), json!(slug));
                            obj.insert("context_window".into(), json!(tokens));
                            obj.insert("max_context_window".into(), json!(tokens));
                        }
                        models.push(cloned);
                    }
                    true
                } else {
                    false
                }
            } else if tokens > CODEX_FALLBACK_MAX_CONTEXT_WINDOW
                && (launch.provider.is_some() || has_cache)
            {
                // Only synthesize a fallback entry when using a 3rd-party provider or when
                // `models_cache.json` exists and confirms `slug` is not a built-in OpenAI model.
                // On a brand-new `CODEX_HOME` with default provider (`models_cache.json` absent),
                // leave Codex on its compiled-in bundled OpenAI catalog (which already allows up
                // to 872K and carries full OpenAI tool/prompt metadata).
                models.push(synthetic_codex_model_info(slug, tokens));
                true
            } else {
                false
            }
        }
        None => {
            let mut bumped = false;
            for entry in &mut models {
                if entry
                    .get("max_context_window")
                    .and_then(Value::as_u64)
                    .is_some_and(|cap| cap < tokens)
                    && let Some(obj) = entry.as_object_mut()
                {
                    obj.insert("max_context_window".into(), json!(tokens));
                    bumped = true;
                }
            }
            bumped
        }
    };

    if !needs_override || models.is_empty() {
        return Ok(None);
    }

    let content = serde_json::to_string(&json!({ "models": models }))?;
    let path = write_hashed_provider_file(&launch.state, "codex", "model-catalog", "json", &content)?;
    let abs = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|d| d.join(&path))
            .unwrap_or(path)
    };
    Ok(Some(abs))
}

/// Serialize a JSON-shaped value into Codex's `-c` inline TOML override syntax.
pub fn toml_inline(value: &Value) -> MachineResult<String> {
    match value {
        Value::String(s) => Ok(serde_json::to_string(s)?),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Array(arr) => {
            let parts: MachineResult<Vec<String>> = arr.iter().map(toml_inline).collect();
            Ok(format!("[{}]", parts?.join(",")))
        }
        Value::Object(map) => {
            let mut entries = Vec::with_capacity(map.len());
            for (k, v) in map {
                entries.push(format!("{}={}", serde_json::to_string(k)?, toml_inline(v)?));
            }
            Ok(format!("{{{}}}", entries.join(",")))
        }
        Value::Null => Err(MachineError::bad_request(
            "Unsupported Codex configuration value",
        )),
    }
}

fn is_injected_context(payload: &Map<String, Value>) -> bool {
    let parts = payload
        .get("internal_chat_message_metadata_passthrough")
        .and_then(Value::as_object)
        .and_then(|m| m.get("content_item_metadata"))
        .and_then(Value::as_array);
    let Some(parts) = parts else {
        return false;
    };
    !parts.is_empty()
        && parts.iter().all(|p| {
            p.as_object()
                .and_then(|o| o.get("provenance"))
                .and_then(Value::as_object)
                .and_then(|pr| pr.get("type"))
                .and_then(Value::as_str)
                .is_some_and(|t| t != "user")
        })
}

fn mcp_config_args(list: &[LaunchMcpServer]) -> MachineResult<Vec<String>> {
    let mut out = Vec::with_capacity(list.len() * 2);
    for server in list {
        let (name, val) = match server {
            LaunchMcpServer::Http { name, url, headers } => {
                (name.as_str(), json!({ "url": url, "http_headers": headers }))
            }
            LaunchMcpServer::Stdio(s) => (
                s.name.as_str(),
                json!({ "command": s.command, "args": s.args, "env": s.env }),
            ),
        };
        out.push("-c".into());
        out.push(format!("mcp_servers.{name}={}", toml_inline(&val)?));
    }
    Ok(out)
}

fn read_session_meta(path: &Path) -> Option<Map<String, Value>> {
    let mut found = None;
    visit_lines(path, 0, |line| {
        if let Some(rec) = line.record
            && rec.get("type").and_then(Value::as_str) == Some("session_meta")
            && let Some(payload) = rec.get("payload").and_then(Value::as_object)
            && payload
                .get("id")
                .and_then(Value::as_str)
                .is_some_and(|id| HarnessId::Codex.valid_native_id(id))
        {
            found = Some(payload.clone());
        }
        false // session_meta is always line 0
    });
    found
}

async fn probe_codex_hooks(
    launch: &LaunchContext,
    command: &str,
    hooks_toml: &str,
    events: &[(&str, &str)],
) -> MachineResult<Vec<String>> {
    let mut options = Vec::with_capacity(events.len() * 2);
    for (config_name, _) in events {
        options.push("-c".into());
        options.push(format!("hooks.{config_name}={hooks_toml}"));
    }
    let mut cmd = vec![
        launch.executable.to_string_lossy().into_owned(),
        "app-server".into(),
    ];
    cmd.extend(options.iter().cloned());

    let root_dir = launch.session.root_dir.clone();
    let root_for_call = root_dir.clone();
    let listed = with_rpc(
        &cmd,
        &launch.environment,
        Path::new(&root_dir),
        |rpc| async move {
            rpc.call(
                "initialize",
                json!({
                    "clientInfo": { "name": "outpost", "version": env!("CARGO_PKG_VERSION") },
                    "capabilities": { "experimentalApi": true },
                }),
            )
            .await?;
            rpc.notify("initialized", json!({}));
            rpc.call("hooks/list", json!({ "cwds": [root_for_call] })).await
        },
    )
    .await?;

    let mut trusted = Map::new();
    let mut has_start = false;
    if let Some(entries) = listed.get("data").and_then(Value::as_array) {
        for entry in entries {
            let Some(hooks) = entry.get("hooks").and_then(Value::as_array) else {
                continue;
            };
            for h in hooks {
                let Some(obj) = h.as_object() else {
                    continue;
                };
                let event = obj.get("eventName").and_then(Value::as_str);
                if event.is_some_and(|ev| events.iter().any(|(_, listed_ev)| *listed_ev == ev))
                    && obj.get("source").and_then(Value::as_str) == Some("sessionFlags")
                    && obj.get("command").and_then(Value::as_str) == Some(command)
                {
                    has_start |= event == Some("sessionStart");
                    let key = obj.get("key").and_then(Value::as_str).ok_or_else(|| {
                        MachineError::conflict("Codex returned invalid hook metadata")
                    })?;
                    let hash = obj
                        .get("currentHash")
                        .and_then(Value::as_str)
                        .filter(|s| s.starts_with("sha256:"))
                        .ok_or_else(|| {
                            MachineError::conflict("Codex returned invalid hook metadata")
                        })?;
                    trusted.insert(
                        key.to_owned(),
                        json!({ "enabled": true, "trusted_hash": hash }),
                    );
                }
            }
        }
    }
    if !has_start {
        return Err(MachineError::conflict(
            "This Codex version does not expose the SessionStart hook",
        ));
    }
    let mut out = options;
    out.push("-c".into());
    out.push(format!("hooks.state={}", toml_inline(&Value::Object(trusted))?));
    Ok(out)
}

fn open_codex_state_db(home: &Path) -> Option<Connection> {
    let db_path = home.join("state_5.sqlite");
    let meta = std::fs::symlink_metadata(&db_path).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(100));
    Some(conn)
}

fn is_subagent_source(source: &str) -> bool {
    serde_json::from_str::<Value>(source)
        .ok()
        .and_then(|v| v.as_object().map(|o| o.contains_key("subagent")))
        .unwrap_or(false)
}

fn is_subagent_thread(session: &StoredSession, conversation: &str) -> bool {
    let home = PathBuf::from(session.primary_storage_home());
    let Some(conn) = open_codex_state_db(&home) else {
        return false;
    };
    let source: Option<String> = conn
        .query_row(
            "SELECT source FROM threads WHERE id = ?1",
            [conversation],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    source.as_deref().is_some_and(is_subagent_source)
}

impl Harness for CodexHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Codex
    }

    fn hook_payload(&self, session: &StoredSession, payload: Value) -> Option<Value> {
        if let Some(conv_id) = payload.get("session_id").and_then(Value::as_str)
            && self.valid_id(conv_id)
            && is_subagent_thread(session, conv_id)
        {
            return None;
        }
        Some(payload)
    }

    fn terminal_environment(&self, _launch: &LaunchContext) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        env.insert("TERM_PROGRAM".into(), "Outpost".into());
        env.insert("KITTY_WINDOW_ID".into(), "0".into());
        env
    }

    fn transcript(&self, session: &StoredSession, conversation: &str) -> Option<PathBuf> {
        let home = PathBuf::from(session.primary_storage_home());
        let conn = open_codex_state_db(&home)?;
        let rollout: Option<String> = conn
            .query_row(
                "SELECT rollout_path FROM threads WHERE id = ?1",
                [conversation],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        let rollout_path = PathBuf::from(rollout?);
        if !rollout_path.is_absolute() {
            return None;
        }
        let rmeta = std::fs::symlink_metadata(&rollout_path).ok()?;
        if rmeta.file_type().is_symlink() {
            return None;
        }
        let real_home = std::fs::canonicalize(&home).ok()?;
        let real_path = std::fs::canonicalize(&rollout_path).ok()?;
        if !real_path.starts_with(&real_home) {
            return None;
        }
        Some(rollout_path)
    }

    fn history_paths(&self, home: &Path) -> Vec<PathBuf> {
        let mut out = glob_confined(home, "sessions/**/rollout-*.jsonl", None);
        out.extend(glob_confined(
            home,
            "archived_sessions/**/rollout-*.jsonl",
            None,
        ));
        out
    }

    fn history_session(
        &self,
        path: &Path,
        home: &Path,
        _scan: &Scan,
        _cache: &ScanCache,
    ) -> MachineResult<NativeConversation> {
        let rel = path
            .strip_prefix(home)
            .map_err(|_| MachineError::bad_request("Invalid Codex history path"))?;
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if parts.len() < 2 || !matches!(parts[0].as_str(), "sessions" | "archived_sessions") {
            return Err(MachineError::bad_request("Invalid Codex history path"));
        }
        let meta = read_session_meta(path)
            .ok_or_else(|| MachineError::bad_request("Invalid Codex history metadata"))?;
        let id = meta
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let root = meta
            .get("cwd")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let created = timestamp_from_value(meta.get("timestamp"));
        let updated = std::fs::metadata(path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(timestamp_from_system_time);
        let forked_from = meta
            .get("forked_from_id")
            .and_then(Value::as_str)
            .filter(|s| self.valid_id(s))
            .map(str::to_owned);
        Ok(NativeConversation {
            id,
            root,
            created,
            updated,
            history: vec![path.to_path_buf()],
            storage: self.storage(home.to_string_lossy().into_owned()),
            format: String::new(),
            forked_from,
        })
    }

    fn history_messages(&self, record: &Map<String, Value>, _format: &str) -> Vec<HistoryMessage> {
        let at = timestamp_from_value(record.get("timestamp"));
        let rec_type = record.get("type").and_then(Value::as_str).unwrap_or("");
        let Some(payload) = record.get("payload").and_then(Value::as_object) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if rec_type == "response_item" {
            match payload.get("type").and_then(Value::as_str) {
                Some("message") => {
                    let role = payload.get("role").and_then(Value::as_str);
                    let mapped_role = match role {
                        Some("assistant") => Some(HistoryMessageRole::Assistant),
                        Some("user") if !is_injected_context(payload) => {
                            Some(HistoryMessageRole::User)
                        }
                        _ => None,
                    };
                    if let Some(role) = mapped_role {
                        let text = payload
                            .get("content")
                            .map(join_extracted_strings)
                            .unwrap_or_default();
                        out.push(HistoryMessage::new(
                            role,
                            text,
                            at,
                            payload
                                .get("turn_id")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            HistoryMessageKind::Message,
                            payload.get("id").and_then(Value::as_str).map(str::to_owned),
                        ));
                    }
                }
                Some("function_call_output" | "custom_tool_call_output") => {
                    let text = payload
                        .get("output")
                        .map(join_extracted_strings)
                        .unwrap_or_default();
                    out.push(HistoryMessage::new(
                        HistoryMessageRole::Tool,
                        text,
                        at,
                        payload
                            .get("call_id")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        HistoryMessageKind::ToolResult,
                        payload.get("id").and_then(Value::as_str).map(str::to_owned),
                    ));
                }
                _ => {}
            }
        } else if rec_type == "compacted" {
            let text = payload
                .get("message")
                .map(join_extracted_strings)
                .unwrap_or_default();
            out.push(HistoryMessage::new(
                HistoryMessageRole::Assistant,
                text,
                at,
                None,
                HistoryMessageKind::Summary,
                None,
            ));
        }
        out
    }

    fn ends_turn(&self, record: &Map<String, Value>, _format: &str) -> bool {
        record.get("type").and_then(Value::as_str) == Some("event_msg")
            && record
                .get("payload")
                .and_then(Value::as_object)
                .and_then(|p| p.get("type"))
                .and_then(Value::as_str)
                == Some("task_complete")
    }

    fn mcp<'a>(&'a self, launch: &'a LaunchContext) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async move {
            let mut list = Vec::with_capacity(1 + launch.servers.len());
            list.push(LaunchMcpServer::Stdio(launch.outpost.clone()));
            list.extend(launch.servers.iter().cloned());
            mcp_config_args(&list)
        })
    }

    fn is_interactive_invocation(&self, args: &[String]) -> bool {
        if args
            .iter()
            .any(|a| matches!(a.as_str(), "-h" | "--help" | "-V" | "--version"))
        {
            return false;
        }
        if let Some(first) = args.first()
            && matches!(
                first.as_str(),
                "exec"
                    | "e"
                    | "login"
                    | "logout"
                    | "mcp"
                    | "mcp-server"
                    | "app-server"
                    | "completion"
                    | "features"
                    | "sandbox"
                    | "execpolicy"
                    | "cloud"
                    | "debug"
                    | "help"
                    | "apply"
                    | "a"
                    | "review"
            )
        {
            return false;
        }
        true
    }

    fn attach_standalone_mcp<'a>(
        &'a self,
        _state: &'a StateDir,
        _environment: &'a mut BTreeMap<String, String>,
        _cwd: &'a Path,
        outpost: &'a StdioLaunchServer,
        _hook: &'a [String],
        user_args: &'a [String],
    ) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async move {
            let mut out = mcp_config_args(&[LaunchMcpServer::Stdio(outpost.clone())])?;
            out.extend_from_slice(user_args);
            Ok(out)
        })
    }

    fn configure_launch(
        &self,
        launch: &mut LaunchContext,
        driver: DriverKind,
    ) -> MachineResult<()> {
        // Provider launches already carry `model_context_window` and `model_reasoning_effort`
        // inside `provider_config.chat_env["CODEX_CONFIG"]`.
        if driver == DriverKind::Chat && launch.provider.is_none() {
            let tokens = launch.session.config.launch.context_window;
            let effort = launch
                .session
                .config
                .launch
                .reasoning_effort
                .as_deref()
                .map(|e| map_reasoning_effort_for_harness(HarnessId::Codex, e));
            if tokens.is_some() || effort.is_some() {
                let mut obj = launch
                    .environment
                    .get("CODEX_CONFIG")
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                if let Some(tokens) = tokens {
                    obj.insert("model_context_window".into(), json!(tokens));
                    if let Some(catalog_path) = codex_model_catalog_override(launch)? {
                        obj.insert(
                            "model_catalog_json".into(),
                            json!(catalog_path.to_string_lossy().into_owned()),
                        );
                    }
                }
                if let Some(effort) = effort {
                    obj.insert("model_reasoning_effort".into(), json!(effort));
                }
                launch.environment.insert(
                    "CODEX_CONFIG".into(),
                    serde_json::to_string(&Value::Object(obj))?,
                );
            }
        }
        Ok(())
    }

    fn settings(&self, launch: &LaunchContext) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(ref instr) = launch.session.config.launch.instructions
            && let Ok(val) = toml_inline(&Value::String(instr.clone()))
        {
            out.push("-c".into());
            out.push(format!("developer_instructions={val}"));
        }
        if let Some(ref model) = launch.session.config.launch.model
            && let Ok(val) = toml_inline(&Value::String(model.clone()))
        {
            out.push("-c".into());
            out.push(format!("model={val}"));
        }
        if let Some(tokens) = launch.session.config.launch.context_window {
            out.push("-c".into());
            out.push(format!("model_context_window={tokens}"));
            if let Ok(Some(catalog_path)) = codex_model_catalog_override(launch)
                && let Ok(val) = toml_inline(&Value::String(
                    catalog_path.to_string_lossy().into_owned(),
                ))
            {
                out.push("-c".into());
                out.push(format!("model_catalog_json={val}"));
            }
        }
        if let Some(ref effort) = launch.session.config.launch.reasoning_effort {
            let mapped = map_reasoning_effort_for_harness(HarnessId::Codex, effort);
            if let Ok(val) = toml_inline(&Value::String(mapped.to_owned())) {
                out.push("-c".into());
                out.push(format!("model_reasoning_effort={val}"));
            }
        }
        out
    }

    fn provider<'a>(
        &'a self,
        launch: &'a LaunchContext,
        provider: &'a Provider,
    ) -> BoxFuture<'a, MachineResult<ProviderLaunch>> {
        Box::pin(async move {
            let entry = json!({
                "name": provider.name,
                "base_url": provider.base_url,
                "wire_api": "responses",
                "env_key": "OUTPOST_PROVIDER_API_KEY",
            });
            let model = if launch.session.config.launch.model.is_none() {
                provider.model.clone()
            } else {
                None
            };
            let mut env = BTreeMap::new();
            env.insert("OUTPOST_PROVIDER_API_KEY".into(), provider.api_key.clone());

            // Disable ChatGPT remote Apps (`codex_apps`) on 3rd-party provider launches: if
            // `CODEX_HOME/auth.json` has a ChatGPT login, Codex otherwise loads all remote App
            // tools and dumps hundreds of tool schemas inline (~80-100K tokens on turn 1) for
            // custom models without OpenAI's native deferred `tool_search`. Users can still
            // opt back in per-session via `-c features.apps=true` in session Args.
            let mut args = vec![
                "-c".into(),
                format!("model_provider={}", toml_inline(&json!("outpost"))?),
                "-c".into(),
                format!("model_providers.outpost={}", toml_inline(&entry)?),
                "-c".into(),
                "features.apps=false".into(),
            ];
            if let Some(ref m) = model {
                args.push("-c".into());
                args.push(format!("model={}", toml_inline(&json!(m))?));
            }

            let mut codex_cfg = json!({
                "model_provider": "outpost",
                "model_providers": { "outpost": entry },
                "features": { "apps": false },
            });
            if let Some(ref m) = model
                && let Some(obj) = codex_cfg.as_object_mut()
            {
                obj.insert("model".into(), json!(m));
            }
            if let Some(tokens) = launch.session.config.launch.context_window
                && let Some(obj) = codex_cfg.as_object_mut()
            {
                obj.insert("model_context_window".into(), json!(tokens));
                if let Some(catalog_path) = codex_model_catalog_override(launch)? {
                    obj.insert(
                        "model_catalog_json".into(),
                        json!(catalog_path.to_string_lossy().into_owned()),
                    );
                }
            }
            if let Some(ref effort) = launch.session.config.launch.reasoning_effort
                && let Some(obj) = codex_cfg.as_object_mut()
            {
                let mapped = map_reasoning_effort_for_harness(HarnessId::Codex, effort);
                obj.insert("model_reasoning_effort".into(), json!(mapped));
            }
            let mut chat_env = BTreeMap::new();
            chat_env.insert("MODEL_PROVIDER".into(), "outpost".into());
            chat_env.insert("CODEX_CONFIG".into(), serde_json::to_string(&codex_cfg)?);

            Ok(ProviderLaunch {
                args,
                env,
                unset: vec![
                    "OPENAI_API_KEY".into(),
                    "CODEX_API_KEY".into(),
                    "OPENAI_BASE_URL".into(),
                ],
                chat_env,
                ..Default::default()
            })
        })
    }

    fn hooks<'a>(&'a self, launch: &'a LaunchContext) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async move {
            let command = hook_command(&launch.hook);
            let hooks_val = json!([{ "hooks": [{ "type": "command", "command": command, "timeout": 2 }] }]);
            let hooks_toml = toml_inline(&hooks_val)?;
            match probe_codex_hooks(
                launch,
                &command,
                &hooks_toml,
                &[
                    ("SessionStart", "sessionStart"),
                    ("UserPromptSubmit", "userPromptSubmit"),
                    ("Stop", "stop"),
                ],
            )
            .await
            {
                Ok(out) => Ok(out),
                // Older Codex versions reject unknown `hooks.UserPromptSubmit` flags by exiting
                // immediately; avoid retrying on timeouts or spawn failures.
                Err(err)
                    if err.status == 409
                        && !err.message.contains("in time")
                        && !err.message.starts_with("Could not start") =>
                {
                    probe_codex_hooks(
                        launch,
                        &command,
                        &hooks_toml,
                        &[("SessionStart", "sessionStart"), ("Stop", "stop")],
                    )
                    .await
                }
                Err(err) => Err(err),
            }
        })
    }

    fn resume(&self, _session: &StoredSession, conversation: &str) -> Vec<String> {
        vec!["resume".into(), conversation.to_owned()]
    }

    fn chat(
        &self,
        state: &StateDir,
        executable: &Path,
        _launch: Option<&LaunchContext>,
    ) -> MachineResult<ChatLaunch> {
        let mut env = BTreeMap::new();
        env.insert(
            "CODEX_PATH".into(),
            executable.to_string_lossy().into_owned(),
        );
        env.insert("NO_BROWSER".into(), "1".into());
        Ok(ChatLaunch {
            command: vec![
                state.executable_path().to_string_lossy().into_owned(),
                "agent".into(),
                "codex".into(),
            ],
            env,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use outpost_protocol::session::{DeliveryMode, SessionConfig};
    use std::os::unix::fs::PermissionsExt;

    fn write_fake_codex(dir: &Path, reject_user_prompt_submit: bool) -> PathBuf {
        let path = dir.join("codex");
        let reject_flag = if reject_user_prompt_submit { "True" } else { "False" };
        let script = format!(
            r#"#!/usr/bin/env python3
import json, sys
if {reject_flag} and any("hooks.UserPromptSubmit=" in a for a in sys.argv):
    sys.stderr.write("Error: unknown configuration field `hooks.UserPromptSubmit`\n")
    sys.exit(2)
hooks = []
cmd = "'/usr/bin/outpost-terminal' 'hook'"
for arg in sys.argv:
    if arg.startswith("hooks.SessionStart="):
        hooks.append({{"key": "/<session-flags>/config.toml:session_start:0:0", "eventName": "sessionStart", "source": "sessionFlags", "command": cmd, "currentHash": "sha256:1111"}})
    elif arg.startswith("hooks.UserPromptSubmit="):
        hooks.append({{"key": "/<session-flags>/config.toml:user_prompt_submit:0:0", "eventName": "userPromptSubmit", "source": "sessionFlags", "command": cmd, "currentHash": "sha256:2222"}})
    elif arg.startswith("hooks.Stop="):
        hooks.append({{"key": "/<session-flags>/config.toml:stop:0:0", "eventName": "stop", "source": "sessionFlags", "command": cmd, "currentHash": "sha256:3333"}})
for line in sys.stdin:
    req = json.loads(line)
    if "id" not in req:
        continue
    if req["method"] == "initialize":
        res = {{"userAgent": "codex-fixture"}}
    elif req["method"] == "hooks/list":
        res = {{"data": [{{"hooks": hooks}}]}}
    else:
        res = {{}}
    print(json.dumps({{"jsonrpc": "2.0", "id": req["id"], "result": res}}), flush=True)
"#
        );
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn make_launch(tmp: &Path, executable: PathBuf) -> LaunchContext {
        LaunchContext {
            state: StateDir::from_path(tmp),
            session: StoredSession {
                id: "sess-codex".into(),
                name: "codex".into(),
                tool: HarnessId::Codex,
                root_dir: tmp.to_string_lossy().into_owned(),
                created_at: "2026-12-25T00:00:00Z".into(),
                last_connected_at: None,
                storage: BTreeMap::new(),
                delivery: DeliveryMode::Auto,
                config: SessionConfig { revision: 1, launch: Default::default() },
                conversation: None,
                conversations: Vec::new(),
            },
            conversation: String::new(),
            executable,
            environment: std::env::vars().collect(),
            outpost: StdioLaunchServer {
                name: "outpost".into(),
                command: "/usr/bin/outpost-terminal".into(),
                args: vec!["mcp".into()],
                env: BTreeMap::new(),
            },
            servers: Vec::new(),
            hook: vec!["/usr/bin/outpost-terminal".into(), "hook".into()],
            provider: None,
        }
    }

    #[tokio::test]
    async fn hooks_register_user_prompt_submit_and_fall_back_on_older_codex() {
        let tmp = tempfile::tempdir().unwrap();
        let modern = write_fake_codex(tmp.path(), false);
        let args = CodexHarness.hooks(&make_launch(tmp.path(), modern)).await.unwrap();
        let joined = args.join(" ");
        assert!(joined.contains("hooks.SessionStart="), "{joined}");
        assert!(joined.contains("hooks.UserPromptSubmit="), "{joined}");
        assert!(joined.contains("hooks.Stop="), "{joined}");
        assert!(joined.contains("sha256:1111") && joined.contains("sha256:2222") && joined.contains("sha256:3333"), "{joined}");

        let older = write_fake_codex(tmp.path(), true);
        let fallback = CodexHarness.hooks(&make_launch(tmp.path(), older)).await.unwrap();
        let joined_fb = fallback.join(" ");
        assert!(joined_fb.contains("hooks.SessionStart="), "{joined_fb}");
        assert!(!joined_fb.contains("hooks.UserPromptSubmit="), "{joined_fb}");
        assert!(joined_fb.contains("hooks.Stop="), "{joined_fb}");
        assert!(joined_fb.contains("sha256:1111") && joined_fb.contains("sha256:3333"), "{joined_fb}");
    }

    #[test]
    fn hook_payload_drops_subagent_threads_and_allows_cli_threads() {
        let tmp = tempfile::tempdir().unwrap();
        let codex_home = tmp.path().join(".codex");
        std::fs::create_dir_all(&codex_home).unwrap();
        let conn = Connection::open(codex_home.join("state_5.sqlite")).unwrap();
        conn.execute(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, source TEXT)",
            [],
        )
        .unwrap();
        let cli_id = "01a281af-ae82-73b2-9379-3d281238333a";
        let sub_id = "01a281af-ae82-73b2-9379-3d281238333b";
        let fresh_id = "01a281af-ae82-73b2-9379-3d281238333c";
        conn.execute(
            "INSERT INTO threads (id, source) VALUES (?1, ?2), (?3, ?4)",
            rusqlite::params![
                cli_id,
                "cli",
                sub_id,
                r#"{"subagent":{"thread_spawn":{"parent_thread_id":"01a281af-ae82-73b2-9379-3d281238333a","depth":1}}}"#,
            ],
        )
        .unwrap();
        drop(conn);

        let mut launch = make_launch(tmp.path(), PathBuf::from("/usr/bin/codex"));
        launch.session.storage.insert(
            HarnessId::Codex.storage_key().into(),
            codex_home.to_string_lossy().into_owned(),
        );

        let sub = json!({ "hook_event_name": "Stop", "session_id": sub_id });
        assert!(CodexHarness.hook_payload(&launch.session, sub).is_none());

        let root = json!({ "hook_event_name": "Stop", "session_id": cli_id });
        assert!(CodexHarness.hook_payload(&launch.session, root).is_some());

        let fresh = json!({ "hook_event_name": "SessionStart", "session_id": fresh_id });
        assert!(CodexHarness.hook_payload(&launch.session, fresh).is_some());
    }
}
