//! Commands invoked by a coding tool inside an active Outpost session:
//! `hook`, `publish`, `open`, and `signal`.

use crate::error::{MachineError, MachineResult};
use crate::files::publish_file;
use crate::ipc;
use crate::processes::runner_session;
use crate::state::{Binding, StateDir};
use outpost_protocol::files::SessionFile;
use outpost_protocol::harness::DriverKind;
use serde_json::{json, Map, Value};
use std::io::Read;
use std::time::Duration;

const MAX_HOOK_INPUT_BYTES: usize = 16 * 1024 * 1024;
const MAX_SIGNAL_BYTES: usize = 32 * 1024;

fn filter_hook_payload(payload: &Map<String, Value>) -> Map<String, Value> {
    const KEPT_KEYS: &[&str] = &[
        "session_id",
        "hook_event_name",
        "agent_id",
        "isSidechain",
        "source",
        "conversationId",
        "hookEventName",
    ];
    let mut kept = Map::new();
    for &key in KEPT_KEYS {
        if let Some(val) = payload.get(key) {
            kept.insert(key.to_owned(), val.clone());
        }
    }
    if let Some(last) = payload.get("lastUserInput") {
        let has = last.as_str().is_some_and(|s| !s.is_empty());
        kept.insert("hasUserInput".into(), Value::Bool(has));
    }
    kept
}

/// Handle Codex visualizations locally. Only conversation identity and runner
/// metadata travel to the terminal daemon, never the message body.
pub async fn run_hook(binding: &Binding) -> MachineResult<()> {
    let Binding::Session { session_id, state_dir: state, .. } = binding else { return Ok(()) };
    let mut raw = Vec::new();
    let mut stdin = std::io::stdin().lock().take((MAX_HOOK_INPUT_BYTES + 1) as u64);
    if stdin.read_to_end(&mut raw).is_err() || raw.len() > MAX_HOOK_INPUT_BYTES {
        return Ok(());
    }
    let Ok(Value::Object(payload)) = serde_json::from_slice::<Value>(&raw) else {
        return Ok(());
    };
    if payload.get("hook_event_name").and_then(Value::as_str) == Some("Stop")
        && let Some(thread) = payload.get("session_id").and_then(Value::as_str)
        && let Some(text) = payload.get("last_assistant_message").and_then(Value::as_str)
        && let Some(note) = crate::harnesses::codex::visualization::publish(binding, thread, text).await
    {
        println!("{}", json!({ "systemMessage": note }));
    }
    let kept = filter_hook_payload(&payload);
    let sock = StateDir::terminal_socket_rel(session_id);
    let _ = ipc::request(
        state,
        &sock,
        &json!({
            "type": "hook",
            "payload": Value::Object(kept),
            "runner": runner_session(std::process::id()),
        }),
        Duration::from_secs(2),
    )
    .await;
    Ok(())
}

/// Notify the running driver (`terminal` or `chat`) that a published file was stored.
pub async fn files_changed(
    state: &StateDir,
    session_id: &str,
    driver: DriverKind,
    file: &SessionFile,
) {
    let sock = match driver {
        DriverKind::Chat => StateDir::chat_socket_rel(session_id),
        DriverKind::Terminal => StateDir::terminal_socket_rel(session_id),
    };
    let _ = ipc::request(
        state,
        &sock,
        &json!({ "type": "file", "file": file }),
        Duration::from_secs(2),
    )
    .await;
}

async fn send_signal(state: &StateDir, session_id: &str, kind: &str, payload: Value) -> MachineResult<()> {
    let encoded = serde_json::to_vec(&payload)?;
    if encoded.len() > MAX_SIGNAL_BYTES {
        return Err(MachineError::bad_request("Signals must fit within 32 KiB."));
    }
    let sock = StateDir::terminal_socket_rel(session_id);
    let reply = ipc::request(
        state,
        &sock,
        &json!({ "type": "signal", "signal": { "type": kind, "payload": payload } }),
        Duration::from_secs(15),
    )
    .await?;
    let Some(res) = reply else {
        return Err(MachineError::conflict(
            "No terminal client is connected to this session.",
        ));
    };
    if res.get("ok").and_then(Value::as_bool) != Some(true) {
        let msg = res
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Outpost did not accept the signal.");
        return Err(MachineError::conflict(msg));
    }
    Ok(())
}

/// Execute `outpost open`, `outpost signal`, or `outpost publish`.
pub async fn run_session_command(
    state: &StateDir,
    binding: &Binding,
    name: &str,
    args: &[String],
) -> MachineResult<()> {
    let Binding::Session { session_id, driver, .. } = binding else {
        return Err(MachineError::bad_request(format!(
            "`outpost {name}` requires a managed Outpost session."
        )));
    };
    match name {
        "open" => {
            if args.len() != 1 {
                return Err(MachineError::bad_request("Usage: outpost open URL"));
            }
            send_signal(state, session_id, "browser.open", json!({ "url": args[0] })).await
        }
        "signal" => {
            if args.len() != 2 {
                return Err(MachineError::bad_request("Usage: outpost signal TYPE JSON"));
            }
            let payload: Value = serde_json::from_str(&args[1])
                .map_err(|e| MachineError::bad_request(format!("Invalid signal JSON: {e}")))?;
            send_signal(state, session_id, &args[0], payload).await
        }
        "publish" => {
            if args.is_empty() || args.len() > 2 {
                return Err(MachineError::bad_request("Usage: outpost publish FILE [NAME]"));
            }
            let file =
                publish_file(state, session_id, &args[0], args.get(1).map(String::as_str)).await?;
            files_changed(state, session_id, *driver, &file).await;
            println!("{}", json!({ "stored": true, "file": file }));
            Ok(())
        }
        _ => Err(MachineError::bad_request("Unknown session command.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_hook_payload_keeps_codex_stop_identity_and_strips_message_body() {
        let raw = json!({
            "hook_event_name": "Stop",
            "session_id": "01a281af-ae82-73b2-9379-3d281238333a",
            "last_assistant_message": "secret assistant response",
            "cwd": "/tmp/project",
        });
        let kept = filter_hook_payload(raw.as_object().unwrap());
        assert_eq!(kept.get("hook_event_name"), Some(&json!("Stop")));
        assert_eq!(
            kept.get("session_id"),
            Some(&json!("01a281af-ae82-73b2-9379-3d281238333a"))
        );
        assert!(!kept.contains_key("last_assistant_message"));
        assert!(!kept.contains_key("cwd"));
    }
}
