//! Probing and stopping a session's running `serve` (terminal) or `chat-serve` (chat) driver.

use crate::error::MachineResult;
use crate::ipc;
use crate::processes::{end_tree, is_driver_process};
use crate::state::StateDir;
use outpost_protocol::activity::SessionActivity;
use serde::Deserialize;
use std::time::Duration;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriverStatus {
    pub version: String,
    pub protocol: u32,
    pub pid: u32,
    pub clients: u32,
    pub activity: SessionActivity,
    pub revision: u32,
}

#[derive(Clone, Debug, Default)]
pub struct SessionDrivers {
    pub terminal: Option<DriverStatus>,
    pub chat: Option<DriverStatus>,
}

async fn probe_one(state: &StateDir, rel: &str) -> MachineResult<Option<DriverStatus>> {
    let req = serde_json::json!({ "type": "status" });
    let val = match ipc::request(state, rel, &req, Duration::from_secs(3)).await {
        Ok(v) => v,
        Err(_) => ipc::request(state, rel, &req, Duration::from_secs(3))
            .await
            .unwrap_or(None),
    };
    Ok(val.and_then(|v| serde_json::from_value::<DriverStatus>(v).ok()))
}

pub async fn driver_status(state: &StateDir, session_id: &str) -> MachineResult<SessionDrivers> {
    let t_sock = StateDir::terminal_socket_rel(session_id);
    let c_sock = StateDir::chat_socket_rel(session_id);
    let (terminal, chat) = tokio::join!(probe_one(state, &t_sock), probe_one(state, &c_sock));
    Ok(SessionDrivers { terminal: terminal?, chat: chat? })
}

/// Stop both terminal and chat drivers for `session_id`, falling back to verified `end_tree`.
pub async fn stop_driver(state: &StateDir, session_id: &str) {
    let exe = state.executable_path();
    for (rel, role) in [
        (StateDir::terminal_socket_rel(session_id), "serve"),
        (StateDir::chat_socket_rel(session_id), "chat-serve"),
    ] {
        let status = probe_one(state, &rel).await.ok().flatten();
        let Some(status) = status else {
            let _ = std::fs::remove_file(state.path(&rel));
            continue;
        };
        let stopped = ipc::request(
            state,
            &rel,
            &serde_json::json!({ "type": "stop" }),
            Duration::from_secs(10),
        )
        .await
        .ok()
        .flatten();
        let still_up = stopped.is_none() || probe_one(state, &rel).await.ok().flatten().is_some();
        if still_up && is_driver_process(status.pid, &exe, role) {
            end_tree(status.pid).await;
        }
        let _ = std::fs::remove_file(state.path(&rel));
    }
}
