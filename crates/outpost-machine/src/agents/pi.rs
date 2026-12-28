//! `outpost-terminal agent pi <pi>`: native Rust ACP v1 server fronting `pi --mode rpc`.

use crate::error::MachineResult;
use crate::harnesses::pi::{pi_extension_path, pi_servers_json};
use crate::harnesses::{LaunchMcpServer, StdioLaunchServer};
use crate::processes::platform_command;
use crate::state::StateDir;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, Mutex};
use uuid::Uuid;

fn text_of_content(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(|b| {
                let obj = b.as_object()?;
                if obj.get("type").and_then(Value::as_str) == Some("text") {
                    obj.get("text").and_then(Value::as_str)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn pairs_map(list: Option<&Value>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Some(arr) = list.and_then(Value::as_array) {
        for item in arr {
            if let (Some(n), Some(v)) = (
                item.get("name").and_then(Value::as_str),
                item.get("value").and_then(Value::as_str),
            ) {
                map.insert(n.to_owned(), v.to_owned());
            }
        }
    }
    map
}

#[derive(Clone)]
struct PiModel {
    provider: String,
    id: String,
    name: String,
}

type PiWaiters = Arc<Mutex<HashMap<String, oneshot::Sender<Result<Map<String, Value>, String>>>>>;

struct PiRpcState {
    session_id: String,
    write_tx: mpsc::UnboundedSender<String>,
    waiters: PiWaiters,
    turn: Arc<Mutex<Option<(Value, bool)>>>,
    models: Vec<PiModel>,
    model: Option<String>,
    thinking_level: Option<String>,
    _child: Child,
}

impl PiRpcState {
    async fn command(&self, cmd_type: &str, fields: Map<String, Value>) -> Result<Map<String, Value>, String> {
        let id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().await.insert(id.clone(), tx);
        let mut msg = fields;
        msg.insert("id".into(), Value::String(id.clone()));
        msg.insert("type".into(), Value::String(cmd_type.to_owned()));
        let line = serde_json::to_string(&Value::Object(msg)).map_err(|e| e.to_string())?;
        if self.write_tx.send(line).is_err() {
            self.waiters.lock().await.remove(&id);
            return Err("Pi process closed its input.".into());
        }
        match rx.await {
            Ok(res) => res,
            Err(_) => Err("Pi process exited.".into()),
        }
    }

    fn config_options(&self) -> Vec<Value> {
        let mut opts = Vec::new();
        if !self.models.is_empty() {
            let current = self
                .model
                .clone()
                .unwrap_or_else(|| format!("{}/{}", self.models[0].provider, self.models[0].id));
            let options: Vec<Value> = self
                .models
                .iter()
                .map(|m| json!({ "value": format!("{}/{}", m.provider, m.id), "name": m.name }))
                .collect();
            opts.push(json!({
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": current,
                "options": options,
            }));
        }
        let thinking_levels = [
            ("off", "Off"),
            ("minimal", "Minimal"),
            ("low", "Low"),
            ("medium", "Medium"),
            ("high", "High"),
            ("xhigh", "Xhigh"),
            ("max", "Max"),
        ];
        let current_thinking = self
            .thinking_level
            .clone()
            .unwrap_or_else(|| "off".to_owned());
        opts.push(json!({
            "id": "thinking",
            "name": "Thinking",
            "category": "thought_level",
            "type": "select",
            "currentValue": current_thinking,
            "options": thinking_levels
                .iter()
                .map(|(v, n)| json!({ "value": v, "name": n }))
                .collect::<Vec<_>>(),
        }));
        opts
    }
}

pub async fn run_pi_agent(state: &StateDir, executable: &str) -> MachineResult<i32> {
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(msg) = out_rx.recv().await {
            if let Ok(mut line) = serde_json::to_string(&msg) {
                line.push('\n');
                if stdout.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                let _ = stdout.flush().await;
            }
        }
    });

    let reply = |tx: &mpsc::UnboundedSender<Value>, id: Value, result: Value| {
        let _ = tx.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    };
    let fail = |tx: &mpsc::UnboundedSender<Value>, id: Value, code: i64, msg: &str| {
        let _ = tx.send(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": msg } }));
    };

    let session_slot: Arc<Mutex<Option<Arc<Mutex<PiRpcState>>>>> = Arc::new(Mutex::new(None));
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
                let id = msg.get("id").cloned();
                let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
                let params = msg
                    .get("params")
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();

                match method {
                    "initialize" => {
                        if let Some(id) = id {
                            reply(
                                &out_tx,
                                id,
                                json!({
                                    "protocolVersion": 1,
                                    "agentCapabilities": {
                                        "loadSession": true,
                                        "promptCapabilities": { "image": true },
                                        "mcpCapabilities": { "http": true },
                                        "sessionCapabilities": { "systemPrompt": {} },
                                    },
                                    "agentInfo": {
                                        "name": "pi",
                                        "title": "Pi",
                                        "version": env!("CARGO_PKG_VERSION"),
                                    },
                                    "authMethods": [],
                                }),
                            );
                        }
                    }
                    "session/new" | "session/load" => {
                        let Some(id) = id else { continue };
                        let is_load = method == "session/load";
                        if session_slot.lock().await.is_some() {
                            fail(&out_tx, id, -32603, "This Pi bridge already has a session.");
                            continue;
                        }
                        let sid = if is_load {
                            params
                                .get("sessionId")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_owned()
                        } else {
                            Uuid::new_v4().to_string()
                        };
                        let cwd = params
                            .get("cwd")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .unwrap_or_else(|| {
                                std::env::current_dir()
                                    .map(|p| p.to_string_lossy().into_owned())
                                    .unwrap_or_else(|_| ".".into())
                            });
                        let system_prompt = params
                            .get("systemPrompt")
                            .and_then(|s| s.get("content"))
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|b| {
                                        let o = b.as_object()?;
                                        if o.get("type").and_then(Value::as_str) == Some("text") {
                                            o.get("text").and_then(Value::as_str)
                                        } else {
                                            None
                                        }
                                    })
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            })
                            .filter(|s| !s.is_empty());

                        let neutral: Vec<LaunchMcpServer> = params
                            .get("mcpServers")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|s| {
                                        let name = s.get("name").and_then(Value::as_str)?.to_owned();
                                        if let Some(url) = s.get("url").and_then(Value::as_str) {
                                            Some(LaunchMcpServer::Http {
                                                name,
                                                url: url.to_owned(),
                                                headers: pairs_map(s.get("headers")),
                                            })
                                        } else {
                                            let command = s.get("command").and_then(Value::as_str)?.to_owned();
                                            let args = s
                                                .get("args")
                                                .and_then(Value::as_array)
                                                .map(|a| {
                                                    a.iter()
                                                        .filter_map(|v| v.as_str().map(str::to_owned))
                                                        .collect()
                                                })
                                                .unwrap_or_default();
                                            Some(LaunchMcpServer::Stdio(StdioLaunchServer {
                                                name,
                                                command,
                                                args,
                                                env: pairs_map(s.get("env")),
                                            }))
                                        }
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();

                        let ext_path = match pi_extension_path(state) {
                            Ok(p) => p,
                            Err(e) => {
                                fail(&out_tx, id, -32603, &e.message);
                                continue;
                            }
                        };
                        let mut pi_args = vec![
                            "--mode".into(),
                            "rpc".into(),
                            "--session-id".into(),
                            sid.clone(),
                            "-e".into(),
                            ext_path.to_string_lossy().into_owned(),
                        ];
                        if let Ok(raw_prov) = std::env::var("OUTPOST_PI_PROVIDER")
                            && let Ok(Value::Object(po)) = serde_json::from_str::<Value>(&raw_prov)
                            && let Some(model) = po.get("model").and_then(Value::as_str).filter(|s| !s.is_empty())
                        {
                            pi_args.push("--provider".into());
                            pi_args.push("outpost".into());
                            pi_args.push("--model".into());
                            pi_args.push(model.to_owned());
                        }
                        if let Some(sys) = system_prompt {
                            pi_args.push("--append-system-prompt".into());
                            pi_args.push(sys);
                        }
                        if let Ok(thinking) = std::env::var("OUTPOST_PI_THINKING")
                            && !thinking.trim().is_empty()
                        {
                            pi_args.push("--thinking".into());
                            pi_args.push(thinking.trim().to_owned());
                        }

                        let (prog, argv) = platform_command(Path::new(executable), &pi_args);
                        let mut cmd = Command::new(&prog);
                        cmd.args(&argv)
                            .current_dir(&cwd)
                            .env("OUTPOST_PI_MCP", pi_servers_json(&neutral).to_string())
                            .stdin(Stdio::piped())
                            .stdout(Stdio::piped())
                            .stderr(Stdio::inherit())
                            .kill_on_drop(true);
                        #[cfg(windows)]
                        {
                            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                            cmd.creation_flags(CREATE_NO_WINDOW);
                        }
                        let mut child = match cmd.spawn() {
                            Ok(c) => c,
                            Err(e) => {
                                fail(&out_tx, id, -32603, &format!("Could not start pi: {e}"));
                                continue;
                            }
                        };
                        let mut c_stdin = child.stdin.take().expect("piped stdin");
                        let c_stdout = child.stdout.take().expect("piped stdout");
                        let (w_tx, mut w_rx) = mpsc::unbounded_channel::<String>();
                        tokio::spawn(async move {
                            while let Some(mut s) = w_rx.recv().await {
                                s.push('\n');
                                if c_stdin.write_all(s.as_bytes()).await.is_err() {
                                    break;
                                }
                                let _ = c_stdin.flush().await;
                            }
                            let _ = c_stdin.shutdown().await;
                        });

                        let waiters: PiWaiters = Arc::new(Mutex::new(HashMap::new()));
                        let turn: Arc<Mutex<Option<(Value, bool)>>> = Arc::new(Mutex::new(None));

                        // Spawn Pi RPC stdout reader.
                        let w_rd = waiters.clone();
                        let t_rd = turn.clone();
                        let tx_rd = out_tx.clone();
                        let sid_rd = sid.clone();
                        tokio::spawn(async move {
                            let mut br = BufReader::new(c_stdout);
                            let mut raw = String::new();
                            let mut cur_msg_id = Uuid::new_v4().to_string();
                            loop {
                                raw.clear();
                                match br.read_line(&mut raw).await {
                                    Ok(0) | Err(_) => break,
                                    Ok(_) => {
                                        let trimmed = raw.trim();
                                        if trimmed.is_empty() {
                                            continue;
                                        }
                                        let Ok(Value::Object(rec)) = serde_json::from_str::<Value>(trimmed) else {
                                            continue;
                                        };
                                        let rtype = rec.get("type").and_then(Value::as_str).unwrap_or("");
                                        if rtype == "response"
                                            && let Some(rid) = rec.get("id").and_then(Value::as_str)
                                        {
                                            if let Some(tx) = w_rd.lock().await.remove(rid) {
                                                if rec.get("success").and_then(Value::as_bool) == Some(false) {
                                                    let err = rec
                                                        .get("error")
                                                        .and_then(Value::as_str)
                                                        .unwrap_or("Pi RPC command failed")
                                                        .to_owned();
                                                    let _ = tx.send(Err(err));
                                                } else {
                                                    let _ = tx.send(Ok(rec));
                                                }
                                            }
                                            continue;
                                        }
                                        if t_rd.lock().await.is_none() {
                                            continue;
                                        }
                                        let emit = |update: Value| {
                                            let _ = tx_rd.send(json!({
                                                "jsonrpc": "2.0",
                                                "method": "session/update",
                                                "params": { "sessionId": sid_rd, "update": update },
                                            }));
                                        };
                                        match rtype {
                                            "message_start"
                                                if rec
                                                    .get("message")
                                                    .and_then(|m| m.get("role"))
                                                    .and_then(Value::as_str)
                                                    == Some("assistant") =>
                                            {
                                                cur_msg_id = Uuid::new_v4().to_string();
                                            }
                                            "message_update" => {
                                                if let Some(ev) = rec.get("assistantMessageEvent").and_then(Value::as_object) {
                                                    let et = ev.get("type").and_then(Value::as_str).unwrap_or("");
                                                    if let Some(delta) = ev.get("delta").and_then(Value::as_str) {
                                                        if et == "text_delta" {
                                                            emit(json!({
                                                                "sessionUpdate": "agent_message_chunk",
                                                                "messageId": cur_msg_id,
                                                                "content": { "type": "text", "text": delta },
                                                            }));
                                                        } else if et == "thinking_delta" {
                                                            emit(json!({
                                                                "sessionUpdate": "agent_thought_chunk",
                                                                "messageId": cur_msg_id,
                                                                "content": { "type": "text", "text": delta },
                                                            }));
                                                        }
                                                    }
                                                }
                                            }
                                            "message_end" => {
                                                if let Some(m) = rec.get("message").and_then(Value::as_object)
                                                    && m.get("role").and_then(Value::as_str) == Some("assistant")
                                                    && m.get("stopReason").and_then(Value::as_str) == Some("error")
                                                    && let Some(em) = m.get("errorMessage").and_then(Value::as_str)
                                                {
                                                    emit(json!({
                                                        "sessionUpdate": "agent_message_chunk",
                                                        "messageId": cur_msg_id,
                                                        "content": { "type": "text", "text": format!("\n\n{em}") },
                                                    }));
                                                }
                                            }
                                            "tool_execution_start" => {
                                                let name = rec.get("toolName").and_then(Value::as_str).unwrap_or("tool");
                                                let kind = match name {
                                                    "bash" => "execute",
                                                    "read" => "read",
                                                    "edit" | "write" => "edit",
                                                    _ => "other",
                                                };
                                                emit(json!({
                                                    "sessionUpdate": "tool_call",
                                                    "toolCallId": rec.get("toolCallId").and_then(Value::as_str).unwrap_or(""),
                                                    "title": name,
                                                    "kind": kind,
                                                    "status": "in_progress",
                                                    "rawInput": rec.get("args").cloned().unwrap_or(Value::Null),
                                                }));
                                            }
                                            "tool_execution_end" => {
                                                let result = rec.get("result").cloned().unwrap_or_else(|| json!({}));
                                                let is_err = rec.get("isError").and_then(Value::as_bool).unwrap_or(false);
                                                let text = text_of_content(result.get("content"));
                                                emit(json!({
                                                    "sessionUpdate": "tool_call_update",
                                                    "toolCallId": rec.get("toolCallId").and_then(Value::as_str).unwrap_or(""),
                                                    "status": if is_err { "failed" } else { "completed" },
                                                    "rawOutput": result,
                                                    "content": [{ "type": "content", "content": { "type": "text", "text": text } }],
                                                }));
                                            }
                                            "agent_settled" => {
                                                if let Some((turn_id, aborted)) = t_rd.lock().await.take() {
                                                    let cancelled = aborted
                                                        || rec.get("aborted").and_then(Value::as_bool).unwrap_or(false);
                                                    let _ = tx_rd.send(json!({
                                                        "jsonrpc": "2.0",
                                                        "id": turn_id,
                                                        "result": { "stopReason": if cancelled { "cancelled" } else { "end_turn" } },
                                                    }));
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            }
                            // Fail pending waiters on child exit.
                            for (_, tx) in w_rd.lock().await.drain() {
                                let _ = tx.send(Err("Pi process exited.".into()));
                            }
                            std::process::exit(1);
                        });

                        let mut pi = PiRpcState {
                            session_id: sid.clone(),
                            write_tx: w_tx,
                            waiters,
                            turn,
                            models: Vec::new(),
                            model: None,
                            thinking_level: None,
                            _child: child,
                        };

                        // Load models + replay on session/load.
                        if let Ok(listed) = pi.command("get_available_models", Map::new()).await
                            && let Some(arr) = listed
                                .get("data")
                                .and_then(|d| d.get("models"))
                                .and_then(Value::as_array)
                        {
                            pi.models = arr
                                .iter()
                                .filter_map(|m| {
                                    let provider = m.get("provider").and_then(Value::as_str)?.to_owned();
                                    let mid = m.get("id").and_then(Value::as_str)?.to_owned();
                                    let name = m
                                        .get("name")
                                        .and_then(Value::as_str)
                                        .unwrap_or(&mid)
                                        .to_owned();
                                    Some(PiModel { provider, id: mid, name })
                                })
                                .collect();
                        }
                        if let Ok(st) = pi.command("get_state", Map::new()).await {
                            if let Some(cur) = st.get("data").and_then(|d| d.get("model"))
                                && let (Some(p), Some(mid)) = (
                                    cur.get("provider").and_then(Value::as_str),
                                    cur.get("id").and_then(Value::as_str),
                                )
                            {
                                pi.model = Some(format!("{p}/{mid}"));
                            }
                            if let Some(level) = st
                                .get("data")
                                .and_then(|d| d.get("thinkingLevel"))
                                .and_then(Value::as_str)
                            {
                                pi.thinking_level = Some(level.to_owned());
                            }
                        }
                        if is_load
                            && let Ok(resp) = pi.command("get_messages", Map::new()).await
                            && let Some(msgs) = resp
                                .get("data")
                                .and_then(|d| d.get("messages"))
                                .and_then(Value::as_array)
                        {
                            for (index, m) in msgs.iter().enumerate() {
                                let role = m.get("role").and_then(Value::as_str).unwrap_or("");
                                if role != "user" && role != "assistant" {
                                    continue;
                                }
                                let text = text_of_content(m.get("content"));
                                if text.trim().is_empty() {
                                    continue;
                                }
                                let kind = if role == "user" {
                                    "user_message_chunk"
                                } else {
                                    "agent_message_chunk"
                                };
                                let _ = out_tx.send(json!({
                                    "jsonrpc": "2.0",
                                    "method": "session/update",
                                    "params": {
                                        "sessionId": sid,
                                        "update": {
                                            "sessionUpdate": kind,
                                            "messageId": format!("history-{index}"),
                                            "content": { "type": "text", "text": text },
                                        },
                                    },
                                }));
                            }
                        }

                        let cfg_opts = pi.config_options();
                        *session_slot.lock().await = Some(Arc::new(Mutex::new(pi)));
                        let res = if is_load {
                            json!({ "configOptions": cfg_opts })
                        } else {
                            json!({ "sessionId": sid, "configOptions": cfg_opts })
                        };
                        reply(&out_tx, id, res);
                    }
                    "session/prompt" => {
                        let Some(id) = id else { continue };
                        let sess_opt = session_slot.lock().await.clone();
                        let Some(sess_arc) = sess_opt else {
                            fail(&out_tx, id, -32602, "Unknown session.");
                            continue;
                        };
                        let sess_id_param = params.get("sessionId").and_then(Value::as_str).unwrap_or("");
                        let blocks = params.get("prompt").and_then(Value::as_array).cloned().unwrap_or_default();
                        let tx_p = out_tx.clone();
                        let sess_id_owned = sess_id_param.to_owned();
                        tokio::spawn(async move {
                            let guard = sess_arc.lock().await;
                            if guard.session_id != sess_id_owned {
                                let _ = tx_p.send(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32602, "message": "Unknown session." } }));
                                return;
                            }
                            if guard.turn.lock().await.is_some() {
                                let _ = tx_p.send(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32603, "message": "A turn is already running." } }));
                                return;
                            }
                            *guard.turn.lock().await = Some((id.clone(), false));
                            let mut text_parts = Vec::new();
                            let mut images = Vec::new();
                            for b in &blocks {
                                match b.get("type").and_then(Value::as_str) {
                                    Some("text") => {
                                        if let Some(t) = b.get("text").and_then(Value::as_str) {
                                            text_parts.push(t.to_owned());
                                        }
                                    }
                                    Some("resource_link") => {
                                        let uri = b.get("uri").and_then(Value::as_str).unwrap_or("");
                                        let name = b.get("name").and_then(Value::as_str).unwrap_or(uri);
                                        text_parts.push(format!("[{name}]({uri})"));
                                    }
                                    Some("resource") => {
                                        if let Some(t) = b
                                            .get("resource")
                                            .and_then(|r| r.get("text"))
                                            .and_then(Value::as_str)
                                        {
                                            text_parts.push(t.to_owned());
                                        }
                                    }
                                    Some("image") => {
                                        if let (Some(data), Some(mime)) = (
                                            b.get("data").and_then(Value::as_str),
                                            b.get("mimeType").and_then(Value::as_str),
                                        ) {
                                            images.push(json!({ "type": "image", "data": data, "mimeType": mime }));
                                        }
                                    }
                                    _ => {}
                                }
                            }
                            let mut fields = Map::new();
                            fields.insert("message".into(), Value::String(text_parts.join("\n")));
                            if !images.is_empty() {
                                fields.insert("images".into(), Value::Array(images));
                            }
                            let res = guard.command("prompt", fields).await;
                            match res {
                                Ok(resp) => {
                                    if resp
                                        .get("data")
                                        .and_then(|d| d.get("disposition"))
                                        .and_then(Value::as_str)
                                        == Some("handled")
                                    {
                                        let mut tg = guard.turn.lock().await;
                                        if tg.as_ref().is_some_and(|(tid, _)| tid == &id) {
                                            *tg = None;
                                            let _ = tx_p.send(json!({
                                                "jsonrpc": "2.0",
                                                "id": id,
                                                "result": { "stopReason": "end_turn" },
                                            }));
                                        }
                                    }
                                }
                                Err(err) => {
                                    let mut tg = guard.turn.lock().await;
                                    if tg.as_ref().is_some_and(|(tid, _)| tid == &id) {
                                        *tg = None;
                                    }
                                    let _ = tx_p.send(json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "error": { "code": -32603, "message": err },
                                    }));
                                }
                            }
                        });
                    }
                    "session/cancel" => {
                        if let Some(sess_arc) = session_slot.lock().await.clone() {
                            tokio::spawn(async move {
                                let guard = sess_arc.lock().await;
                                if let Some(ref mut t) = *guard.turn.lock().await {
                                    t.1 = true;
                                }
                                let _ = guard.command("abort", Map::new()).await;
                            });
                        }
                    }
                    "session/set_config_option" => {
                        let Some(id) = id else { continue };
                        let config_id = params.get("configId").and_then(Value::as_str).unwrap_or("");
                        let value = params.get("value").and_then(Value::as_str);
                        let sess_opt = session_slot.lock().await.clone();
                        let (Some(sess_arc), Some(val)) = (
                            sess_opt,
                            value.filter(|v| {
                                config_id == "model"
                                    || (config_id == "thinking"
                                        && matches!(
                                            *v,
                                            "off"
                                                | "minimal"
                                                | "low"
                                                | "medium"
                                                | "high"
                                                | "xhigh"
                                                | "max"
                                        ))
                            }),
                        ) else {
                            fail(&out_tx, id, -32602, "Unknown configuration option.");
                            continue;
                        };
                        let config_id_owned = config_id.to_owned();
                        let val_owned = val.to_owned();
                        let tx_c = out_tx.clone();
                        tokio::spawn(async move {
                            let mut guard = sess_arc.lock().await;
                            let res = if config_id_owned == "model" {
                                let (provider, model_id) = match val_owned.split_once('/') {
                                    Some((p, m)) => (p.to_owned(), m.to_owned()),
                                    None => (String::new(), val_owned.clone()),
                                };
                                let mut fields = Map::new();
                                fields.insert("provider".into(), Value::String(provider));
                                fields.insert("modelId".into(), Value::String(model_id));
                                guard.command("set_model", fields).await.map(|_| {
                                    guard.model = Some(val_owned);
                                })
                            } else {
                                let mut fields = Map::new();
                                fields.insert("level".into(), Value::String(val_owned.clone()));
                                guard.command("set_thinking_level", fields).await.map(|_| {
                                    guard.thinking_level = Some(val_owned);
                                })
                            };
                            match res {
                                Ok(()) => {
                                    if let Ok(st) = guard.command("get_state", Map::new()).await
                                        && let Some(level) = st
                                            .get("data")
                                            .and_then(|d| d.get("thinkingLevel"))
                                            .and_then(Value::as_str)
                                    {
                                        guard.thinking_level = Some(level.to_owned());
                                    }
                                    let _ = tx_c.send(json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": { "configOptions": guard.config_options() },
                                    }));
                                }
                                Err(err) => {
                                    let _ = tx_c.send(json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "error": { "code": -32603, "message": err },
                                    }));
                                }
                            }
                        });
                    }
                    "session/close" => {
                        let _ = session_slot.lock().await.take();
                        if let Some(id) = id {
                            reply(&out_tx, id, json!({}));
                        }
                    }
                    _ => {
                        if let Some(id) = id {
                            fail(&out_tx, id, -32601, &format!("Method not found: {method}"));
                        }
                    }
                }
            }
        }
    }

    let _ = session_slot.lock().await.take();
    drop(out_tx);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), writer_task).await;
    Ok(0)
}
