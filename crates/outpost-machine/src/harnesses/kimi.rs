//! Kimi Code harness adapter: `wire.jsonl` + `session_index.jsonl`, `kimi acp` `session/new`,
//! persistent Outpost plugin with `./outpost-mcp` launcher + hooks, and `KIMI_MODEL_*` providers.

use crate::db::StoredSession;
use crate::error::{MachineError, MachineResult};
use crate::harnesses::{
    hook_command, plugin_mcp_command, ChatLaunch, Harness, HistoryMessage, HistoryMessageKind,
    HistoryMessageRole, LaunchContext, NativeConversation, ProviderLaunch, StdioLaunchServer,
};
use crate::rpc::with_rpc;
use crate::state::{now_iso, sha256_hex, write_file_atomic, StateDir};
use crate::stores::{
    fold_string_map, glob_confined, join_extracted_strings, newest_path, timestamp_from_value,
    Scan, ScanCache,
};
use futures_util::future::BoxFuture;
use outpost_protocol::harness::HarnessId;
use outpost_protocol::provider::{Provider, ProviderApi};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const PLUGIN_ID: &str = "outpost";

pub struct KimiHarness;

fn default_kimi_model(home: &Path) -> String {
    let file = home.join("config.toml");
    let Ok(text) = std::fs::read_to_string(&file) else {
        return "kimi-for-coding".into();
    };
    let Ok(def_re) = Regex::new(r#"(?m)^\s*default_model\s*=\s*"([^"]+)""#) else {
        return "kimi-for-coding".into();
    };
    let Some(caps) = def_re.captures(&text) else {
        return "kimi-for-coding".into();
    };
    let alias = &caps[1];
    let escaped = regex::escape(alias);
    if let Ok(sec_re) = Regex::new(&format!(r#"\[models\."{escaped}"\]([\s\S]*?)(?:\n\[|$)"#))
        && let Some(sec) = sec_re.captures(&text)
        && let Ok(mod_re) = Regex::new(r#"(?m)^\s*model\s*=\s*"([^"]+)""#)
        && let Some(m) = mod_re.captures(&sec[1])
    {
        return m[1].to_owned();
    }
    alias
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("kimi-for-coding")
        .to_owned()
}

pub fn kimi_plugin_manifest(
    plugin_root: &Path,
    outpost: &StdioLaunchServer,
    hook: &[String],
) -> MachineResult<Value> {
    let command = hook_command(hook);
    let (mcp_cmd, mcp_args) = plugin_mcp_command(plugin_root, "outpost-mcp", outpost)?;
    let mut entry = Map::new();
    entry.insert("command".into(), json!(mcp_cmd));
    if !mcp_args.is_empty() {
        entry.insert("args".into(), json!(mcp_args));
    }
    let mut mcp_servers = Map::new();
    mcp_servers.insert(outpost.name.clone(), Value::Object(entry));

    Ok(json!({
        "name": PLUGIN_ID,
        "version": env!("CARGO_PKG_VERSION"),
        "description": "Conversation tracking and Outpost tools for Outpost sessions.",
        "interface": { "displayName": "Outpost" },
        "hooks": [
            { "event": "SessionStart", "command": command, "timeout": 2 },
            { "event": "UserPromptSubmit", "command": command, "timeout": 2 },
        ],
        "mcpServers": mcp_servers,
    }))
}

async fn install_kimi_plugin(
    state: &StateDir,
    home: &Path,
    outpost: &StdioLaunchServer,
    hook: &[String],
) -> MachineResult<()> {
    let root = state.path("integrations/kimi");
    let registry = home.join("plugins/installed.json");
    let lock_key = format!(
        "kimi-plugins-{}",
        &sha256_hex(home.to_string_lossy().as_bytes())[..16]
    );
    let _guard = state.lock(&lock_key, Duration::from_secs(15)).await?;

    let manifest = kimi_plugin_manifest(&root, outpost, hook)?;
    let existing_raw = std::fs::read(&registry)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    let current = existing_raw.unwrap_or_else(|| json!({ "version": 1, "plugins": [] }));
    let Some(obj) = current.as_object() else {
        return Err(MachineError::conflict("Invalid Kimi plugin registry"));
    };
    if obj.get("version").and_then(Value::as_u64) != Some(1) {
        return Err(MachineError::conflict("Invalid Kimi plugin registry"));
    }
    let Some(plugins) = obj.get("plugins").and_then(Value::as_array) else {
        return Err(MachineError::conflict("Invalid Kimi plugin registry"));
    };
    if plugins.iter().any(|p| !p.is_object()) {
        return Err(MachineError::conflict("Invalid Kimi plugin registry"));
    }

    let existing_idx = plugins
        .iter()
        .position(|p| p.get("id").and_then(Value::as_str) == Some(PLUGIN_ID));
    let mut entry = existing_idx
        .and_then(|i| plugins[i].as_object().cloned())
        .unwrap_or_default();
    entry.insert("id".into(), json!(PLUGIN_ID));
    entry.insert("root".into(), json!(root.to_string_lossy()));
    entry.insert("source".into(), json!("local-path"));
    entry.insert("enabled".into(), json!(true));
    entry
        .entry("installedAt".to_owned())
        .or_insert_with(|| json!(now_iso()));

    let manifest_path = root.join("kimi.plugin.json");
    let existing_manifest = std::fs::read(&manifest_path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    if existing_manifest.as_ref() != Some(&manifest) {
        write_file_atomic(&manifest_path, &serde_json::to_vec_pretty(&manifest)?, 0o600)?;
    }

    let mut next_plugins = plugins.clone();
    if let Some(i) = existing_idx {
        next_plugins[i] = Value::Object(entry);
    } else {
        next_plugins.push(Value::Object(entry));
    }
    let mut next_obj = obj.clone();
    next_obj.insert("plugins".into(), Value::Array(next_plugins));
    let next_val = Value::Object(next_obj);
    if next_val != current {
        write_file_atomic(&registry, &serde_json::to_vec_pretty(&next_val)?, 0o600)?;
    }
    Ok(())
}

fn kimi_session_index(home: &Path) -> std::collections::HashMap<String, String> {
    let key = format!("kimi-index:{}", home.display());
    fold_string_map(&key, &home.join("session_index.jsonl"), |map, rec| {
        if let (Some(id), Some(dir)) = (
            rec.get("sessionId").and_then(Value::as_str),
            rec.get("workDir").and_then(Value::as_str),
        ) {
            map.insert(id.to_owned(), dir.to_owned());
        }
    })
}

impl Harness for KimiHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Kimi
    }

    fn create<'a>(
        &'a self,
        root: &'a str,
        environment: &'a BTreeMap<String, String>,
        executable: &'a Path,
    ) -> BoxFuture<'a, MachineResult<Option<String>>> {
        Box::pin(async move {
            let cmd = vec![executable.to_string_lossy().into_owned(), "acp".into()];
            let root_owned = root.to_owned();
            let result = with_rpc(&cmd, environment, Path::new(root), |rpc| async move {
                rpc.call(
                    "initialize",
                    json!({
                        "protocolVersion": 1,
                        "clientCapabilities": {},
                        "clientInfo": { "name": "outpost", "version": env!("CARGO_PKG_VERSION") },
                    }),
                )
                .await?;
                rpc.call("session/new", json!({ "cwd": root_owned, "mcpServers": [] }))
                    .await
            })
            .await?;
            let sid = result
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|s| self.valid_id(s))
                .ok_or_else(|| MachineError::conflict("Kimi returned an invalid session ID"))?;
            Ok(Some(sid.to_owned()))
        })
    }

    fn transcript(&self, session: &StoredSession, conversation: &str) -> Option<PathBuf> {
        let store = PathBuf::from(session.primary_storage_home());
        newest_path(glob_confined(
            &store,
            &format!("sessions/*/{conversation}/agents/main/wire.jsonl"),
            None,
        ))
    }

    fn history_paths(&self, home: &Path) -> Vec<PathBuf> {
        glob_confined(home, "sessions/*/session_*/agents/*/wire.jsonl", None)
    }

    fn history_session(
        &self,
        path: &Path,
        home: &Path,
        scan: &Scan,
        _cache: &ScanCache,
    ) -> MachineResult<NativeConversation> {
        let rel = path
            .strip_prefix(home)
            .map_err(|_| MachineError::bad_request("Invalid Kimi history path"))?;
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if parts.len() != 6
            || parts[0] != "sessions"
            || !self.valid_id(&parts[2])
            || parts[3] != "agents"
        {
            return Err(MachineError::bad_request("Invalid Kimi history path"));
        }
        let dir = home.join(&parts[0]).join(&parts[1]).join(&parts[2]);
        let id = parts[2].clone();
        let state_doc = scan
            .document(&dir.join("state.json"))
            .map_err(|_| MachineError::new(503, "History metadata scan reached its limit"))?;
        let index = kimi_session_index(home);
        let root = index.get(&id).cloned().unwrap_or_default();
        Ok(NativeConversation {
            id,
            root,
            created: timestamp_from_value(state_doc.get("createdAt")),
            updated: timestamp_from_value(state_doc.get("updatedAt")),
            history: vec![path.to_path_buf()],
            storage: self.storage(home.to_string_lossy().into_owned()),
            format: String::new(),
            forked_from: None,
        })
    }

    fn history_messages(&self, record: &Map<String, Value>, _format: &str) -> Vec<HistoryMessage> {
        let mut out = Vec::new();
        match record.get("type").and_then(Value::as_str) {
            Some("context.append_message") => {
                let Some(entry) = record.get("message").and_then(Value::as_object) else {
                    return out;
                };
                if entry
                    .get("origin")
                    .and_then(Value::as_object)
                    .and_then(|o| o.get("kind"))
                    .and_then(Value::as_str)
                    == Some("injection")
                {
                    return out;
                }
                let role = match entry.get("role").and_then(Value::as_str) {
                    Some("user") => HistoryMessageRole::User,
                    Some("assistant") => HistoryMessageRole::Assistant,
                    Some("tool") => HistoryMessageRole::Tool,
                    _ => return out,
                };
                let text = entry
                    .get("content")
                    .map(join_extracted_strings)
                    .unwrap_or_default();
                out.push(HistoryMessage::new(
                    role,
                    text,
                    timestamp_from_value(record.get("time")),
                    record.get("turnId").and_then(Value::as_str).map(str::to_owned),
                    HistoryMessageKind::Message,
                    entry.get("id").and_then(Value::as_str).map(str::to_owned),
                ));
            }
            Some("context.append_loop_event") => {
                let Some(event) = record.get("event").and_then(Value::as_object) else {
                    return out;
                };
                let turn_id = event
                    .get("turnId")
                    .or_else(|| record.get("turnId"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                match event.get("type").and_then(Value::as_str) {
                    Some("content.part") => {
                        if let Some(part) = event.get("part").and_then(Value::as_object)
                            && part.get("type").and_then(Value::as_str) == Some("text")
                        {
                            let text = part
                                .get("text")
                                .map(join_extracted_strings)
                                .unwrap_or_default();
                            out.push(HistoryMessage::new(
                                HistoryMessageRole::Assistant,
                                text,
                                timestamp_from_value(
                                    record.get("time").or_else(|| event.get("startedAt")),
                                ),
                                turn_id,
                                HistoryMessageKind::Message,
                                event.get("uuid").and_then(Value::as_str).map(str::to_owned),
                            ));
                        }
                    }
                    Some("tool.result") => {
                        let text = event
                            .get("result")
                            .or_else(|| event.get("content"))
                            .map(join_extracted_strings)
                            .unwrap_or_default();
                        let ident = event
                            .get("uuid")
                            .or_else(|| event.get("toolCallId"))
                            .and_then(Value::as_str)
                            .map(str::to_owned);
                        out.push(HistoryMessage::new(
                            HistoryMessageRole::Tool,
                            text,
                            timestamp_from_value(record.get("time")),
                            turn_id,
                            HistoryMessageKind::ToolResult,
                            ident,
                        ));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        out
    }

    fn ends_turn(&self, record: &Map<String, Value>, _format: &str) -> bool {
        record.get("type").and_then(Value::as_str) == Some("turn.ended")
    }

    fn mcp<'a>(&'a self, launch: &'a LaunchContext) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async move {
            let home = PathBuf::from(launch.session.primary_storage_home());
            install_kimi_plugin(&launch.state, &home, &launch.outpost, &launch.hook).await?;
            Ok(Vec::new())
        })
    }

    fn is_interactive_invocation(&self, args: &[String]) -> bool {
        if args
            .iter()
            .any(|a| matches!(a.as_str(), "-h" | "--help" | "-V" | "--version" | "-p" | "--print"))
        {
            return false;
        }
        if let Some(first) = args.first()
            && matches!(
                first.as_str(),
                "acp" | "login" | "logout" | "mcp" | "info" | "web" | "term"
            )
        {
            return false;
        }
        true
    }

    fn attach_standalone_mcp<'a>(
        &'a self,
        state: &'a StateDir,
        environment: &'a mut BTreeMap<String, String>,
        cwd: &'a Path,
        outpost: &'a StdioLaunchServer,
        hook: &'a [String],
        user_args: &'a [String],
    ) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async move {
            let home = PathBuf::from(self.home(environment, Some(cwd)));
            install_kimi_plugin(state, &home, outpost, hook).await?;
            Ok(user_args.to_vec())
        })
    }

    fn settings(&self, launch: &LaunchContext) -> Vec<String> {
        if launch.provider.is_none()
            && let Some(ref model) = launch.session.config.launch.model
        {
            return vec!["--model".into(), model.clone()];
        }
        Vec::new()
    }

    fn provider<'a>(
        &'a self,
        launch: &'a LaunchContext,
        provider: &'a Provider,
    ) -> BoxFuture<'a, MachineResult<ProviderLaunch>> {
        Box::pin(async move {
            let home = PathBuf::from(launch.session.primary_storage_home());
            let model = launch
                .session
                .config
                .launch
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    provider
                        .model
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| default_kimi_model(&home));
            let provider_type = if provider.api == ProviderApi::Anthropic {
                "anthropic"
            } else {
                "openai"
            };
            let mut env = BTreeMap::new();
            env.insert("KIMI_MODEL_NAME".into(), model.clone());
            env.insert("KIMI_MODEL_API_KEY".into(), provider.api_key.clone());
            env.insert("KIMI_MODEL_BASE_URL".into(), provider.base_url.clone());
            env.insert("KIMI_MODEL_PROVIDER_TYPE".into(), provider_type.into());
            env.insert(
                "KIMI_MODEL_DISPLAY_NAME".into(),
                format!("{} / {model}", provider.name),
            );
            Ok(ProviderLaunch {
                env,
                chat_model: Some(None),
                ..Default::default()
            })
        })
    }

    fn resume(&self, _session: &StoredSession, conversation: &str) -> Vec<String> {
        vec!["--session".into(), conversation.to_owned()]
    }

    fn chat(
        &self,
        state: &StateDir,
        executable: &Path,
        _launch: Option<&LaunchContext>,
    ) -> MachineResult<ChatLaunch> {
        Ok(ChatLaunch {
            command: vec![
                state.executable_path().to_string_lossy().into_owned(),
                "agent".into(),
                "kimi".into(),
                executable.to_string_lossy().into_owned(),
            ],
            env: BTreeMap::new(),
        })
    }

    fn chat_servers<'a>(
        &'a self,
        launch: &'a LaunchContext,
    ) -> BoxFuture<'a, MachineResult<Vec<Value>>> {
        Box::pin(async move {
            let home = PathBuf::from(launch.session.primary_storage_home());
            install_kimi_plugin(&launch.state, &home, &launch.outpost, &launch.hook).await?;
            Ok(launch.servers.iter().map(|s| s.to_acp_json()).collect())
        })
    }
}
