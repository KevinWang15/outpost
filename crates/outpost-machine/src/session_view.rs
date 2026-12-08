//! Joining or starting a session's driver (`terminal` or `chat`) on behalf of `node` streams.

use crate::db::{MachineDb, StoredSession};
use crate::drivers::driver_status;
use crate::error::{MachineError, MachineResult};
use crate::ipc::{self, IpcStream};
use crate::launch::{start_chat, start_terminal};
use crate::sessions::touch_session;
use crate::state::StateDir;
use bytes::Bytes;
use outpost_protocol::chat::CHAT_PROTOCOL_VERSION;
use outpost_protocol::frame::Frame;
use outpost_protocol::harness::DriverKind;
use outpost_protocol::machine::{ChatStreamArgs, TerminalStreamArgs};
use outpost_protocol::terminal::{valid_terminal_size, TERMINAL_PROTOCOL_VERSION};
use std::time::Duration;
use tokio::io::AsyncWriteExt;

pub struct OpenedSessionView {
    pub record: StoredSession,
    pub stream: IpcStream,
}

/// Join a running terminal/chat driver (or start it when `start == true`).
///
/// Cross-interface bridges (`TerminalChat` and `ChatTerminal`) are wired in Phase 4 when
/// `chat-serve` lands; in Phase 3 direct terminal-to-terminal and chat-to-chat streams work natively.
pub async fn open_terminal_view(
    state: &StateDir,
    args: &TerminalStreamArgs,
) -> MachineResult<OpenedSessionView> {
    if !valid_terminal_size(args.cols, args.rows)
        || args.scrollback.is_some_and(|s| !s.is_valid())
    {
        return Err(MachineError::bad_request("Invalid session attachment."));
    }
    let _sess_lock = state
        .lock(&format!("session-{}", args.session), Duration::from_secs(60))
        .await?;
    let record = MachineDb::open(state)?.require_session(&args.session)?;
    let running = driver_status(state, &record.id).await?;
    let driver = match (running.terminal.as_ref(), running.chat.as_ref()) {
        (Some(t), _) => {
            if t.protocol != TERMINAL_PROTOCOL_VERSION {
                return Err(MachineError::conflict(
                    "The running session uses an incompatible machine service. Stop it and start it again.",
                ));
            }
            DriverKind::Terminal
        }
        (None, Some(c)) => {
            if c.protocol != CHAT_PROTOCOL_VERSION {
                return Err(MachineError::conflict(
                    "The running session uses an incompatible machine service. Stop it and start it again.",
                ));
            }
            DriverKind::Chat
        }
        (None, None) => {
            if !args.start {
                return Err(MachineError::gone(
                    "The coding tool is stopped. Start it to continue the conversation.",
                ));
            }
            if record.tool.supports_terminal() {
                start_terminal(state, &record, args.cols, args.rows, args.scrollback).await?;
                DriverKind::Terminal
            } else {
                start_chat(state, &record).await?;
                DriverKind::Chat
            }
        }
    };
    touch_session(state, &record.id).await?;

    if driver == DriverKind::Chat {
        return Err(MachineError::conflict(
            "This session is running in Outpost Chat. Open it in Chat view.",
        ));
    }

    let sock_rel = StateDir::terminal_socket_rel(&record.id);
    let mut stream = ipc::connect(state, &sock_rel)
        .await?
        .ok_or_else(|| MachineError::bad_gateway("The session's terminal process is not reachable."))?;

    let attach = serde_json::json!({
        "type": "attach",
        "protocol": TERMINAL_PROTOCOL_VERSION,
        "cols": args.cols,
        "rows": args.rows,
        "scrollback": args.scrollback,
    });
    let frame = Frame::control(Bytes::from(serde_json::to_vec(&attach)?)).encode();
    stream.write_all(&frame).await?;
    stream.flush().await?;
    Ok(OpenedSessionView { record, stream })
}

pub async fn open_chat_view(
    state: &StateDir,
    args: &ChatStreamArgs,
) -> MachineResult<OpenedSessionView> {
    let _sess_lock = state
        .lock(&format!("session-{}", args.session), Duration::from_secs(60))
        .await?;
    let record = MachineDb::open(state)?.require_session(&args.session)?;
    let running = driver_status(state, &record.id).await?;
    let driver = match (running.terminal.as_ref(), running.chat.as_ref()) {
        (Some(t), _) => {
            if t.protocol != TERMINAL_PROTOCOL_VERSION {
                return Err(MachineError::conflict(
                    "The running session uses an incompatible machine service. Stop it and start it again.",
                ));
            }
            DriverKind::Terminal
        }
        (None, Some(c)) => {
            if c.protocol != CHAT_PROTOCOL_VERSION {
                return Err(MachineError::conflict(
                    "The running session uses an incompatible machine service. Stop it and start it again.",
                ));
            }
            DriverKind::Chat
        }
        (None, None) => {
            if !args.start {
                return Err(MachineError::gone(
                    "The coding tool is stopped. Start it to continue the conversation.",
                ));
            }
            start_chat(state, &record).await?;
            DriverKind::Chat
        }
    };
    touch_session(state, &record.id).await?;

    if driver == DriverKind::Terminal {
        return Err(MachineError::conflict(
            "This session is running in Terminal view.",
        ));
    }

    let sock_rel = StateDir::chat_socket_rel(&record.id);
    let stream = ipc::connect(state, &sock_rel)
        .await?
        .ok_or_else(|| MachineError::bad_gateway("The session's chat process is not reachable."))?;
    Ok(OpenedSessionView { record, stream })
}
