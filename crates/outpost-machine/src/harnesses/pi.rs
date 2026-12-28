//! Pi and omp (Oh My Pi) harness adapters: shared JSONL format + `parentSession` fork lineage,
//! `outpost.js` extension writer, per-session `omp` `--plugin-dir`, and `OUTPOST_PI_*` wiring.

use crate::db::StoredSession;
use crate::error::{MachineError, MachineResult};
use crate::harnesses::{
    plugin_mcp_command, ChatLaunch, Harness, HistoryMessage, HistoryMessageKind,
    HistoryMessageRole, LaunchContext, LaunchMcpServer, NativeConversation, ProviderLaunch,
};
use crate::state::{ensure_private_dir, write_file_atomic, write_if_changed, StateDir};
use crate::stores::{glob_confined, newest_path, timestamp_from_value, visit_lines, Scan, ScanCache};
use futures_util::future::BoxFuture;
use outpost_protocol::harness::{map_reasoning_effort_for_harness, DriverKind, HarnessId};
use outpost_protocol::provider::{Provider, ProviderApi};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

const PI_EXTENSION_JS: &str = r#"// Outpost's extension for Pi and omp (installed by Outpost machine service).
import { spawnSync } from 'node:child_process'

export default function outpost(pi) {
  const parse = name => {
    try {
      return JSON.parse(process.env[name] || 'null')
    } catch {
      return null
    }
  }
  // Pi: Outpost's MCP server and the session's own.
  const servers = parse('OUTPOST_PI_MCP')
  if (servers && typeof pi.registerMcpServer === 'function')
    for (const [name, config] of Object.entries(servers)) pi.registerMcpServer(name, config)
  // Pi and omp: optional 3rd-party provider and max context window override.
  const contextWindow = Number(process.env.OUTPOST_PI_CONTEXT_WINDOW) || 0
  const provider = parse('OUTPOST_PI_PROVIDER')
  if (provider && typeof pi.registerProvider === 'function') {
    const apiKey = process.env.OUTPOST_PROVIDER_API_KEY || ''
    if (provider.model) {
      const cw = provider.contextWindow || contextWindow || 200000
      pi.registerProvider('outpost', {
        baseUrl: provider.baseUrl,
        apiKey,
        api: provider.api,
        models: [
          {
            id: provider.model,
            name: provider.model,
            reasoning: true,
            thinkingLevelMap: {
              minimal: 'minimal',
              low: 'low',
              medium: 'medium',
              high: 'high',
              xhigh: 'xhigh',
              max: 'max',
            },
            input: ['text', 'image'],
            cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
            contextWindow: cw,
            maxTokens: Math.min(16384, cw),
          },
        ],
      })
    }
    if (provider.builtin) pi.registerProvider(provider.builtin, { baseUrl: provider.baseUrl, apiKey })
  }
  const applyContextWindow = ctx => {
    if (contextWindow > 0 && ctx && ctx.model && typeof ctx.model === 'object') {
      ctx.model.contextWindow = contextWindow
    }
  }
  // A terminal: tell Outpost which conversation the tool is in.
  const hook = parse('OUTPOST_PI_HOOK')
  const report = (ctx, source) => {
    const id = ctx && ctx.sessionManager && ctx.sessionManager.getSessionId && ctx.sessionManager.getSessionId()
    if (!Array.isArray(hook) || typeof id !== 'string') return
    spawnSync(hook[0], hook.slice(1), {
      input: JSON.stringify({ session_id: id, hook_event_name: 'SessionStart', source }),
      stdio: ['pipe', 'ignore', 'ignore'],
      timeout: 3000,
    })
  }
  pi.on('session_start', (event, ctx) => {
    applyContextWindow(ctx)
    report(ctx, (event && event.reason) || 'startup')
  })
  pi.on('session_switch', (event, ctx) => {
    applyContextWindow(ctx)
    report(ctx, (event && event.reason) || 'switch')
  })
  if (contextWindow > 0) {
    pi.on('model_select', (_event, ctx) => applyContextWindow(ctx))
  }
}
"#;

pub fn pi_extension_path(state: &StateDir) -> MachineResult<PathBuf> {
    let path = state.path("integrations/pi/outpost.js");
    write_if_changed(&path, PI_EXTENSION_JS.as_bytes(), 0o600)?;
    Ok(path)
}

fn mcp_entry_json(server: &LaunchMcpServer) -> Value {
    match server {
        LaunchMcpServer::Http { url, headers, .. } => {
            json!({ "type": "http", "url": url, "headers": headers })
        }
        LaunchMcpServer::Stdio(s) => {
            json!({ "type": "stdio", "command": s.command, "args": s.args, "env": s.env })
        }
    }
}

pub fn pi_servers_json(servers: &[LaunchMcpServer]) -> Value {
    let mut map = Map::new();
    for server in servers {
        let name = match server {
            LaunchMcpServer::Http { name, .. } => name,
            LaunchMcpServer::Stdio(s) => &s.name,
        };
        let mut val = mcp_entry_json(server);
        if name == "outpost"
            && let Some(obj) = val.as_object_mut()
        {
            obj.insert("exposure".into(), json!("direct"));
        }
        map.insert(name.clone(), val);
    }
    Value::Object(map)
}

fn text_of(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|b| {
                let obj = b.as_object()?;
                (obj.get("type").and_then(Value::as_str) == Some("text"))
                    .then(|| obj.get("text").and_then(Value::as_str))
                    .flatten()
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn pi_family_transcript(id: HarnessId, session: &StoredSession, conversation: &str) -> Option<PathBuf> {
    if !id.valid_native_id(conversation) {
        return None;
    }
    let home = PathBuf::from(session.primary_storage_home());
    newest_path(glob_confined(
        &home,
        &format!("sessions/*/*_{conversation}.jsonl"),
        None,
    ))
}

fn pi_family_history_session(
    harness: &dyn Harness,
    path: &Path,
    home: &Path,
) -> MachineResult<NativeConversation> {
    let rel = path
        .strip_prefix(home)
        .map_err(|_| MachineError::bad_request("Invalid session history path"))?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if parts.len() != 3 || parts[0] != "sessions" || !parts[2].ends_with(".jsonl") {
        return Err(MachineError::bad_request("Invalid session history path"));
    }
    let mut header: Option<Map<String, Value>> = None;
    let mut count = 0usize;
    visit_lines(path, 0, |line| {
        if let Some(rec) = line.record
            && rec.get("type").and_then(Value::as_str) == Some("session")
        {
            header = Some(rec);
            return false;
        }
        count += 1;
        count < 2
    });
    let header = header.ok_or_else(|| MachineError::bad_request("Invalid session file"))?;
    let id = header
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| harness.valid_id(s))
        .ok_or_else(|| MachineError::bad_request("Invalid session file"))?
        .to_owned();
    let forked_from = header
        .get("parentSession")
        .and_then(Value::as_str)
        .and_then(|p| Path::new(p).file_stem()?.to_str())
        .and_then(|stem| stem.rsplit('_').next())
        .filter(|s| harness.valid_id(s))
        .map(str::to_owned);
    let format = match header.get("version") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    Ok(NativeConversation {
        id,
        root: header
            .get("cwd")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        created: timestamp_from_value(header.get("timestamp")),
        updated: None,
        history: vec![path.to_path_buf()],
        storage: harness.storage(home.to_string_lossy().into_owned()),
        format,
        forked_from,
    })
}

fn pi_family_history_messages(record: &Map<String, Value>) -> Vec<HistoryMessage> {
    let at = timestamp_from_value(record.get("timestamp"));
    let ident = record.get("id").and_then(Value::as_str).map(str::to_owned);
    if record.get("type").and_then(Value::as_str) == Some("compaction")
        && let Some(summary) = record.get("summary").and_then(Value::as_str)
        && !summary.trim().is_empty()
    {
        return vec![HistoryMessage::new(
            HistoryMessageRole::Assistant,
            summary.to_owned(),
            at,
            None,
            HistoryMessageKind::Summary,
            ident,
        )];
    }
    if record.get("type").and_then(Value::as_str) != Some("message") {
        return Vec::new();
    }
    let Some(msg) = record.get("message").and_then(Value::as_object) else {
        return Vec::new();
    };
    let (role, kind) = match msg.get("role").and_then(Value::as_str) {
        Some("user") if msg.get("synthetic").and_then(Value::as_bool) != Some(true) => {
            (HistoryMessageRole::User, HistoryMessageKind::Message)
        }
        Some("assistant") => (HistoryMessageRole::Assistant, HistoryMessageKind::Message),
        Some("toolResult") => (HistoryMessageRole::Tool, HistoryMessageKind::ToolResult),
        _ => return Vec::new(),
    };
    let text = text_of(msg.get("content"));
    if text.trim().is_empty() {
        return Vec::new();
    }
    vec![HistoryMessage::new(role, text, at, None, kind, ident)]
}

fn pi_family_ends_turn(record: &Map<String, Value>) -> bool {
    if record.get("type").and_then(Value::as_str) != Some("message") {
        return false;
    }
    let Some(msg) = record.get("message").and_then(Value::as_object) else {
        return false;
    };
    if msg.get("role").and_then(Value::as_str) != Some("assistant") {
        return false;
    }
    let has_tool_call = msg
        .get("content")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some("toolCall"))
        });
    let stop = msg.get("stopReason").and_then(Value::as_str).unwrap_or("");
    !has_tool_call && matches!(stop, "stop" | "length" | "error" | "aborted")
}

fn pi_family_settings(id: HarnessId, launch: &LaunchContext) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(instr) = launch
        .session
        .config
        .launch
        .instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push("--append-system-prompt".into());
        out.push(instr.to_owned());
    }
    if launch.provider.is_none()
        && let Some(model) = launch
            .session
            .config
            .launch
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        out.push("--model".into());
        out.push(model.to_owned());
    }
    if let Some(effort) = launch
        .session
        .config
        .launch
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mapped = map_reasoning_effort_for_harness(id, effort);
        out.push("--thinking".into());
        out.push(mapped.to_owned());
    }
    out
}

fn pi_family_provider(
    id: HarnessId,
    launch: &LaunchContext,
    provider: &Provider,
) -> MachineResult<ProviderLaunch> {
    let (api, builtin) = match provider.api {
        ProviderApi::Anthropic => ("anthropic-messages", "anthropic"),
        ProviderApi::OpenAiCompletions => ("openai-completions", "openai"),
        ProviderApi::OpenAiResponses => ("openai-responses", "openai"),
        ProviderApi::Gemini => ("google-generative-ai", "google"),
    };
    let model = launch
        .session
        .config
        .launch
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            provider
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    let args = match model {
        Some(m) if id == HarnessId::Pi => {
            vec!["--provider".into(), "outpost".into(), "--model".into(), m.to_owned()]
        }
        Some(m) => vec!["--model".into(), format!("outpost/{m}")],
        None => Vec::new(),
    };
    let mut spec = json!({
        "baseUrl": provider.base_url,
        "api": api,
        "builtin": builtin,
    });
    if let Some(m) = model
        && let Some(obj) = spec.as_object_mut()
    {
        obj.insert("model".into(), json!(m));
    }
    if let Some(tokens) = launch.session.config.launch.context_window
        && let Some(obj) = spec.as_object_mut()
    {
        obj.insert("contextWindow".into(), json!(tokens));
    }
    let mut env = BTreeMap::new();
    env.insert("OUTPOST_PROVIDER_API_KEY".into(), provider.api_key.clone());
    env.insert("OUTPOST_PI_PROVIDER".into(), serde_json::to_string(&spec)?);
    // ACP display names can collide with a built-in model using a different
    // wire protocol. Select the registered provider by its qualified ID.
    let chat_model = model.map(|m| Some(format!("outpost/{m}")));
    Ok(ProviderLaunch { args, env, chat_model, ..Default::default() })
}

pub struct PiHarness;

impl Harness for PiHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Pi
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
        pi_family_transcript(HarnessId::Pi, session, conversation)
    }

    fn history_paths(&self, home: &Path) -> Vec<PathBuf> {
        glob_confined(home, "sessions/*/*.jsonl", None)
    }

    fn history_session(
        &self,
        path: &Path,
        home: &Path,
        _scan: &Scan,
        _cache: &ScanCache,
    ) -> MachineResult<NativeConversation> {
        pi_family_history_session(self, path, home)
    }

    fn history_messages(&self, record: &Map<String, Value>, _format: &str) -> Vec<HistoryMessage> {
        pi_family_history_messages(record)
    }

    fn ends_turn(&self, record: &Map<String, Value>, _format: &str) -> bool {
        pi_family_ends_turn(record)
    }

    fn mcp<'a>(&'a self, launch: &'a LaunchContext) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async move {
            let ext = pi_extension_path(&launch.state)?;
            Ok(vec!["-e".into(), ext.to_string_lossy().into_owned()])
        })
    }

    fn terminal_environment(&self, launch: &LaunchContext) -> BTreeMap<String, String> {
        let mut servers = Vec::with_capacity(1 + launch.servers.len());
        servers.push(LaunchMcpServer::Stdio(launch.outpost.clone()));
        servers.extend(launch.servers.iter().cloned());
        let mut env = BTreeMap::new();
        env.insert(
            "OUTPOST_PI_MCP".into(),
            serde_json::to_string(&pi_servers_json(&servers)).unwrap_or_default(),
        );
        env.insert(
            "OUTPOST_PI_HOOK".into(),
            serde_json::to_string(&launch.hook).unwrap_or_default(),
        );
        env
    }

    fn configure_launch(
        &self,
        launch: &mut LaunchContext,
        _driver: DriverKind,
    ) -> MachineResult<()> {
        if let Some(tokens) = launch.session.config.launch.context_window {
            launch
                .environment
                .insert("OUTPOST_PI_CONTEXT_WINDOW".into(), tokens.to_string());
        } else if !launch
            .session
            .config
            .launch
            .env
            .contains_key("OUTPOST_PI_CONTEXT_WINDOW")
        {
            launch.environment.remove("OUTPOST_PI_CONTEXT_WINDOW");
        }
        if let Some(ref effort) = launch.session.config.launch.reasoning_effort {
            let mapped = map_reasoning_effort_for_harness(HarnessId::Pi, effort);
            launch
                .environment
                .insert("OUTPOST_PI_THINKING".into(), mapped.to_owned());
        } else if !launch
            .session
            .config
            .launch
            .env
            .contains_key("OUTPOST_PI_THINKING")
        {
            launch.environment.remove("OUTPOST_PI_THINKING");
        }
        Ok(())
    }

    fn settings(&self, launch: &LaunchContext) -> Vec<String> {
        pi_family_settings(HarnessId::Pi, launch)
    }

    fn provider<'a>(
        &'a self,
        launch: &'a LaunchContext,
        provider: &'a Provider,
    ) -> BoxFuture<'a, MachineResult<ProviderLaunch>> {
        Box::pin(async move { pi_family_provider(HarnessId::Pi, launch, provider) })
    }

    fn resume(&self, _session: &StoredSession, conversation: &str) -> Vec<String> {
        vec!["--session-id".into(), conversation.to_owned()]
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
                "pi".into(),
                executable.to_string_lossy().into_owned(),
            ],
            env: BTreeMap::new(),
        })
    }

    fn is_interactive_invocation(&self, args: &[String]) -> bool {
        !args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-h" | "--help"
                    | "-V"
                    | "--version"
                    | "-p"
                    | "--print"
                    | "--mode"
                    | "mcp"
                    | "install"
                    | "remove"
                    | "update"
                    | "list"
                    | "config"
            )
        })
    }
}

pub struct OmpHarness;

impl Harness for OmpHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Omp
    }

    fn transcript(&self, session: &StoredSession, conversation: &str) -> Option<PathBuf> {
        pi_family_transcript(HarnessId::Omp, session, conversation)
    }

    fn history_paths(&self, home: &Path) -> Vec<PathBuf> {
        glob_confined(home, "sessions/*/*.jsonl", None)
    }

    fn history_session(
        &self,
        path: &Path,
        home: &Path,
        _scan: &Scan,
        _cache: &ScanCache,
    ) -> MachineResult<NativeConversation> {
        pi_family_history_session(self, path, home)
    }

    fn history_messages(&self, record: &Map<String, Value>, _format: &str) -> Vec<HistoryMessage> {
        pi_family_history_messages(record)
    }

    fn ends_turn(&self, record: &Map<String, Value>, _format: &str) -> bool {
        pi_family_ends_turn(record)
    }

    fn mcp<'a>(&'a self, launch: &'a LaunchContext) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async move {
            let root = launch
                .state
                .path(format!("integrations/omp/{}", launch.session.id));
            ensure_private_dir(&root)?;
            let plugin_json = format!(
                "{}\n",
                serde_json::to_string(&json!({
                    "$schema": "https://agent-plugins.org/schemas/1.0.0/plugin.schema.json",
                    "name": "outpost",
                }))?
            );
            write_file_atomic(&root.join("plugin.json"), plugin_json.as_bytes(), 0o600)?;

            let mut all_servers = Vec::with_capacity(1 + launch.servers.len());
            all_servers.push(LaunchMcpServer::Stdio(launch.outpost.clone()));
            all_servers.extend(launch.servers.iter().cloned());

            let mut mcp_map = Map::new();
            for (index, server) in all_servers.iter().enumerate() {
                match server {
                    LaunchMcpServer::Http { name, .. } => {
                        mcp_map.insert(name.clone(), mcp_entry_json(server));
                    }
                    LaunchMcpServer::Stdio(s) => {
                        let (cmd, args) =
                            plugin_mcp_command(&root, &format!("server-{index}"), s)?;
                        let mut entry = Map::new();
                        entry.insert("type".into(), json!("stdio"));
                        entry.insert("command".into(), json!(cmd));
                        if !args.is_empty() {
                            entry.insert("args".into(), json!(args));
                        }
                        entry.insert("env".into(), json!(s.env));
                        mcp_map.insert(s.name.clone(), Value::Object(entry));
                    }
                }
            }
            let mcp_json = format!(
                "{}\n",
                serde_json::to_string(&json!({
                    "$schema": "https://agent-plugins.org/schemas/1.0.0/mcp.schema.json",
                    "mcpServers": mcp_map,
                }))?
            );
            write_file_atomic(&root.join("mcp.json"), mcp_json.as_bytes(), 0o600)?;
            Ok(vec![
                "--plugin-dir".into(),
                root.to_string_lossy().into_owned(),
            ])
        })
    }

    fn hooks<'a>(&'a self, launch: &'a LaunchContext) -> BoxFuture<'a, MachineResult<Vec<String>>> {
        Box::pin(async move {
            let ext = pi_extension_path(&launch.state)?;
            Ok(vec!["-e".into(), ext.to_string_lossy().into_owned()])
        })
    }

    fn terminal_environment(&self, launch: &LaunchContext) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        env.insert(
            "OUTPOST_PI_HOOK".into(),
            serde_json::to_string(&launch.hook).unwrap_or_default(),
        );
        env
    }

    fn configure_launch(
        &self,
        launch: &mut LaunchContext,
        _driver: DriverKind,
    ) -> MachineResult<()> {
        if let Some(tokens) = launch.session.config.launch.context_window {
            launch
                .environment
                .insert("OUTPOST_PI_CONTEXT_WINDOW".into(), tokens.to_string());
        } else if !launch
            .session
            .config
            .launch
            .env
            .contains_key("OUTPOST_PI_CONTEXT_WINDOW")
        {
            launch.environment.remove("OUTPOST_PI_CONTEXT_WINDOW");
        }
        Ok(())
    }

    fn settings(&self, launch: &LaunchContext) -> Vec<String> {
        let mut out = pi_family_settings(HarnessId::Omp, launch);
        out.push("--allow-home".into());
        out
    }

    fn provider<'a>(
        &'a self,
        launch: &'a LaunchContext,
        provider: &'a Provider,
    ) -> BoxFuture<'a, MachineResult<ProviderLaunch>> {
        Box::pin(async move { pi_family_provider(HarnessId::Omp, launch, provider) })
    }

    fn resume(&self, session: &StoredSession, conversation: &str) -> Vec<String> {
        if self.transcript(session, conversation).is_some() {
            vec!["--resume".into(), conversation.to_owned()]
        } else {
            Vec::new()
        }
    }

    fn chat_resumable(&self, session: &StoredSession, conversation: &str) -> bool {
        self.transcript(session, conversation).is_some()
    }

    fn chat(
        &self,
        state: &StateDir,
        executable: &Path,
        launch: Option<&LaunchContext>,
    ) -> MachineResult<ChatLaunch> {
        let exe = executable.to_string_lossy().into_owned();
        let needs_ext = launch.is_some_and(|l| {
            l.provider.is_some() || l.session.config.launch.context_window.is_some()
        });
        let thinking = launch
            .and_then(|l| l.session.config.launch.reasoning_effort.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|e| map_reasoning_effort_for_harness(HarnessId::Omp, e));
        let command = if needs_ext || thinking.is_some() {
            let mut cmd = vec![exe, "--mode".into(), "acp".into()];
            if needs_ext {
                let ext = pi_extension_path(state)?;
                cmd.push("-e".into());
                cmd.push(ext.to_string_lossy().into_owned());
            }
            if let Some(level) = thinking {
                cmd.push(format!("--thinking={level}"));
            }
            cmd
        } else {
            vec![exe, "acp".into()]
        };
        Ok(ChatLaunch { command, env: BTreeMap::new() })
    }

    fn is_interactive_invocation(&self, args: &[String]) -> bool {
        if args
            .iter()
            .any(|a| matches!(a.as_str(), "-h" | "--help" | "-V" | "--version" | "-p" | "--print" | "--mode"))
        {
            return false;
        }
        if let Some(first) = args.first()
            && matches!(first.as_str(), "acp" | "config" | "plugin" | "update" | "install")
        {
            return false;
        }
        true
    }
}
