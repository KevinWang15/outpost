//! Kimi Code harness adapter: `wire.jsonl` + `session_index.jsonl`, lazy conversation binding via
//! persistent Outpost plugin (`./outpost-mcp` launcher + `SessionStart`/`UserPromptSubmit` hooks),
//! and `KIMI_MODEL_*` providers.

use crate::db::StoredSession;
use crate::error::{MachineError, MachineResult};
use crate::harnesses::{
    hook_command, plugin_mcp_command, ChatLaunch, Harness, HistoryMessage, HistoryMessageKind,
    HistoryMessageRole, LaunchContext, NativeConversation, ProviderLaunch, StdioLaunchServer,
};
use crate::state::{now_iso, sha256_hex, write_file_atomic, StateDir};
use crate::stores::{
    fold_string_map, glob_confined, join_extracted_strings, newest_path, timestamp_from_value,
    Scan, ScanCache,
};
use futures_util::future::BoxFuture;
use outpost_protocol::error::ErrorField;
use outpost_protocol::harness::{map_reasoning_effort_for_harness, DriverKind, HarnessId};
use outpost_protocol::provider::{
    effective_provider_model, provider_model_warning, Provider, ProviderApi,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const PLUGIN_ID: &str = "outpost";

pub struct KimiHarness;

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

    fn configure_launch(
        &self,
        launch: &mut LaunchContext,
        _driver: DriverKind,
    ) -> MachineResult<()> {
        if let Some(tokens) = launch.session.config.launch.context_window {
            launch
                .environment
                .insert("KIMI_MODEL_MAX_CONTEXT_SIZE".into(), tokens.to_string());
        }
        if let Some(ref effort) = launch.session.config.launch.reasoning_effort {
            let mapped = map_reasoning_effort_for_harness(HarnessId::Kimi, effort);
            launch
                .environment
                .insert("KIMI_MODEL_THINKING_EFFORT".into(), mapped.to_owned());
        }
        Ok(())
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
            let Some(model) = effective_provider_model(
                provider.model.as_deref(),
                launch.session.config.launch.model.as_deref(),
            )
            .map(str::to_owned) else {
                let message = provider_model_warning(
                    provider.model.as_deref(),
                    provider.api,
                    HarnessId::Kimi,
                    launch.session.config.launch.model.as_deref(),
                )
                .unwrap_or_else(|| {
                    "Kimi Code requires a model ID when using a 3rd-party provider.".into()
                });
                return Err(MachineError::bad_request(message).with_field(ErrorField::Model));
            };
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
            if let Some(tokens) = launch.session.config.launch.context_window {
                env.insert("KIMI_MODEL_MAX_CONTEXT_SIZE".into(), tokens.to_string());
            }
            if let Some(ref effort) = launch.session.config.launch.reasoning_effort {
                let mapped = map_reasoning_effort_for_harness(HarnessId::Kimi, effort);
                env.insert("KIMI_MODEL_THINKING_EFFORT".into(), mapped.to_owned());
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use outpost_protocol::session::{DeliveryMode, LaunchSettings, SessionConfig};

    fn test_session(home: &Path, model: Option<&str>) -> StoredSession {
        let mut storage = BTreeMap::new();
        storage.insert("KIMI_CODE_HOME".into(), home.to_string_lossy().into_owned());
        StoredSession {
            id: "00000000-0000-4000-8000-000000000001".into(),
            name: "kimi-test".into(),
            tool: HarnessId::Kimi,
            root_dir: "/tmp".into(),
            created_at: "2026-12-10T00:00:00Z".into(),
            last_connected_at: None,
            storage,
            delivery: DeliveryMode::Auto,
            config: SessionConfig {
                revision: 1,
                launch: LaunchSettings {
                    model: model.map(str::to_owned),
                    ..Default::default()
                },
            },
            conversation: None,
            conversations: Vec::new(),
        }
    }

    fn test_launch(state: StateDir, session: StoredSession, provider: Provider) -> LaunchContext {
        LaunchContext {
            state,
            session,
            conversation: String::new(),
            executable: PathBuf::from("/nonexistent/kimi"),
            environment: BTreeMap::new(),
            outpost: StdioLaunchServer {
                name: "outpost".into(),
                command: "outpost-terminal".into(),
                args: vec!["mcp".into()],
                env: BTreeMap::new(),
            },
            servers: Vec::new(),
            hook: vec!["outpost-terminal".into(), "hook".into()],
            provider: Some(provider),
        }
    }

    #[tokio::test]
    async fn create_does_not_preallocate_conversation() {
        let harness = KimiHarness;
        let created = harness
            .create("/tmp", &BTreeMap::new(), Path::new("/nonexistent/kimi"))
            .await
            .unwrap();
        assert_eq!(created, None);
    }

    #[tokio::test]
    async fn provider_requires_explicit_model_and_ignores_first_party_config_toml() {
        let dir = tempfile::tempdir().unwrap();
        let kimi_home = dir.path().join("kimi-home");
        std::fs::create_dir_all(&kimi_home).unwrap();
        // Even with a first-party Moonshot default_model in config.toml, a 3rd-party gateway
        // must not silently inherit it.
        std::fs::write(
            kimi_home.join("config.toml"),
            "default_model = \"kimi-code/k3.1-pro\"\n",
        )
        .unwrap();

        let state = StateDir::from_path(dir.path().join("state"));
        let provider_without_model = Provider {
            id: "4bf0e0a7e4a920e2b6e48e5b7381e0a1".into(),
            name: "Company Gateway".into(),
            api: ProviderApi::OpenAiCompletions,
            base_url: "https://gw.example.com/openai/v1".into(),
            model: None,
            skip_tls_verify: false,
            api_key: "secret-key".into(),
        };

        let harness = KimiHarness;
        let launch_missing = test_launch(
            state.clone(),
            test_session(&kimi_home, None),
            provider_without_model.clone(),
        );
        let err = harness
            .provider(&launch_missing, &provider_without_model)
            .await
            .unwrap_err();
        assert_eq!(err.details.field, Some(ErrorField::Model));

        // Provider default model is used when session model is absent.
        let mut provider_with_model = provider_without_model.clone();
        provider_with_model.model = Some("moonshot/k3.1-pro".into());
        let launch_default = test_launch(
            state.clone(),
            test_session(&kimi_home, None),
            provider_with_model.clone(),
        );
        let cfg = harness
            .provider(&launch_default, &provider_with_model)
            .await
            .unwrap();
        assert_eq!(cfg.env.get("KIMI_MODEL_NAME").map(String::as_str), Some("moonshot/k3.1-pro"));
        assert_eq!(
            cfg.env.get("KIMI_MODEL_BASE_URL").map(String::as_str),
            Some("https://gw.example.com/openai/v1")
        );
        assert_eq!(
            cfg.env.get("KIMI_MODEL_PROVIDER_TYPE").map(String::as_str),
            Some("openai")
        );
        assert_eq!(
            cfg.env.get("KIMI_MODEL_DISPLAY_NAME").map(String::as_str),
            Some("Company Gateway / moonshot/k3.1-pro")
        );

        // Session model overrides provider default model.
        let launch_override = test_launch(
            state,
            test_session(&kimi_home, Some("custom/override-model")),
            provider_with_model.clone(),
        );
        let cfg_override = harness
            .provider(&launch_override, &provider_with_model)
            .await
            .unwrap();
        assert_eq!(
            cfg_override.env.get("KIMI_MODEL_NAME").map(String::as_str),
            Some("custom/override-model")
        );
    }
}
