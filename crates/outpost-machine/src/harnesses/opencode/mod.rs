//! Native OpenCode TUI and ACP. All overrides are scoped to the launched process.
mod store;

use super::{
    Harness, HistoryBytes, HistoryMessage, LaunchContext, LaunchMcpServer, NativeConversation,
    ProviderLaunch, StdioLaunchServer,
};
use crate::db::StoredSession;
use crate::error::{MachineError, MachineResult};
use crate::state::{StateDir, write_if_changed};
use crate::stores::{Scan, ScanCache};
use futures_util::future::BoxFuture;
use outpost_protocol::harness::{DriverKind, HarnessId};
use outpost_protocol::provider::{Provider, ProviderApi, effective_provider_model};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use url::Url;

pub struct OpenCodeHarness;

const CONFIG: &str = "OPENCODE_CONFIG_CONTENT";
type Environment = BTreeMap<String, String>;

fn config(env: &Environment) -> MachineResult<Value> {
    match env.get(CONFIG).filter(|v| !v.trim().is_empty()) {
        None => Ok(json!({})),
        Some(s) => serde_json::from_str::<Value>(s)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| {
                MachineError::conflict("OPENCODE_CONFIG_CONTENT must be a JSON object.")
            }),
    }
}

fn append(config: &mut Value, key: &str, value: Value) -> MachineResult<()> {
    if config[key].is_null() {
        config[key] = json!([]);
    }
    let list = config[key]
        .as_array_mut()
        .ok_or_else(|| MachineError::conflict(format!("Expected a list for OpenCode {key}.")))?;
    if !list.contains(&value) {
        list.push(value);
    }
    Ok(())
}

fn opencode_limit(tokens: u64) -> Value {
    // OpenCode's config schema requires `limit.output` alongside `limit.context`.
    let output = (tokens / 4).clamp(256, 65_536).min(tokens);
    json!({ "context": tokens, "output": output })
}

fn opencode_variant_options(api: ProviderApi, effort: &str) -> Value {
    let disabled = matches!(effort, "none" | "off");
    match api {
        ProviderApi::OpenAiCompletions => {
            json!({ "reasoningEffort": if disabled { "none" } else { effort } })
        }
        ProviderApi::OpenAiResponses => {
            if disabled {
                json!({ "reasoningEffort": "none" })
            } else {
                json!({
                    "reasoningEffort": effort,
                    "reasoningSummary": "auto",
                })
            }
        }
        ProviderApi::Anthropic => {
            if disabled {
                json!({ "thinking": { "type": "disabled" } })
            } else {
                json!({
                    "thinking": { "type": "adaptive" },
                    "effort": effort,
                })
            }
        }
        ProviderApi::Gemini => {
            if disabled {
                json!({ "thinkingConfig": { "includeThoughts": false, "thinkingBudget": 0 } })
            } else {
                json!({ "thinkingConfig": { "includeThoughts": true, "thinkingLevel": effort } })
            }
        }
    }
}

fn opencode_variants(api: ProviderApi, selected: &str) -> Value {
    let mut map = Map::new();
    for level in ["none", "minimal", "low", "medium", "high", "xhigh", "max"] {
        map.insert(level.to_owned(), opencode_variant_options(api, level));
    }
    if !map.contains_key(selected) {
        map.insert(selected.to_owned(), opencode_variant_options(api, selected));
    }
    Value::Object(map)
}

fn set_agent_variant(
    cfg: &mut Value,
    model: Option<&str>,
    variant: &str,
) -> MachineResult<()> {
    let agents = ensure_object(cfg, "agent", "agent")?;
    for name in ["build", "plan"] {
        let entry = agents.entry(name.to_owned()).or_insert_with(|| json!({}));
        let obj = entry.as_object_mut().ok_or_else(|| {
            MachineError::conflict(format!("Expected an object for OpenCode agent.{name}."))
        })?;
        obj.insert("variant".into(), json!(variant));
        if let Some(m) = model {
            obj.insert("model".into(), json!(m));
        }
    }
    Ok(())
}

fn ensure_object<'a>(
    val: &'a mut Value,
    key: &str,
    label: &str,
) -> MachineResult<&'a mut Map<String, Value>> {
    if val[key].is_null() {
        val[key] = json!({});
    }
    val[key]
        .as_object_mut()
        .ok_or_else(|| MachineError::conflict(format!("Expected an object for OpenCode {label}.")))
}

fn insert(config: &mut Value, key: &str, name: &str, value: Value) -> MachineResult<()> {
    if config[key].is_null() {
        config[key] = json!({});
    }
    let map = config[key]
        .as_object_mut()
        .ok_or_else(|| MachineError::conflict(format!("Expected an object for OpenCode {key}.")))?;
    map.insert(name.to_owned(), value);
    Ok(())
}

fn add_server(config: &mut Value, server: &LaunchMcpServer) -> MachineResult<()> {
    match server {
        LaunchMcpServer::Stdio(s) => {
            let mut command = vec![s.command.clone()];
            command.extend_from_slice(&s.args);
            insert(
                config,
                "mcp",
                &s.name,
                json!({
                    "type":"local", "command": command, "environment": s.env, "enabled": true
                }),
            )
        }
        LaunchMcpServer::Http { name, url, headers } => insert(
            config,
            "mcp",
            name,
            json!({
                "type":"remote", "url": url, "headers": headers, "enabled": true
            }),
        ),
    }
}

impl Harness for OpenCodeHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Opencode
    }

    fn home(&self, env: &Environment, _cwd: Option<&Path>) -> String {
        // OpenCode resolves relative OPENCODE_DB names inside its XDG data directory.
        let root = env
            .get("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                env.get("HOME")
                    .or_else(|| env.get("USERPROFILE"))
                    .map(PathBuf::from)
                    .unwrap_or_else(crate::state::home_dir)
                    .join(".local/share")
            });
        let db = env
            .get("OPENCODE_DB")
            .filter(|v| !v.is_empty())
            .map(String::as_str)
            .unwrap_or("opencode.db");
        if db == ":memory:" {
            return db.to_owned();
        }
        super::normalize_lexical(&root.join("opencode").join(db))
            .to_string_lossy()
            .into_owned()
    }

    fn configure_launch(
        &self,
        launch: &mut LaunchContext,
        driver: DriverKind,
    ) -> MachineResult<()> {
        let mut cfg = config(&launch.environment)?;
        let dir = launch.state.path("integrations/opencode");
        if let Some(text) = launch
            .session
            .config
            .launch
            .instructions
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            let path = dir.join(format!("{}.md", launch.session.id));
            write_if_changed(&path, text.as_bytes(), 0o600)?;
            append(&mut cfg, "instructions", json!(path))?;
        }
        if driver == DriverKind::Terminal {
            // Chat receives its servers through session/new or session/load.
            add_server(&mut cfg, &LaunchMcpServer::Stdio(launch.outpost.clone()))?;
            for server in &launch.servers {
                add_server(&mut cfg, server)?;
            }
            let plugin = dir.join("terminal.mjs");
            write_if_changed(&plugin, include_bytes!("terminal.mjs"), 0o600)?;
            let url = Url::from_file_path(plugin)
                .map_err(|_| MachineError::conflict("OpenCode needs an absolute plugin path."))?;
            append(&mut cfg, "plugin", json!(url.as_str()))?;
            launch.environment.insert(
                "OUTPOST_OPENCODE_HOOK".into(),
                serde_json::to_string(&launch.hook)?,
            );
        }
        let target_model = launch
            .session
            .config
            .launch
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                cfg.get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            });
        // When using a built-in provider with a qualified `provider/model` ID, patch that model's
        // limit in `OPENCODE_CONFIG_CONTENT` (preserving all built-in capabilities).
        if launch.provider.is_none()
            && let Some(tokens) = launch.session.config.launch.context_window
            && let Some(ref qualified) = target_model
            && let Some((prov_id, model_id)) = qualified.split_once('/')
            && !prov_id.is_empty()
            && !model_id.is_empty()
        {
            let providers = ensure_object(&mut cfg, "provider", "provider")?;
            let prov_entry = providers
                .entry(prov_id.to_owned())
                .or_insert_with(|| json!({}));
            let models = ensure_object(prov_entry, "models", "provider.models")?;
            let model_entry = models
                .entry(model_id.to_owned())
                .or_insert_with(|| json!({}));
            let model_obj = model_entry.as_object_mut().ok_or_else(|| {
                MachineError::conflict("Expected an object for OpenCode model override.")
            })?;
            model_obj.insert("limit".into(), opencode_limit(tokens));
        }
        // When using a built-in provider with a reasoning effort override, bind the variant
        // on the primary agents (`build` and `plan`) so interactive TUI launches select it.
        if launch.provider.is_none()
            && let Some(effort) = launch
                .session
                .config
                .launch
                .reasoning_effort
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            set_agent_variant(&mut cfg, target_model.as_deref(), effort)?;
        }
        launch.environment.insert(CONFIG.into(), cfg.to_string());
        Ok(())
    }

    fn provider<'a>(
        &'a self,
        launch: &'a LaunchContext,
        provider: &'a Provider,
    ) -> BoxFuture<'a, MachineResult<ProviderLaunch>> {
        Box::pin(async move {
            let model = effective_provider_model(
                provider.model.as_deref(),
                launch.session.config.launch.model.as_deref(),
            )
            .ok_or_else(|| MachineError::conflict("OpenCode requires a provider model ID."))?;
            let npm = match provider.api {
                ProviderApi::Anthropic => "@ai-sdk/anthropic",
                ProviderApi::OpenAiCompletions => "@ai-sdk/openai-compatible",
                ProviderApi::OpenAiResponses => "@ai-sdk/openai",
                ProviderApi::Gemini => "@ai-sdk/google",
            };
            let mut model_spec = json!({
                "name": model,
                "attachment": true,
                "modalities": { "input": ["text", "image"], "output": ["text"] }
            });
            if let Some(tokens) = launch.session.config.launch.context_window
                && let Some(obj) = model_spec.as_object_mut()
            {
                obj.insert("limit".into(), opencode_limit(tokens));
            }
            let reasoning_effort = launch
                .session
                .config
                .launch
                .reasoning_effort
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(effort) = reasoning_effort
                && let Some(obj) = model_spec.as_object_mut()
            {
                obj.insert("reasoning".into(), json!(true));
                obj.insert("options".into(), opencode_variant_options(provider.api, effort));
                obj.insert("variants".into(), opencode_variants(provider.api, effort));
            }
            let mut cfg = config(&launch.environment)?;
            insert(
                &mut cfg,
                "provider",
                "outpost",
                json!({
                    "name": provider.name, "npm": npm,
                    "options": { "baseURL": provider.base_url, "apiKey": "{env:OUTPOST_PROVIDER_API_KEY}" },
                    "models": {
                        (model): model_spec
                    }
                }),
            )?;
            let qualified = format!("outpost/{model}");
            cfg["model"] = json!(qualified);
            cfg["small_model"] = json!(qualified);
            cfg["enabled_providers"] = json!(["outpost"]);
            if let Some(effort) = reasoning_effort {
                set_agent_variant(&mut cfg, Some(&qualified), effort)?;
            }
            Ok(ProviderLaunch {
                env: BTreeMap::from([
                    (CONFIG.into(), cfg.to_string()),
                    ("OUTPOST_PROVIDER_API_KEY".into(), provider.api_key.clone()),
                ]),
                args: vec!["--model".into(), qualified.clone()],
                chat_model: Some(Some(qualified)),
                ..Default::default()
            })
        })
    }

    fn settings(&self, launch: &LaunchContext) -> Vec<String> {
        if launch.provider.is_none()
            && let Some(m) = launch
                .session
                .config
                .launch
                .model
                .as_deref()
                .filter(|s| !s.is_empty())
        {
            return vec!["--model".into(), m.into()];
        }
        Vec::new()
    }

    fn resume(&self, _session: &StoredSession, conversation: &str) -> Vec<String> {
        vec!["--session".into(), conversation.into()]
    }

    fn is_interactive_invocation(&self, args: &[String]) -> bool {
        !args
            .iter()
            .any(|a| matches!(a.as_str(), "-h" | "--help" | "-v" | "--version"))
            && !matches!(
                args.first().map(String::as_str),
                Some(
                    "completion"
                        | "acp"
                        | "mcp"
                        | "attach"
                        | "run"
                        | "debug"
                        | "providers"
                        | "auth"
                        | "agent"
                        | "upgrade"
                        | "uninstall"
                        | "serve"
                        | "web"
                        | "models"
                        | "stats"
                        | "export"
                        | "import"
                        | "github"
                        | "pr"
                        | "session"
                        | "plugin"
                        | "plug"
                        | "db"
                )
            )
    }

    fn attach_standalone_mcp<'a>(
        &'a self,
        _state: &'a StateDir,
        environment: &'a mut Environment,
        _cwd: &'a Path,
        outpost: &'a StdioLaunchServer,
        _hook: &'a [String],
        user_args: &'a [String],
    ) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async move {
            let mut cfg = config(environment)?;
            add_server(&mut cfg, &LaunchMcpServer::Stdio(outpost.clone()))?;
            environment.insert(CONFIG.into(), cfg.to_string());
            Ok(user_args.to_vec())
        })
    }

    fn history_paths(&self, home: &Path) -> Vec<PathBuf> {
        store::sessions(home).unwrap_or_default()
    }

    fn history_stat(
        &self,
        path: &Path,
        home: &Path,
        cache: &ScanCache,
    ) -> MachineResult<(u64, String)> {
        let session = store::session(path, home, cache)?;
        Ok((session.size, session.modified.clone()))
    }

    fn history_session(
        &self,
        path: &Path,
        home: &Path,
        _scan: &Scan,
        cache: &ScanCache,
    ) -> MachineResult<NativeConversation> {
        Ok(store::session(path, home, cache)?.conversation.clone())
    }

    fn history_bytes(&self, path: &Path) -> MachineResult<Option<HistoryBytes>> {
        store::snapshot(path).map(Some)
    }

    fn history_messages(&self, record: &Map<String, Value>, _format: &str) -> Vec<HistoryMessage> {
        record
            .get("message")
            .and_then(|m| HistoryMessage::deserialize(m).ok())
            .into_iter()
            .collect()
    }

    fn ends_turn(&self, record: &Map<String, Value>, _format: &str) -> bool {
        record.get("done").and_then(Value::as_bool) == Some(true)
    }

    fn transcript_offset(&self, session: &StoredSession, conversation: &str) -> u64 {
        store::cursor(&self.store_of(session), conversation).unwrap_or(0)
    }

    fn transcript_records(
        &self,
        session: &StoredSession,
        conversation: &str,
        after: u64,
    ) -> Option<Vec<(u64, Map<String, Value>)>> {
        Some(store::recent(&self.store_of(session), conversation, after).unwrap_or_default())
    }
}
