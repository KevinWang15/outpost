//! Native Rust ACP v1 agent transports (`outpost-terminal agent <tool> [executable]`).
//!
//! Includes the pure-Rust `codex` adapter speaking `codex app-server` directly
//! (eliminating the 2.1 MiB Node/JS `codex-acp.js` bundle), plus `antigravity`,
//! `deepseek`, `kimi`, `nex`, and `pi` (`--mode rpc` -> ACP).

pub mod antigravity;
pub mod codex;
pub mod deepseek;
pub mod kimi;
pub mod nex;
pub mod pi;

use crate::error::{MachineError, MachineResult};
use crate::harnesses::HistoryMessageRole;
use crate::processes::platform_command;
use crate::state::StateDir;
use outpost_protocol::chat::JOURNAL_MAX_CHUNK_TEXT;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;

const REPLAY_MAX_MESSAGES: usize = 300;
const REPLAY_MAX_BYTES: usize = 512 * 1024;

pub trait RelayHooks: Send {
    fn to_agent(&mut self, _message: &mut Map<String, Value>) {}
    fn to_client(&mut self, message: Map<String, Value>) -> Vec<Map<String, Value>> {
        vec![message]
    }
}

/// Bidirectional NDJSON JSON-RPC relay between `stdin`/`stdout` and a native ACP subprocess.
pub async fn relay(
    executable: &str,
    args: &[String],
    mut hooks: impl RelayHooks + 'static,
) -> MachineResult<i32> {
    let (prog, argv) = platform_command(Path::new(executable), args);
    let mut cmd = Command::new(&prog);
    cmd.args(&argv)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(false);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| MachineError::internal(format!("Could not start {executable}: {e}")))?;
    let mut child_stdin = child.stdin.take().expect("piped stdin");
    let child_stdout = child.stdout.take().expect("piped stdout");

    let mut host_in = BufReader::new(tokio::io::stdin());
    let mut host_out = tokio::io::stdout();
    let mut child_out = BufReader::new(child_stdout);

    let mut host_line = String::new();
    let mut child_line = String::new();
    let mut host_eof = false;
    let mut child_eof = false;

    while !child_eof {
        tokio::select! {
            res = host_in.read_line(&mut host_line), if !host_eof => {
                match res {
                    Ok(0) | Err(_) => {
                        host_eof = true;
                        let _ = child_stdin.shutdown().await;
                    }
                    Ok(_) => {
                        let trimmed = host_line.trim();
                        if !trimmed.is_empty() {
                            match serde_json::from_str::<Value>(trimmed) {
                                Ok(Value::Object(mut obj)) => {
                                    hooks.to_agent(&mut obj);
                                    if let Ok(mut raw) = serde_json::to_string(&Value::Object(obj)) {
                                        raw.push('\n');
                                        if child_stdin.write_all(raw.as_bytes()).await.is_err()
                                            || child_stdin.flush().await.is_err()
                                        {
                                            break;
                                        }
                                    }
                                }
                                _ => {
                                    let _ = child.kill().await;
                                    break;
                                }
                            }
                        }
                        host_line.clear();
                    }
                }
            }
            res = child_out.read_line(&mut child_line) => {
                match res {
                    Ok(0) | Err(_) => {
                        child_eof = true;
                    }
                    Ok(_) => {
                        let trimmed = child_line.trim();
                        if !trimmed.is_empty() {
                            match serde_json::from_str::<Value>(trimmed) {
                                Ok(Value::Object(obj)) => {
                                    for out in hooks.to_client(obj) {
                                        if let Ok(mut raw) = serde_json::to_string(&Value::Object(out)) {
                                            raw.push('\n');
                                            if host_out.write_all(raw.as_bytes()).await.is_err() {
                                                let _ = child.kill().await;
                                                child_eof = true;
                                                break;
                                            }
                                        }
                                    }
                                    let _ = host_out.flush().await;
                                }
                                _ => {
                                    let _ = child.kill().await;
                                    child_eof = true;
                                }
                            }
                        }
                        child_line.clear();
                    }
                }
            }
        }
    }

    let status = child.wait().await;
    Ok(status.ok().and_then(|s| s.code()).unwrap_or(1))
}

/// Build bounded ACP `session/update` replay notifications from native `(role, text)` messages.
pub fn replay_notifications(
    session_id: &str,
    messages: Vec<(HistoryMessageRole, String)>,
) -> Vec<Map<String, Value>> {
    let filtered: Vec<(HistoryMessageRole, String)> = messages
        .into_iter()
        .filter(|(role, text)| *role != HistoryMessageRole::Tool && !text.trim().is_empty())
        .map(|(role, text)| (role, text.chars().take(JOURNAL_MAX_CHUNK_TEXT).collect()))
        .collect();
    let mut bytes = 0usize;
    let mut start = filtered.len();
    while start > 0
        && filtered.len() - start < REPLAY_MAX_MESSAGES
        && bytes + filtered[start - 1].1.len() <= REPLAY_MAX_BYTES
    {
        start -= 1;
        bytes += filtered[start].1.len();
    }
    filtered[start..]
        .iter()
        .enumerate()
        .map(|(index, (role, text))| {
            let kind = if *role == HistoryMessageRole::User {
                "user_message_chunk"
            } else {
                "agent_message_chunk"
            };
            let val = json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": kind,
                        "messageId": format!("history-{index}"),
                        "content": { "type": "text", "text": text },
                    },
                },
            });
            val.as_object().cloned().unwrap_or_default()
        })
        .collect()
}

/// Rewrite ACP `session/load` into `session/resume` and prepend native history replay before
/// forwarding the tool's response.
pub struct ResumeAsLoad<F> {
    resuming: HashMap<String, String>,
    loader: F,
    label: &'static str,
}

impl<F> ResumeAsLoad<F>
where
    F: Fn(&str) -> Vec<(HistoryMessageRole, String)> + Send,
{
    pub fn new(loader: F, label: &'static str) -> Self {
        Self { resuming: HashMap::new(), loader, label }
    }

    pub fn key(id: &Value) -> String {
        serde_json::to_string(id).unwrap_or_default()
    }

    pub fn on_to_agent(&mut self, message: &mut Map<String, Value>) {
        if message.get("method").and_then(Value::as_str) != Some("session/load") {
            return;
        }
        message.insert("method".into(), Value::String("session/resume".into()));
        if let Some(id) = message.get("id")
            && let Some(sid) = message
                .get("params")
                .and_then(|p| p.get("sessionId"))
                .and_then(Value::as_str)
        {
            self.resuming.insert(Self::key(id), sid.to_owned());
        }
    }

    pub fn on_to_client(&mut self, message: Map<String, Value>) -> Vec<Map<String, Value>> {
        let Some(id) = message.get("id") else {
            return vec![message];
        };
        if !message.contains_key("result") && !message.contains_key("error") {
            return vec![message];
        }
        let Some(reopened) = self.resuming.remove(&Self::key(id)) else {
            return vec![message];
        };
        if !message.contains_key("result") {
            return vec![message];
        }
        let _ = self.label;
        let mut out = replay_notifications(&reopened, (self.loader)(&reopened));
        out.push(message);
        out
    }
}

impl<F> RelayHooks for ResumeAsLoad<F>
where
    F: Fn(&str) -> Vec<(HistoryMessageRole, String)> + Send,
{
    fn to_agent(&mut self, message: &mut Map<String, Value>) {
        self.on_to_agent(message);
    }
    fn to_client(&mut self, message: Map<String, Value>) -> Vec<Map<String, Value>> {
        self.on_to_client(message)
    }
}

/// Dispatch `outpost-terminal agent <tool> [executable]`.
pub async fn run_agent(state: &StateDir, args: &[String]) -> MachineResult<i32> {
    let tool = args.first().map(String::as_str).unwrap_or("");
    let executable = args.get(1).map(String::as_str);
    match tool {
        "codex" => codex::run_codex_agent().await,
        "antigravity" => {
            let exe = executable.ok_or_else(|| {
                MachineError::bad_request("Usage: outpost-terminal agent antigravity <executable>")
            })?;
            antigravity::run_antigravity_agent(exe, &args[2..]).await
        }
        "deepseek" => {
            let exe = executable.ok_or_else(|| {
                MachineError::bad_request("Usage: outpost-terminal agent deepseek <executable>")
            })?;
            deepseek::run_deepseek_agent(exe).await
        }
        "kimi" => {
            let exe = executable.ok_or_else(|| {
                MachineError::bad_request("Usage: outpost-terminal agent kimi <executable>")
            })?;
            kimi::run_kimi_agent(exe).await
        }
        "nex" => {
            let exe = executable.ok_or_else(|| {
                MachineError::bad_request("Usage: outpost-terminal agent nex <executable>")
            })?;
            nex::run_nex_agent(exe).await
        }
        "pi" => {
            let exe = executable.ok_or_else(|| {
                MachineError::bad_request("Usage: outpost-terminal agent pi <executable>")
            })?;
            pi::run_pi_agent(state, exe).await
        }
        _ => Err(MachineError::bad_request(
            "Unknown agent adapter. Expected: codex, antigravity, deepseek, kimi, nex, or pi.",
        )),
    }
}
