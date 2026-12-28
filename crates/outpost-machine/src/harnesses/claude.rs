//! Claude Code harness adapter: project transcripts + subagents, upfront UUIDs,
//! `--mcp-config`, `--settings` `SessionStart` hook, `.claude.json` API key approval,
//! and `claude-agent-acp` chat launcher.

use crate::db::StoredSession;
use crate::error::{MachineError, MachineResult};
use crate::harnesses::{
    hook_command, ChatLaunch, Harness, HistoryMessage, HistoryMessageKind, HistoryMessageRole,
    LaunchContext, LaunchMcpServer, NativeConversation, ProviderLaunch, StdioLaunchServer,
};
use crate::state::{is_executable_file, sha256_hex, write_file_atomic, StateDir};
use crate::stores::{
    extract_strings, glob_confined, newest_path, timestamp_from_system_time, timestamp_from_value,
    visit_lines, Scan, ScanCache,
};
use futures_util::future::BoxFuture;
use outpost_protocol::harness::{DriverKind, HarnessId};
use outpost_protocol::provider::Provider;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

pub struct ClaudeHarness;

/// Programmatically approve an `ANTHROPIC_API_KEY` suffix in Claude Code's `.claude.json`
/// so interactive launches skip the custom-key confirmation prompt.
pub async fn approve_claude_api_key(
    state: &StateDir,
    config_dir: &Path,
    api_key: &str,
) -> MachineResult<()> {
    let chars: Vec<char> = api_key.chars().collect();
    let suffix: String = chars[chars.len().saturating_sub(20)..].iter().collect();
    if suffix.is_empty() {
        return Ok(());
    }
    let config_path = config_dir.join(".claude.json");
    let lock_key = format!(
        "claude-config-{}",
        &sha256_hex(config_path.to_string_lossy().as_bytes())[..16]
    );
    let _guard = state.lock(&lock_key, Duration::from_secs(15)).await?;

    let mut current: Map<String, Value> = std::fs::read(&config_path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    let mut responses: Map<String, Value> = current
        .get("customApiKeyResponses")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let approved: Vec<String> = responses
        .get("approved")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let rejected: Vec<String> = responses
        .get("rejected")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let mut next_approved = approved.clone();
    if !next_approved.iter().any(|s| s == &suffix) {
        next_approved.push(suffix.clone());
    }
    let next_rejected: Vec<String> = rejected.iter().filter(|s| *s != &suffix).cloned().collect();
    if next_approved.len() == approved.len() && next_rejected.len() == rejected.len() {
        return Ok(());
    }

    responses.insert("approved".into(), json!(next_approved));
    if !rejected.is_empty() || responses.contains_key("rejected") {
        responses.insert("rejected".into(), json!(next_rejected));
    }
    current.insert("customApiKeyResponses".into(), Value::Object(responses));
    let bytes = serde_json::to_vec_pretty(&Value::Object(current))?;
    write_file_atomic(&config_path, &bytes, 0o600)?;
    Ok(())
}

fn mcp_config_args(list: &[LaunchMcpServer]) -> Vec<String> {
    let mut servers = Map::new();
    for server in list {
        match server {
            LaunchMcpServer::Http { name, url, headers } => {
                servers.insert(
                    name.clone(),
                    json!({ "type": "http", "url": url, "headers": headers }),
                );
            }
            LaunchMcpServer::Stdio(s) => {
                servers.insert(
                    s.name.clone(),
                    json!({
                        "type": "stdio",
                        "command": s.command,
                        "args": s.args,
                        "env": s.env,
                    }),
                );
            }
        }
    }
    vec![
        "--mcp-config".into(),
        serde_json::to_string(&json!({ "mcpServers": servers })).unwrap_or_default(),
    ]
}

fn leading_metadata(path: &Path) -> (String, Option<String>) {
    let mut root = String::new();
    let mut created: Option<String> = None;
    visit_lines(path, 0, |line| {
        if let Some(ref rec) = line.record {
            if root.is_empty()
                && let Some(cwd) = rec.get("cwd").and_then(Value::as_str)
            {
                root = cwd.to_owned();
            }
            if created.is_none() {
                created = timestamp_from_value(rec.get("timestamp"));
            }
            if !root.is_empty() && created.is_some() {
                return false;
            }
        }
        true
    });
    (root, created)
}

impl Harness for ClaudeHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Claude
    }

    fn create<'a>(
        &'a self,
        _root: &'a str,
        _environment: &'a BTreeMap<String, String>,
        _executable: &'a Path,
    ) -> BoxFuture<'a, MachineResult<Option<String>>> {
        Box::pin(async { Ok(Some(Uuid::new_v4().to_string())) })
    }

    fn transcript(&self, session: &StoredSession, conversation: &str) -> Option<PathBuf> {
        let store = PathBuf::from(session.primary_storage_home());
        newest_path(glob_confined(
            &store,
            &format!("projects/*/{conversation}.jsonl"),
            None,
        ))
    }

    fn history_paths(&self, home: &Path) -> Vec<PathBuf> {
        let mut out = glob_confined(home, "projects/*/*.jsonl", None);
        out.extend(glob_confined(
            home,
            "projects/*/*/subagents/agent-*.jsonl",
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
            .map_err(|_| MachineError::bad_request("Invalid Claude history path"))?;
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        let main = if parts.len() == 5
            && parts[0] == "projects"
            && self.valid_id(&parts[2])
            && parts[3] == "subagents"
        {
            home.join(&parts[0])
                .join(&parts[1])
                .join(format!("{}.jsonl", parts[2]))
        } else if parts.len() == 3
            && parts[0] == "projects"
            && path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(|stem| self.valid_id(stem))
        {
            path.to_path_buf()
        } else {
            return Err(MachineError::bad_request("Invalid Claude history path"));
        };
        let id = main
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_owned();
        let (root, created) = leading_metadata(&main);
        let updated = std::fs::metadata(&main)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(timestamp_from_system_time);
        Ok(NativeConversation {
            id,
            root,
            created,
            updated,
            history: vec![path.to_path_buf()],
            storage: self.storage(home.to_string_lossy().into_owned()),
            format: String::new(),
            forked_from: None,
        })
    }

    fn history_messages(&self, record: &Map<String, Value>, _format: &str) -> Vec<HistoryMessage> {
        let rec_type = record.get("type").and_then(Value::as_str).unwrap_or("");
        if rec_type != "user" && rec_type != "assistant" {
            return Vec::new();
        }
        if record.get("isMeta").and_then(Value::as_bool) == Some(true) {
            return Vec::new();
        }
        let Some(msg) = record.get("message").and_then(Value::as_object) else {
            return Vec::new();
        };
        let Some(content) = msg.get("content") else {
            return Vec::new();
        };
        let mut text = Vec::new();
        let mut results = Vec::new();
        let blocks: Vec<&Value> = match content {
            Value::Array(arr) => arr.iter().collect(),
            other => vec![other],
        };
        for block in blocks {
            if let Some(s) = block.as_str() {
                if !s.starts_with("data:") {
                    text.push(s.to_owned());
                }
            } else if let Some(obj) = block.as_object() {
                match obj.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(t) = obj.get("text") {
                            extract_strings(t, &mut text);
                        }
                    }
                    Some("tool_result") => {
                        if let Some(c) = obj.get("content") {
                            extract_strings(c, &mut results);
                        }
                    }
                    _ => {}
                }
            }
        }
        let at = timestamp_from_value(record.get("timestamp"));
        let turn_id = record
            .get("turnId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let uuid = record
            .get("uuid")
            .and_then(Value::as_str)
            .map(str::to_owned);

        let mut out = Vec::new();
        if !results.is_empty() {
            out.push(HistoryMessage::new(
                HistoryMessageRole::Tool,
                results.join("\n"),
                at.clone(),
                turn_id.clone(),
                HistoryMessageKind::ToolResult,
                uuid.as_ref().map(|u| format!("{u}:result")),
            ));
        }
        if !text.is_empty() {
            let role = if rec_type == "user" {
                HistoryMessageRole::User
            } else {
                HistoryMessageRole::Assistant
            };
            let kind = if record.get("isCompactSummary").and_then(Value::as_bool) == Some(true) {
                HistoryMessageKind::Summary
            } else {
                HistoryMessageKind::Message
            };
            out.push(HistoryMessage::new(role, text.join("\n"), at, turn_id, kind, uuid));
        }
        out
    }

    fn ends_turn(&self, record: &Map<String, Value>, _format: &str) -> bool {
        record.get("type").and_then(Value::as_str) == Some("system")
            && record.get("subtype").and_then(Value::as_str) == Some("turn_duration")
    }

    fn mcp<'a>(&'a self, launch: &'a LaunchContext) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async move {
            let mut list = Vec::with_capacity(1 + launch.servers.len());
            list.push(LaunchMcpServer::Stdio(launch.outpost.clone()));
            list.extend(launch.servers.iter().cloned());
            Ok(mcp_config_args(&list))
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
                "mcp"
                    | "config"
                    | "update"
                    | "doctor"
                    | "setup-token"
                    | "install"
                    | "migrate-installer"
                    | "plugin"
                    | "auth"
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
            let mcp_args = mcp_config_args(&[LaunchMcpServer::Stdio(outpost.clone())]);
            let mut out = Vec::with_capacity(user_args.len() + mcp_args.len());
            if let Some(sep) = user_args.iter().position(|a| a == "--") {
                out.extend_from_slice(&user_args[..sep]);
                out.extend(mcp_args);
                out.extend_from_slice(&user_args[sep..]);
            } else {
                out.extend_from_slice(user_args);
                out.extend(mcp_args);
            }
            Ok(out)
        })
    }

    fn configure_launch(
        &self,
        launch: &mut LaunchContext,
        _driver: DriverKind,
    ) -> MachineResult<()> {
        if let Some(tokens) = launch.session.config.launch.context_window {
            let value = tokens.to_string();
            launch
                .environment
                .insert("CLAUDE_CODE_MAX_CONTEXT_TOKENS".into(), value.clone());
            // Claude Code enforces 100k..=1M for CLAUDE_CODE_AUTO_COMPACT_WINDOW and warns outside it.
            if (100_000..=1_000_000).contains(&tokens) {
                launch
                    .environment
                    .insert("CLAUDE_CODE_AUTO_COMPACT_WINDOW".into(), value);
            }
        }
        Ok(())
    }

    fn settings(&self, launch: &LaunchContext) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(ref instr) = launch.session.config.launch.instructions {
            out.push("--append-system-prompt".into());
            out.push(instr.clone());
        }
        if let Some(ref model) = launch.session.config.launch.model {
            out.push("--model".into());
            out.push(model.clone());
        }
        if let Some(ref effort) = launch.session.config.launch.reasoning_effort {
            out.push("--effort".into());
            out.push(effort.clone());
        }
        out
    }

    fn provider<'a>(
        &'a self,
        launch: &'a LaunchContext,
        provider: &'a Provider,
    ) -> BoxFuture<'a, MachineResult<ProviderLaunch>> {
        Box::pin(async move {
            let config_dir = PathBuf::from(launch.session.primary_storage_home());
            approve_claude_api_key(&launch.state, &config_dir, &provider.api_key).await?;
            let model = if launch.session.config.launch.model.is_none() {
                provider.model.clone()
            } else {
                None
            };
            let mut env = BTreeMap::new();
            env.insert("ANTHROPIC_BASE_URL".into(), provider.base_url.clone());
            env.insert("ANTHROPIC_API_KEY".into(), provider.api_key.clone());
            let mut args = Vec::new();
            if let Some(ref m) = model {
                env.insert("ANTHROPIC_MODEL".into(), m.clone());
                args.push("--model".into());
                args.push(m.clone());
            }
            Ok(ProviderLaunch {
                args,
                env,
                unset: vec![
                    "ANTHROPIC_AUTH_TOKEN".into(),
                    "CLAUDE_CODE_OAUTH_TOKEN".into(),
                ],
                ..Default::default()
            })
        })
    }

    fn hooks<'a>(&'a self, launch: &'a LaunchContext) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async move {
            let command = hook_command(&launch.hook);
            let settings = json!({
                "hooks": {
                    "SessionStart": [{ "hooks": [{ "type": "command", "command": command, "timeout": 2 }] }]
                }
            });
            Ok(vec!["--settings".into(), serde_json::to_string(&settings)?])
        })
    }

    fn resume(&self, session: &StoredSession, conversation: &str) -> Vec<String> {
        if let Some(path) = self.transcript(session, conversation) {
            vec!["--resume".into(), path.to_string_lossy().into_owned()]
        } else {
            vec!["--session-id".into(), conversation.to_owned()]
        }
    }

    fn chat(&self, state: &StateDir, executable: &Path, _launch: Option<&LaunchContext>) -> MachineResult<ChatLaunch> {
        let adapter = state.path(if cfg!(windows) {
            "bin/claude-agent-acp.cmd"
        } else {
            "bin/claude-agent-acp"
        });
        if !is_executable_file(&adapter) {
            return Err(MachineError::conflict(
                "The Claude Code ACP adapter is missing. Open Software on the machine page to install it.",
            ));
        }
        let mut env = BTreeMap::new();
        env.insert(
            "CLAUDE_CODE_EXECUTABLE".into(),
            executable.to_string_lossy().into_owned(),
        );
        env.insert("CLAUDE_AGENT_ACP_PROTOCOL".into(), "v1".into());
        Ok(ChatLaunch {
            command: vec![adapter.to_string_lossy().into_owned()],
            env,
        })
    }

    fn chat_resumable(&self, session: &StoredSession, conversation: &str) -> bool {
        self.transcript(session, conversation).is_some()
    }
}
