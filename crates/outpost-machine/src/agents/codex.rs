//! `outpost-terminal agent codex`: pure-Rust ACP v1 server speaking directly to
//! `codex app-server` over stdio (replacing the 2.1 MiB JS `codex-acp.js` bundle).

use crate::error::{MachineError, MachineResult};
use crate::harnesses::codex::toml_inline;
use crate::processes::platform_command;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, Mutex};

#[derive(Clone, Debug)]
struct AgentModeDef {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    approval_policy: &'static str,
    approvals_reviewer: &'static str,
    sandbox_type: &'static str,
}

const MODES: &[AgentModeDef] = &[
    AgentModeDef {
        id: "read-only",
        name: "Read-only",
        description: "Requires approval to edit files and access the internet.",
        approval_policy: "on-request",
        approvals_reviewer: "user",
        sandbox_type: "readOnly",
    },
    AgentModeDef {
        id: "workspace-write",
        name: "Workspace access",
        description: "Edit workspace files; ask before writing outside the workspace or accessing the network.",
        approval_policy: "on-request",
        approvals_reviewer: "user",
        sandbox_type: "workspaceWrite",
    },
    AgentModeDef {
        id: "agent",
        name: "Auto review",
        description: "Only ask for actions detected as potentially unsafe",
        approval_policy: "on-request",
        approvals_reviewer: "auto_review",
        sandbox_type: "workspaceWrite",
    },
    AgentModeDef {
        id: "agent-full-access",
        name: "Full access",
        description: "Unrestricted access to the internet and any file on your computer",
        approval_policy: "never",
        approvals_reviewer: "user",
        sandbox_type: "dangerFullAccess",
    },
];

impl AgentModeDef {
    fn find(id: &str) -> Option<&'static Self> {
        MODES.iter().find(|m| m.id == id)
    }

    fn default_mode() -> &'static Self {
        std::env::var("INITIAL_AGENT_MODE")
            .ok()
            .and_then(|m| Self::find(&m))
            .unwrap_or(&MODES[2])
    }

    fn sandbox_policy(&self, extra_dirs: &[String]) -> Value {
        match self.sandbox_type {
            "readOnly" => json!({ "type": "readOnly", "networkAccess": false }),
            "dangerFullAccess" => json!({ "type": "dangerFullAccess" }),
            _ => json!({
                "type": "workspaceWrite",
                "writableRoots": extra_dirs,
                "networkAccess": false,
                "excludeTmpdirEnvVar": false,
                "excludeSlashTmp": false,
            }),
        }
    }

    fn session_mode_state(&self) -> Value {
        let avail: Vec<Value> = MODES
            .iter()
            .map(|m| json!({ "id": m.id, "name": m.name, "description": m.description }))
            .collect();
        json!({ "availableModes": avail, "currentModeId": self.id })
    }

    fn mode_config_option(&self) -> Value {
        let options: Vec<Value> = MODES
            .iter()
            .map(|m| json!({ "value": m.id, "name": m.name, "description": m.description }))
            .collect();
        json!({
            "id": "mode",
            "name": "Mode",
            "description": "Approval and sandboxing preset for the session",
            "category": "mode",
            "type": "select",
            "currentValue": self.id,
            "options": options,
        })
    }
}

#[derive(Clone, Debug)]
struct CodexModel {
    id: String,
    name: String,
    default_effort: Option<String>,
    supported_efforts: Vec<(String, Option<String>)>,
    is_default: bool,
}

type RpcWaiters = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, (i64, String)>>>>>;

#[derive(Clone)]
struct AppServerClient {
    write_tx: mpsc::UnboundedSender<String>,
    waiters: RpcWaiters,
    next_id: Arc<AtomicU64>,
}

impl AppServerClient {
    async fn call(&self, method: &str, params: Value) -> Result<Value, (i64, String)> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().await.insert(id, tx);
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let line = serde_json::to_string(&msg).map_err(|e| (-32603, e.to_string()))?;
        if self.write_tx.send(line).is_err() {
            self.waiters.lock().await.remove(&id);
            return Err((-32603, "Codex app-server closed its input.".into()));
        }
        match rx.await {
            Ok(res) => res,
            Err(_) => Err((-32603, "Codex app-server disconnected.".into())),
        }
    }

    fn notify(&self, method: &str, params: Value) {
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        if let Ok(line) = serde_json::to_string(&msg) {
            let _ = self.write_tx.send(line);
        }
    }

    fn reply_result(&self, id: Value, result: Value) {
        let msg = json!({ "jsonrpc": "2.0", "id": id, "result": result });
        if let Ok(line) = serde_json::to_string(&msg) {
            let _ = self.write_tx.send(line);
        }
    }
}

struct SessionState {
    thread_id: String,
    additional_dirs: Vec<String>,
    mode: &'static AgentModeDef,
    models: Vec<CodexModel>,
    current_model: String,
    current_effort: Option<String>,
    current_turn_id: Option<String>,
    /// Active prompt completion resolver (ACP JSON-RPC request ID).
    pending_prompt: Option<Value>,
    seen_agent_deltas: HashSet<String>,
    seen_reasoning_deltas: HashSet<String>,
}

fn effort_display_name(effort: &str) -> String {
    let mut chars = effort.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

impl SessionState {
    fn config_options(&self) -> Vec<Value> {
        let mut opts = vec![self.mode.mode_config_option()];
        if !self.models.is_empty() {
            let model_opts: Vec<Value> = self
                .models
                .iter()
                .map(|m| json!({ "value": m.id, "name": m.name }))
                .collect();
            opts.push(json!({
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": self.current_model,
                "options": model_opts,
            }));
        }
        let mut effort_entries: Vec<(String, Option<String>)> = self
            .models
            .iter()
            .find(|m| m.id == self.current_model)
            .map(|m| m.supported_efforts.clone())
            .unwrap_or_default();
        if effort_entries.is_empty() {
            effort_entries = ["none", "minimal", "low", "medium", "high", "xhigh", "max"]
                .into_iter()
                .map(|e| (e.to_owned(), None))
                .collect();
        }
        if let Some(ref cur) = self.current_effort
            && !effort_entries.iter().any(|(e, _)| e == cur)
        {
            effort_entries.push((cur.clone(), None));
        }
        if !effort_entries.is_empty() {
            let current_val = self
                .current_effort
                .clone()
                .unwrap_or_else(|| effort_entries[0].0.clone());
            let effort_opts: Vec<Value> = effort_entries
                .into_iter()
                .map(|(value, desc)| {
                    let mut entry = json!({
                        "value": value,
                        "name": effort_display_name(&value),
                    });
                    if let Some(d) = desc
                        && let Some(obj) = entry.as_object_mut()
                    {
                        obj.insert("description".into(), Value::String(d));
                    }
                    entry
                })
                .collect();
            opts.push(json!({
                "id": "reasoning_effort",
                "name": "Reasoning effort",
                "category": "thought_level",
                "type": "select",
                "currentValue": current_val,
                "options": effort_opts,
            }));
        }
        opts
    }
}

struct CodexStartup {
    args: Vec<String>,
    config_json: Map<String, Value>,
    model_provider: Option<String>,
}

fn parse_startup_config() -> CodexStartup {
    let config_json = std::env::var("CODEX_CONFIG")
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let model_provider = std::env::var("MODEL_PROVIDER")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            config_json
                .get("model_provider")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });

    let mut args = vec!["app-server".to_owned()];
    if let Some(ref mp) = model_provider {
        if let Ok(t) = toml_inline(&Value::String(mp.clone())) {
            args.push("-c".into());
            args.push(format!("model_provider={t}"));
        }
        if let Some(def) = config_json
            .get("model_providers")
            .and_then(|p| p.get(mp))
            .filter(|v| v.is_object())
            && let Ok(t) = toml_inline(def)
        {
            args.push("-c".into());
            args.push(format!("model_providers.{mp}={t}"));
        }
    }
    if let Some(model) = config_json.get("model").and_then(Value::as_str)
        && let Ok(t) = toml_inline(&Value::String(model.to_owned()))
    {
        args.push("-c".into());
        args.push(format!("model={t}"));
    }
    if let Some(tokens) = config_json
        .get("model_context_window")
        .and_then(Value::as_u64)
    {
        args.push("-c".into());
        args.push(format!("model_context_window={tokens}"));
    }
    if let Some(catalog_path) = config_json
        .get("model_catalog_json")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        && let Ok(t) = toml_inline(&Value::String(catalog_path.to_owned()))
    {
        args.push("-c".into());
        args.push(format!("model_catalog_json={t}"));
    }
    if let Some(effort) = config_json
        .get("model_reasoning_effort")
        .and_then(Value::as_str)
        && let Ok(t) = toml_inline(&Value::String(effort.to_owned()))
    {
        args.push("-c".into());
        args.push(format!("model_reasoning_effort={t}"));
    }
    if let Some(features) = config_json.get("features").and_then(Value::as_object) {
        for (k, v) in features {
            if let Some(b) = v.as_bool() {
                args.push("-c".into());
                args.push(format!("features.{k}={b}"));
            }
        }
    }

    CodexStartup { args, config_json, model_provider }
}

fn to_codex_mcp_config(servers: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let Some(arr) = servers.and_then(Value::as_array) else {
        return out;
    };
    for s in arr {
        let Some(name) = s.get("name").and_then(Value::as_str) else {
            continue;
        };
        if let Some(url) = s.get("url").and_then(Value::as_str) {
            let mut headers = Map::new();
            if let Some(hlist) = s.get("headers").and_then(Value::as_array) {
                for h in hlist {
                    if let (Some(k), Some(v)) = (
                        h.get("name").and_then(Value::as_str),
                        h.get("value").and_then(Value::as_str),
                    ) {
                        headers.insert(k.to_owned(), Value::String(v.to_owned()));
                    }
                }
            }
            out.insert(
                name.to_owned(),
                json!({ "url": url, "http_headers": Value::Object(headers) }),
            );
        } else if let Some(command) = s.get("command").and_then(Value::as_str) {
            let args = s.get("args").cloned().unwrap_or_else(|| json!([]));
            let mut env = Map::new();
            if let Some(elist) = s.get("env").and_then(Value::as_array) {
                for e in elist {
                    if let (Some(k), Some(v)) = (
                        e.get("name").and_then(Value::as_str),
                        e.get("value").and_then(Value::as_str),
                    ) {
                        env.insert(k.to_owned(), Value::String(v.to_owned()));
                    }
                }
            }
            out.insert(
                name.to_owned(),
                json!({ "command": command, "args": args, "env": Value::Object(env) }),
            );
        }
    }
    out
}

fn build_session_config(
    base: &Map<String, Value>,
    cwd: &str,
    extra_dirs: &[String],
    mcp_servers: Option<&Value>,
) -> Value {
    let mut cfg = base.clone();
    let mut projects = Map::new();
    projects.insert(cwd.to_owned(), json!({ "trust_level": "trusted" }));
    for dir in extra_dirs {
        projects.insert(dir.clone(), json!({ "trust_level": "trusted" }));
    }
    cfg.insert("projects".into(), Value::Object(projects));
    let mcp = to_codex_mcp_config(mcp_servers);
    if !mcp.is_empty() {
        cfg.insert("mcp_servers".into(), Value::Object(mcp));
    }
    Value::Object(cfg)
}

fn build_turn_input(prompt: Option<&Value>) -> Vec<Value> {
    let Some(blocks) = prompt.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for b in blocks {
        match b.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = b.get("text").and_then(Value::as_str) {
                    items.push(json!({ "type": "text", "text": text, "text_elements": [] }));
                }
            }
            Some("image") => {
                if let Some(uri) = b
                    .get("uri")
                    .and_then(Value::as_str)
                    .filter(|u| u.starts_with("http://") || u.starts_with("https://") || u.starts_with("data:"))
                {
                    items.push(json!({ "type": "image", "url": uri }));
                } else if let (Some(mime), Some(data)) = (
                    b.get("mimeType").and_then(Value::as_str),
                    b.get("data").and_then(Value::as_str),
                ) {
                    items.push(json!({ "type": "image", "url": format!("data:{mime};base64,{data}") }));
                }
            }
            Some("resource_link") => {
                let uri = b.get("uri").and_then(Value::as_str).unwrap_or("");
                let name = b.get("name").and_then(Value::as_str).unwrap_or(uri);
                items.push(json!({
                    "type": "text",
                    "text": format!("[@{name}]({uri})"),
                    "text_elements": [],
                }));
            }
            Some("resource") => {
                if let Some(res) = b.get("resource").and_then(Value::as_object) {
                    let uri = res.get("uri").and_then(Value::as_str).unwrap_or("");
                    if let Some(text) = res.get("text").and_then(Value::as_str) {
                        items.push(json!({
                            "type": "text",
                            "text": format!("[{uri}]({uri})\n<context ref=\"{uri}\">\n{text}\n</context>"),
                            "text_elements": [],
                        }));
                    } else if let Some(blob) = res.get("blob").and_then(Value::as_str) {
                        let mime = res
                            .get("mimeType")
                            .and_then(Value::as_str)
                            .unwrap_or("application/octet-stream");
                        if mime.starts_with("image/") {
                            items.push(json!({
                                "type": "image",
                                "url": format!("data:{mime};base64,{blob}"),
                            }));
                        }
                    }
                }
            }
            _ => {}
        }
    }
    items
}

fn extract_system_prompt(params: &Map<String, Value>) -> Option<String> {
    let content = params
        .get("systemPrompt")
        .and_then(|s| s.get("content"))
        .and_then(Value::as_array)?;
    let text: String = content
        .iter()
        .filter_map(|b| {
            if b.get("type").and_then(Value::as_str) == Some("text") {
                b.get("text").and_then(Value::as_str)
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() { None } else { Some(text) }
}

async fn fetch_models(client: &AppServerClient) -> Vec<CodexModel> {
    let mut models = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let params = match &cursor {
            Some(c) => json!({ "cursor": c }),
            None => json!({}),
        };
        let Ok(res) = client.call("model/list", params).await else {
            break;
        };
        if let Some(arr) = res.get("data").and_then(Value::as_array) {
            for item in arr {
                let Some(id) = item.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let name = item
                    .get("displayName")
                    .or_else(|| item.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or(id);
                let default_effort = item
                    .get("defaultReasoningEffort")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let supported_efforts = item
                    .get("supportedReasoningEfforts")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|e| {
                                let eff = e
                                    .get("reasoningEffort")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned)?;
                                let desc = e
                                    .get("description")
                                    .and_then(Value::as_str)
                                    .map(str::to_owned);
                                Some((eff, desc))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let is_default = item.get("isDefault").and_then(Value::as_bool).unwrap_or(false);
                models.push(CodexModel {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    default_effort,
                    supported_efforts,
                    is_default,
                });
            }
        }
        cursor = res
            .get("nextCursor")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    models
}

fn item_title(item: &Value) -> String {
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("tool");
    match kind {
        "commandExecution" => item
            .get("command")
            .and_then(Value::as_str)
            .map(|c| format!("Run `{c}`"))
            .unwrap_or_else(|| "Run command".into()),
        "fileChange" => {
            if let Some(changes) = item.get("changes").and_then(Value::as_array)
                && let Some(first) = changes.first().and_then(|c| c.get("path")).and_then(Value::as_str)
            {
                if changes.len() > 1 {
                    return format!("Edit {first} (+{})", changes.len() - 1);
                }
                return format!("Edit {first}");
            }
            "Edit files".into()
        }
        "mcpToolCall" => {
            let server = item.get("server").and_then(Value::as_str).unwrap_or("mcp");
            let tool = item.get("tool").and_then(Value::as_str).unwrap_or("call");
            format!("{server}/{tool}")
        }
        "webSearch" => item
            .get("query")
            .and_then(Value::as_str)
            .map(|q| format!("Search: {q}"))
            .unwrap_or_else(|| "Web search".into()),
        "imageView" => item
            .get("path")
            .and_then(Value::as_str)
            .map(|p| format!("View {p}"))
            .unwrap_or_else(|| "View image".into()),
        "imageGeneration" => "Generate image".into(),
        _ => item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(kind)
            .to_owned(),
    }
}

fn item_acp_kind(item: &Value) -> &'static str {
    match item.get("type").and_then(Value::as_str).unwrap_or("") {
        "commandExecution" => "execute",
        "fileChange" => "edit",
        "webSearch" => "search",
        "imageView" => "read",
        _ => "other",
    }
}

fn item_failed(item: &Value) -> bool {
    matches!(
        item.get("status").and_then(Value::as_str),
        Some("failed" | "declined" | "error")
    ) || item
        .get("exitCode")
        .and_then(Value::as_i64)
        .is_some_and(|c| c != 0)
        || item.get("error").is_some_and(|e| !e.is_null())
}

pub async fn run_codex_agent() -> MachineResult<i32> {
    let codex_path = std::env::var("CODEX_PATH")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "codex".into());
    let startup = parse_startup_config();

    let (prog, argv) = platform_command(Path::new(&codex_path), &startup.args);
    let mut cmd = Command::new(&prog);
    cmd.args(&argv)
        .env("NO_BROWSER", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd.spawn().map_err(|e| {
        MachineError::internal(format!("Could not start Codex app-server ({codex_path}): {e}"))
    })?;
    let mut child_stdin = child.stdin.take().expect("piped stdin");
    let child_stdout = child.stdout.take().expect("piped stdout");

    let (srv_tx, mut srv_rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        while let Some(mut line) = srv_rx.recv().await {
            line.push('\n');
            if child_stdin.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            let _ = child_stdin.flush().await;
        }
        let _ = child_stdin.shutdown().await;
    });

    let srv_waiters: RpcWaiters = Arc::new(Mutex::new(HashMap::new()));
    let app_client = AppServerClient {
        write_tx: srv_tx,
        waiters: srv_waiters.clone(),
        next_id: Arc::new(AtomicU64::new(0)),
    };

    // Outbound ACP writer to chat-serve (stdout).
    let (acp_out_tx, mut acp_out_rx) = mpsc::unbounded_channel::<Value>();
    let acp_writer_task = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(msg) = acp_out_rx.recv().await {
            if let Ok(mut line) = serde_json::to_string(&msg) {
                line.push('\n');
                if stdout.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                let _ = stdout.flush().await;
            }
        }
    });

    // Pending ACP client requests (e.g. `session/request_permission` sent by us to chat-serve).
    let acp_waiters: Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let acp_req_seq = Arc::new(AtomicU64::new(1));

    let sessions: Arc<Mutex<HashMap<String, SessionState>>> = Arc::new(Mutex::new(HashMap::new()));

    // Spawn app-server stdout reader: routes RPC replies, notifications, and approval requests.
    let srv_w = srv_waiters.clone();
    let sess_rd = sessions.clone();
    let acp_tx_rd = acp_out_tx.clone();
    let acp_w_rd = acp_waiters.clone();
    let acp_seq_rd = acp_req_seq.clone();
    let app_cl_rd = app_client.clone();

    tokio::spawn(async move {
        let mut br = BufReader::new(child_stdout);
        let mut line = String::new();
        loop {
            line.clear();
            match br.read_line(&mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) else {
                        continue;
                    };
                    let has_id = obj.contains_key("id");
                    let method = obj.get("method").and_then(Value::as_str);

                    if has_id && method.is_none() {
                        if let Some(id_num) = obj.get("id").and_then(Value::as_u64)
                            && let Some(tx) = srv_w.lock().await.remove(&id_num)
                        {
                            if let Some(err) = obj.get("error") {
                                let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32603);
                                let msg = err
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("Codex error")
                                    .to_owned();
                                let _ = tx.send(Err((code, msg)));
                            } else {
                                let _ = tx.send(Ok(obj.get("result").cloned().unwrap_or(Value::Null)));
                            }
                        }
                        continue;
                    }

                    if has_id && let Some(m) = method {
                        let req_id = obj["id"].clone();
                        let params = obj.get("params").cloned().unwrap_or(Value::Null);
                        let m_owned = m.to_owned();
                        let tx_acp = acp_tx_rd.clone();
                        let w_acp = acp_w_rd.clone();
                        let seq_acp = acp_seq_rd.clone();
                        let cl = app_cl_rd.clone();
                        tokio::spawn(async move {
                            handle_server_approval(&m_owned, req_id, params, &tx_acp, &w_acp, &seq_acp, &cl).await;
                        });
                        continue;
                    }

                    if let Some(m) = method {
                        let params = obj.get("params").cloned().unwrap_or(Value::Null);
                        handle_server_notification(m, &params, &sess_rd, &acp_tx_rd).await;
                    }
                }
            }
        }
        // Fail any pending waiters and exit cleanly when codex app-server exits.
        for (_, tx) in srv_w.lock().await.drain() {
            let _ = tx.send(Err((-32603, "Codex app-server exited.".into())));
        }
        let mut sg = sess_rd.lock().await;
        for st in sg.values_mut() {
            if let Some(pid) = st.pending_prompt.take() {
                let _ = acp_tx_rd.send(json!({
                    "jsonrpc": "2.0",
                    "id": pid,
                    "error": { "code": -32603, "message": "Codex app-server exited." },
                }));
            }
        }
    });

    // Handshake with `codex app-server`.
    app_client
        .call(
            "initialize",
            json!({
                "clientInfo": {
                    "name": "outpost",
                    "title": "Outpost",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "capabilities": { "experimentalApi": true },
            }),
        )
        .await
        .map_err(|(_, m)| MachineError::internal(format!("Codex app-server initialize failed: {m}")))?;
    app_client.notify("initialized", json!({}));

    let config_base = Arc::new(startup.config_json);
    let model_provider = Arc::new(startup.model_provider);

    // Process ACP JSON-RPC messages from `chat-serve` on stdin.
    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut line = String::new();
    loop {
        line.clear();
        match stdin.read_line(&mut line).await {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(Value::Object(msg)) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let has_id = msg.contains_key("id");
                let method = msg.get("method").and_then(Value::as_str);

                // Reply to an outbound `session/request_permission` we sent to chat-serve.
                if has_id && method.is_none() {
                    if let Some(id_num) = msg.get("id").and_then(Value::as_u64)
                        && let Some(tx) = acp_waiters.lock().await.remove(&id_num)
                    {
                        let _ = tx.send(msg.get("result").cloned().unwrap_or(Value::Null));
                    }
                    continue;
                }

                let Some(method) = method else { continue };
                let id = msg.get("id").cloned();
                let params = msg
                    .get("params")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();

                match method {
                    "initialize" => {
                        if let Some(id) = id {
                            let _ = acp_out_tx.send(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": 1,
                                    "agentCapabilities": {
                                        "loadSession": true,
                                        "promptCapabilities": { "image": true },
                                        "mcpCapabilities": { "http": true },
                                        "sessionCapabilities": {
                                            "systemPrompt": {},
                                            "additionalDirectories": {},
                                        },
                                    },
                                    "agentInfo": {
                                        "name": "codex",
                                        "title": "Codex",
                                        "version": env!("CARGO_PKG_VERSION"),
                                    },
                                    "authMethods": [],
                                },
                            }));
                        }
                    }
                    "session/new" | "session/load" => {
                        let Some(id) = id else { continue };
                        let is_load = method == "session/load";
                        let cl = app_client.clone();
                        let sess = sessions.clone();
                        let tx = acp_out_tx.clone();
                        let cfg_base = config_base.clone();
                        let mp = model_provider.clone();
                        tokio::spawn(async move {
                            let cwd = params
                                .get("cwd")
                                .and_then(Value::as_str)
                                .unwrap_or(".")
                                .to_owned();
                            let extra_dirs: Vec<String> = params
                                .get("additionalDirectories")
                                .and_then(Value::as_array)
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|v| v.as_str().map(str::to_owned))
                                        .collect()
                                })
                                .unwrap_or_default();
                            let dev_inst = extract_system_prompt(&params);
                            let session_cfg =
                                build_session_config(&cfg_base, &cwd, &extra_dirs, params.get("mcpServers"));

                            let resp = if is_load {
                                let thread_id = params
                                    .get("sessionId")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_owned();
                                let mut req = Map::new();
                                req.insert("threadId".into(), Value::String(thread_id.clone()));
                                req.insert("cwd".into(), Value::String(cwd.clone()));
                                req.insert("config".into(), session_cfg);
                                if let Some(ref p) = *mp {
                                    req.insert("modelProvider".into(), Value::String(p.clone()));
                                }
                                if let Some(di) = dev_inst {
                                    req.insert("developerInstructions".into(), Value::String(di));
                                }
                                cl.call("thread/resume", Value::Object(req)).await
                            } else {
                                let mut req = Map::new();
                                req.insert("cwd".into(), Value::String(cwd.clone()));
                                req.insert("config".into(), session_cfg);
                                if let Some(ref p) = *mp {
                                    req.insert("modelProvider".into(), Value::String(p.clone()));
                                }
                                if let Some(di) = dev_inst {
                                    req.insert("developerInstructions".into(), Value::String(di));
                                }
                                cl.call("thread/start", Value::Object(req)).await
                            };

                            let resp = match resp {
                                Ok(r) => r,
                                Err((code, msg)) => {
                                    let _ = tx.send(json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "error": { "code": code, "message": msg },
                                    }));
                                    return;
                                }
                            };

                            let thread_id = resp
                                .get("thread")
                                .and_then(|t| t.get("id"))
                                .and_then(Value::as_str)
                                .or_else(|| params.get("sessionId").and_then(Value::as_str))
                                .unwrap_or("")
                                .to_owned();

                            // Replay prior conversation turns on `session/load`.
                            if is_load
                                && let Ok(read_res) = cl
                                    .call(
                                        "thread/read",
                                        json!({ "threadId": thread_id, "includeTurns": true }),
                                    )
                                    .await
                                && let Some(turns) = read_res
                                    .get("thread")
                                    .and_then(|t| t.get("turns"))
                                    .and_then(Value::as_array)
                            {
                                let mut msg_idx = 0usize;
                                for turn in turns {
                                    let Some(items) = turn.get("items").and_then(Value::as_array) else {
                                        continue;
                                    };
                                    for item in items {
                                        let itype = item.get("type").and_then(Value::as_str).unwrap_or("");
                                        if itype == "userMessage" {
                                            let text = extract_user_item_text(item);
                                            if !text.trim().is_empty() {
                                                let _ = tx.send(json!({
                                                    "jsonrpc": "2.0",
                                                    "method": "session/update",
                                                    "params": {
                                                        "sessionId": thread_id,
                                                        "update": {
                                                            "sessionUpdate": "user_message_chunk",
                                                            "messageId": format!("history-{msg_idx}"),
                                                            "content": { "type": "text", "text": text },
                                                        },
                                                    },
                                                }));
                                                msg_idx += 1;
                                            }
                                        } else if itype == "agentMessage"
                                            && let Some(text) = item.get("text").and_then(Value::as_str)
                                            && !text.trim().is_empty()
                                        {
                                            let _ = tx.send(json!({
                                                "jsonrpc": "2.0",
                                                "method": "session/update",
                                                "params": {
                                                    "sessionId": thread_id,
                                                    "update": {
                                                        "sessionUpdate": "agent_message_chunk",
                                                        "messageId": format!("history-{msg_idx}"),
                                                        "content": { "type": "text", "text": text },
                                                    },
                                                },
                                            }));
                                            msg_idx += 1;
                                        }
                                    }
                                }
                            }

                            let models = fetch_models(&cl).await;
                            let resp_model = resp
                                .get("model")
                                .and_then(Value::as_str)
                                .map(str::to_owned);
                            let current_model = resp_model
                                .or_else(|| models.iter().find(|m| m.is_default).map(|m| m.id.clone()))
                                .or_else(|| models.first().map(|m| m.id.clone()))
                                .unwrap_or_default();
                            let current_effort = resp
                                .get("reasoningEffort")
                                .and_then(Value::as_str)
                                .map(str::to_owned)
                                .or_else(|| {
                                    cfg_base
                                        .get("model_reasoning_effort")
                                        .and_then(Value::as_str)
                                        .map(str::to_owned)
                                })
                                .or_else(|| {
                                    models
                                        .iter()
                                        .find(|m| m.id == current_model)
                                        .and_then(|m| m.default_effort.clone())
                                });

                            let mode = AgentModeDef::default_mode();
                            let state = SessionState {
                                thread_id: thread_id.clone(),
                                additional_dirs: extra_dirs,
                                mode,
                                models,
                                current_model,
                                current_effort,
                                current_turn_id: None,
                                pending_prompt: None,
                                seen_agent_deltas: HashSet::new(),
                                seen_reasoning_deltas: HashSet::new(),
                            };
                            let modes_json = state.mode.session_mode_state();
                            let config_opts = state.config_options();
                            sess.lock().await.insert(thread_id.clone(), state);

                            let result = if is_load {
                                json!({ "modes": modes_json, "configOptions": config_opts })
                            } else {
                                json!({
                                    "sessionId": thread_id,
                                    "modes": modes_json,
                                    "configOptions": config_opts,
                                })
                            };
                            let _ = tx.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
                        });
                    }
                    "session/prompt" => {
                        let Some(id) = id else { continue };
                        let cl = app_client.clone();
                        let sess = sessions.clone();
                        let tx = acp_out_tx.clone();
                        tokio::spawn(async move {
                            let sid = params
                                .get("sessionId")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned();
                            let input = build_turn_input(params.get("prompt"));
                            let turn_req = {
                                let mut sg = sess.lock().await;
                                let Some(st) = sg.get_mut(&sid) else {
                                    let _ = tx.send(json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "error": { "code": -32602, "message": "Unknown session." },
                                    }));
                                    return;
                                };
                                st.pending_prompt = Some(id.clone());
                                st.seen_agent_deltas.clear();
                                st.seen_reasoning_deltas.clear();
                                let mut req = Map::new();
                                req.insert("threadId".into(), Value::String(st.thread_id.clone()));
                                req.insert("input".into(), Value::Array(input));
                                req.insert(
                                    "approvalPolicy".into(),
                                    Value::String(st.mode.approval_policy.into()),
                                );
                                req.insert(
                                    "approvalsReviewer".into(),
                                    Value::String(st.mode.approvals_reviewer.into()),
                                );
                                req.insert(
                                    "sandboxPolicy".into(),
                                    st.mode.sandbox_policy(&st.additional_dirs),
                                );
                                if !st.current_model.is_empty() {
                                    req.insert("model".into(), Value::String(st.current_model.clone()));
                                }
                                if let Some(ref eff) = st.current_effort {
                                    req.insert("effort".into(), Value::String(eff.clone()));
                                }
                                Value::Object(req)
                            };
                            match cl.call("turn/start", turn_req).await {
                                Ok(res) => {
                                    if let Some(tid) = res
                                        .get("turn")
                                        .and_then(|t| t.get("id"))
                                        .and_then(Value::as_str)
                                        && let Some(st) = sess.lock().await.get_mut(&sid)
                                    {
                                        st.current_turn_id = Some(tid.to_owned());
                                    }
                                }
                                Err((code, msg)) => {
                                    if let Some(st) = sess.lock().await.get_mut(&sid)
                                        && st.pending_prompt.as_ref() == Some(&id)
                                    {
                                        st.pending_prompt = None;
                                    }
                                    let _ = tx.send(json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "error": { "code": code, "message": msg },
                                    }));
                                }
                            }
                        });
                    }
                    "session/cancel" => {
                        let sid = params.get("sessionId").and_then(Value::as_str).unwrap_or("").to_owned();
                        let cl = app_client.clone();
                        let sess = sessions.clone();
                        tokio::spawn(async move {
                            let tid = sess
                                .lock()
                                .await
                                .get(&sid)
                                .and_then(|st| st.current_turn_id.clone());
                            if let Some(turn_id) = tid {
                                let _ = cl
                                    .call(
                                        "turn/interrupt",
                                        json!({ "threadId": sid, "turnId": turn_id }),
                                    )
                                    .await;
                            }
                        });
                    }
                    "session/set_mode" => {
                        let Some(id) = id else { continue };
                        let sid = params.get("sessionId").and_then(Value::as_str).unwrap_or("");
                        let mid = params.get("modeId").and_then(Value::as_str).unwrap_or("");
                        let mut sg = sessions.lock().await;
                        if let (Some(st), Some(mode)) = (sg.get_mut(sid), AgentModeDef::find(mid)) {
                            st.mode = mode;
                            let _ = acp_out_tx.send(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {},
                            }));
                        } else {
                            let _ = acp_out_tx.send(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32602, "message": "Invalid session or mode." },
                            }));
                        }
                    }
                    "session/set_config_option" => {
                        let Some(id) = id else { continue };
                        let sid = params.get("sessionId").and_then(Value::as_str).unwrap_or("");
                        let cid = params.get("configId").and_then(Value::as_str).unwrap_or("");
                        let val = params.get("value").and_then(Value::as_str).unwrap_or("");
                        let mut sg = sessions.lock().await;
                        let Some(st) = sg.get_mut(sid) else {
                            let _ = acp_out_tx.send(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32602, "message": "Unknown session." },
                            }));
                            continue;
                        };
                        let ok = match cid {
                            "mode" => {
                                if let Some(mode) = AgentModeDef::find(val) {
                                    st.mode = mode;
                                    true
                                } else {
                                    false
                                }
                            }
                            "model" => {
                                st.current_model = val.to_owned();
                                st.current_effort = st
                                    .models
                                    .iter()
                                    .find(|m| m.id == val)
                                    .and_then(|m| m.default_effort.clone());
                                true
                            }
                            "reasoning_effort" if !val.is_empty() => {
                                st.current_effort = Some(val.to_owned());
                                true
                            }
                            _ => false,
                        };
                        if ok {
                            let _ = acp_out_tx.send(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "configOptions": st.config_options() },
                            }));
                        } else {
                            let _ = acp_out_tx.send(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32602, "message": "Unknown configuration option." },
                            }));
                        }
                    }
                    "session/close" => {
                        let sid = params.get("sessionId").and_then(Value::as_str).unwrap_or("").to_owned();
                        sessions.lock().await.remove(&sid);
                        let _ = app_client
                            .call("thread/unsubscribe", json!({ "threadId": sid }))
                            .await;
                        if let Some(id) = id {
                            let _ = acp_out_tx.send(json!({ "jsonrpc": "2.0", "id": id, "result": {} }));
                        }
                    }
                    _ => {
                        if let Some(id) = id {
                            let _ = acp_out_tx.send(json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "error": { "code": -32601, "message": format!("Method not found: {method}") },
                            }));
                        }
                    }
                }
            }
        }
    }

    drop(app_client);
    let _ = child.kill().await;
    let _ = child.wait().await;
    drop(acp_out_tx);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), acp_writer_task).await;
    Ok(0)
}

fn extract_user_item_text(item: &Value) -> String {
    if let Some(t) = item.get("text").and_then(Value::as_str) {
        return t.to_owned();
    }
    if let Some(content) = item.get("content").and_then(Value::as_array) {
        return content
            .iter()
            .filter_map(|p| {
                if p.get("type").and_then(Value::as_str) == Some("text") {
                    p.get("text").and_then(Value::as_str)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
    }
    String::new()
}

async fn handle_server_notification(
    method: &str,
    params: &Value,
    sessions: &Arc<Mutex<HashMap<String, SessionState>>>,
    acp_tx: &mpsc::UnboundedSender<Value>,
) {
    let thread_id = params
        .get("threadId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let emit = |update: Value| {
        let _ = acp_tx.send(json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": { "sessionId": thread_id, "update": update },
        }));
    };

    match method {
        "turn/started" => {
            if let Some(tid) = params
                .get("turn")
                .and_then(|t| t.get("id"))
                .and_then(Value::as_str)
                && let Some(st) = sessions.lock().await.get_mut(thread_id)
            {
                st.current_turn_id = Some(tid.to_owned());
            }
        }
        "item/agentMessage/delta" => {
            let item_id = params.get("itemId").and_then(Value::as_str).unwrap_or("");
            let delta = params.get("delta").and_then(Value::as_str).unwrap_or("");
            if !delta.is_empty() {
                if let Some(st) = sessions.lock().await.get_mut(thread_id) {
                    st.seen_agent_deltas.insert(item_id.to_owned());
                }
                emit(json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": item_id,
                    "content": { "type": "text", "text": delta },
                }));
            }
        }
        "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
            let item_id = params.get("itemId").and_then(Value::as_str).unwrap_or("");
            let delta = params.get("delta").and_then(Value::as_str).unwrap_or("");
            if !delta.is_empty() {
                if let Some(st) = sessions.lock().await.get_mut(thread_id) {
                    st.seen_reasoning_deltas.insert(item_id.to_owned());
                }
                emit(json!({
                    "sessionUpdate": "agent_thought_chunk",
                    "messageId": item_id,
                    "content": { "type": "text", "text": delta },
                }));
            }
        }
        "item/reasoning/summaryPartAdded" => {
            let item_id = params.get("itemId").and_then(Value::as_str).unwrap_or("");
            if let Some(st) = sessions.lock().await.get_mut(thread_id) {
                st.seen_reasoning_deltas.insert(item_id.to_owned());
            }
            emit(json!({
                "sessionUpdate": "agent_thought_chunk",
                "messageId": item_id,
                "content": { "type": "text", "text": "\n\n" },
            }));
        }
        "item/commandExecution/outputDelta" => {
            let item_id = params.get("itemId").and_then(Value::as_str).unwrap_or("");
            let delta = params.get("delta").and_then(Value::as_str).unwrap_or("");
            if !delta.is_empty() {
                emit(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": item_id,
                    "status": "in_progress",
                    "_meta": { "terminal_output_delta": { "data": delta } },
                }));
            }
        }
        "item/started" => {
            let Some(item) = params.get("item") else { return };
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
            if matches!(
                kind,
                "commandExecution"
                    | "fileChange"
                    | "mcpToolCall"
                    | "dynamicToolCall"
                    | "webSearch"
                    | "imageView"
                    | "imageGeneration"
            ) {
                emit(json!({
                    "sessionUpdate": "tool_call",
                    "toolCallId": item.get("id").and_then(Value::as_str).unwrap_or(""),
                    "title": item_title(item),
                    "kind": item_acp_kind(item),
                    "status": "in_progress",
                    "rawInput": item,
                }));
            }
        }
        "item/completed" => {
            let Some(item) = params.get("item") else { return };
            let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
            let item_id = item.get("id").and_then(Value::as_str).unwrap_or("");
            match kind {
                "agentMessage" => {
                    let streamed = sessions
                        .lock()
                        .await
                        .get_mut(thread_id)
                        .map(|st| st.seen_agent_deltas.remove(item_id));
                    let Some(text) = item.get("text").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                        return;
                    };
                    if !streamed.unwrap_or(false) {
                        emit(json!({
                            "sessionUpdate": "agent_message_chunk",
                            "messageId": item_id,
                            "content": { "type": "text", "text": text },
                        }));
                    }
                    if streamed.is_some() && item["phase"] != "commentary"
                        && let Ok(Some(binding)) = crate::state::read_session_binding()
                    {
                        crate::harnesses::codex::visualization::publish(&binding, thread_id, text).await;
                    }
                }
                "reasoning" => {
                    let streamed = sessions
                        .lock()
                        .await
                        .get_mut(thread_id)
                        .is_some_and(|st| st.seen_reasoning_deltas.remove(item_id));
                    if !streamed
                        && let Some(summary) = item.get("summary").and_then(Value::as_array)
                    {
                        let text: String = summary
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n\n");
                        if !text.is_empty() {
                            emit(json!({
                                "sessionUpdate": "agent_thought_chunk",
                                "messageId": item_id,
                                "content": { "type": "text", "text": text },
                            }));
                        }
                    }
                }
                "commandExecution"
                | "fileChange"
                | "mcpToolCall"
                | "dynamicToolCall"
                | "webSearch"
                | "imageView"
                | "imageGeneration" => {
                    let status = if item_failed(item) { "failed" } else { "completed" };
                    let mut u = json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": item_id,
                        "title": item_title(item),
                        "status": status,
                        "rawOutput": item,
                    });
                    if let Some(output) = item.get("aggregatedOutput").and_then(Value::as_str)
                        && !output.is_empty()
                    {
                        u["content"] = json!([{ "type": "content", "content": { "type": "text", "text": output } }]);
                    }
                    emit(u);
                }
                _ => {}
            }
        }
        "turn/plan/updated" => {
            if let Some(plan) = params.get("plan").and_then(Value::as_array) {
                let entries: Vec<Value> = plan
                    .iter()
                    .filter_map(|step| {
                        let content = step.get("step").and_then(Value::as_str)?;
                        let status = match step.get("status").and_then(Value::as_str) {
                            Some("completed") => "completed",
                            Some("inProgress" | "in_progress") => "in_progress",
                            _ => "pending",
                        };
                        Some(json!({ "content": content, "priority": "medium", "status": status }))
                    })
                    .collect();
                emit(json!({ "sessionUpdate": "plan", "entries": entries }));
            }
        }
        "thread/tokenUsage/updated" => {
            if let Some(usage) = params.get("tokenUsage") {
                let used = usage
                    .get("last")
                    .or_else(|| usage.get("total"))
                    .and_then(|t| t.get("totalTokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let size = usage
                    .get("modelContextWindow")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                if size > 0 {
                    emit(json!({ "sessionUpdate": "usage_update", "used": used, "size": size }));
                }
            }
        }
        "turn/completed" => {
            let Some(turn) = params.get("turn") else { return };
            let status = turn.get("status").and_then(Value::as_str).unwrap_or("completed");
            if status == "inProgress" {
                return;
            }
            let prompt_id = {
                let mut sg = sessions.lock().await;
                let Some(st) = sg.get_mut(thread_id) else {
                    return;
                };
                st.current_turn_id = None;
                st.pending_prompt.take()
            };
            let Some(pid) = prompt_id else { return };
            match status {
                "interrupted" => {
                    let _ = acp_tx.send(json!({
                        "jsonrpc": "2.0",
                        "id": pid,
                        "result": { "stopReason": "cancelled" },
                    }));
                }
                "failed" => {
                    let err_obj = turn.get("error");
                    let auth = err_obj
                        .and_then(|e| e.get("codexErrorInfo"))
                        .and_then(Value::as_str)
                        == Some("unauthorized");
                    let code = if auth { -32000 } else { -32603 };
                    let msg = err_obj
                        .and_then(|e| e.get("message"))
                        .and_then(Value::as_str)
                        .unwrap_or("Codex turn failed.");
                    let _ = acp_tx.send(json!({
                        "jsonrpc": "2.0",
                        "id": pid,
                        "error": { "code": code, "message": msg },
                    }));
                }
                _ => {
                    let _ = acp_tx.send(json!({
                        "jsonrpc": "2.0",
                        "id": pid,
                        "result": { "stopReason": "end_turn" },
                    }));
                }
            }
        }
        _ => {}
    }
}

async fn handle_server_approval(
    method: &str,
    srv_req_id: Value,
    params: Value,
    acp_tx: &mpsc::UnboundedSender<Value>,
    acp_waiters: &Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    acp_seq: &Arc<AtomicU64>,
    app_client: &AppServerClient,
) {
    let thread_id = params
        .get("threadId")
        .and_then(Value::as_str)
        .unwrap_or("");
    let item_id = params
        .get("itemId")
        .and_then(Value::as_str)
        .unwrap_or("approval");

    match method {
        "item/commandExecution/requestApproval" => {
            let cmd = params
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or("Run command");
            let options = vec![
                json!({ "optionId": "allow_once", "name": "Yes, proceed", "kind": "allow_once" }),
                json!({ "optionId": "allow_session", "name": "Yes, for this session", "kind": "allow_always" }),
                json!({ "optionId": "decline", "name": "No, continue without running it", "kind": "reject_once" }),
                json!({ "optionId": "cancel", "name": "No, tell Codex what to do differently", "kind": "reject_once" }),
            ];
            let selected = ask_acp_permission(
                acp_tx,
                acp_waiters,
                acp_seq,
                thread_id,
                json!({ "toolCallId": item_id, "title": format!("Run `{cmd}`"), "kind": "execute", "rawInput": params }),
                options,
            )
            .await;
            let decision = match selected.as_deref() {
                Some("allow_once") => "accept",
                Some("allow_session") => "acceptForSession",
                Some("decline") => "decline",
                _ => "cancel",
            };
            app_client.reply_result(srv_req_id, json!({ "decision": decision }));
        }
        "item/fileChange/requestApproval" => {
            let options = vec![
                json!({ "optionId": "allow_once", "name": "Yes, proceed", "kind": "allow_once" }),
                json!({ "optionId": "allow_session", "name": "Yes, don't ask again for these files", "kind": "allow_always" }),
                json!({ "optionId": "cancel", "name": "No, tell Codex what to do differently", "kind": "reject_once" }),
            ];
            let selected = ask_acp_permission(
                acp_tx,
                acp_waiters,
                acp_seq,
                thread_id,
                json!({ "toolCallId": item_id, "title": "Apply file changes", "kind": "edit", "rawInput": params }),
                options,
            )
            .await;
            let decision = match selected.as_deref() {
                Some("allow_once") => "accept",
                Some("allow_session") => "acceptForSession",
                _ => "cancel",
            };
            app_client.reply_result(srv_req_id, json!({ "decision": decision }));
        }
        "item/permissions/requestApproval" => {
            let options = vec![
                json!({ "optionId": "turn", "name": "Yes, grant for this turn", "kind": "allow_once" }),
                json!({ "optionId": "session", "name": "Yes, grant for this session", "kind": "allow_always" }),
                json!({ "optionId": "reject", "name": "No, continue without permissions", "kind": "reject_once" }),
            ];
            let selected = ask_acp_permission(
                acp_tx,
                acp_waiters,
                acp_seq,
                thread_id,
                json!({ "toolCallId": item_id, "title": "Grant additional permissions", "kind": "other", "rawInput": params }),
                options,
            )
            .await;
            let perms = params.get("permissions").cloned().unwrap_or_else(|| json!({}));
            let reply = match selected.as_deref() {
                Some("turn") => json!({ "permissions": perms, "scope": "turn", "strictAutoReview": false }),
                Some("session") => json!({ "permissions": perms, "scope": "session", "strictAutoReview": false }),
                _ => json!({ "permissions": {}, "scope": "turn", "strictAutoReview": false }),
            };
            app_client.reply_result(srv_req_id, reply);
        }
        "mcpServer/elicitation/request" => {
            app_client.reply_result(
                srv_req_id,
                json!({ "action": "cancel", "content": null, "_meta": null }),
            );
        }
        "item/tool/requestUserInput" => {
            app_client.reply_result(srv_req_id, json!({ "answers": {} }));
        }
        _ => {
            app_client.reply_result(srv_req_id, json!({}));
        }
    }
}

async fn ask_acp_permission(
    acp_tx: &mpsc::UnboundedSender<Value>,
    acp_waiters: &Arc<Mutex<HashMap<u64, oneshot::Sender<Value>>>>,
    acp_seq: &Arc<AtomicU64>,
    session_id: &str,
    tool_call: Value,
    options: Vec<Value>,
) -> Option<String> {
    let req_id = acp_seq.fetch_add(1, Ordering::SeqCst);
    let (tx, rx) = oneshot::channel();
    acp_waiters.lock().await.insert(req_id, tx);
    let _ = acp_tx.send(json!({
        "jsonrpc": "2.0",
        "id": req_id,
        "method": "session/request_permission",
        "params": {
            "sessionId": session_id,
            "toolCall": tool_call,
            "options": options,
        },
    }));
    let resp = rx.await.ok()?;
    let outcome = resp.get("outcome")?;
    if outcome.get("outcome").and_then(Value::as_str) == Some("selected") {
        outcome
            .get("optionId")
            .and_then(Value::as_str)
            .map(str::to_owned)
    } else {
        None
    }
}
