//! Joining or starting a session's driver (`terminal` or `chat`) on behalf of `node` streams,
//! including cross-interface virtual streams (`ChatTerminal` and `TerminalChat`).

use crate::chat_terminal::spawn_chat_terminal;
use crate::db::{MachineDb, StoredSession};
use crate::drivers::driver_status;
use crate::error::{MachineError, MachineResult};
use crate::ipc::{self, IpcStream};
use crate::launch::{start_chat, start_terminal};
use crate::sessions::touch_session;
use crate::state::StateDir;
use crate::terminal_chat::spawn_terminal_chat;
use bytes::Bytes;
use outpost_protocol::chat::CHAT_HOST_PROTOCOL_VERSION;
use outpost_protocol::frame::Frame;
use outpost_protocol::harness::DriverKind;
use outpost_protocol::machine::{ChatStreamArgs, TerminalStreamArgs};
use outpost_protocol::terminal::TERMINAL_PROTOCOL_VERSION;
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, DuplexStream, ReadBuf};

/// Unified async byte stream returned to `node` — either a direct IPC socket/pipe
/// or an in-process cross-interface bridge (`ChatTerminal` / `TerminalChat`).
pub enum SessionStream {
    Ipc(IpcStream),
    Virtual(DuplexStream),
}

impl AsyncRead for SessionStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Ipc(s) => Pin::new(s).poll_read(cx, buf),
            Self::Virtual(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for SessionStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Ipc(s) => Pin::new(s).poll_write(cx, buf),
            Self::Virtual(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Ipc(s) => Pin::new(s).poll_flush(cx),
            Self::Virtual(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Ipc(s) => Pin::new(s).poll_shutdown(cx),
            Self::Virtual(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

pub struct OpenedSessionView {
    pub record: StoredSession,
    pub stream: SessionStream,
}

/// Join a running terminal or chat driver (starting it if `args.start == true`) as a Terminal stream.
pub async fn open_terminal_view(
    state: &StateDir,
    args: &TerminalStreamArgs,
) -> MachineResult<OpenedSessionView> {
    if !args.attachment.is_valid() || args.scrollback.is_some_and(|s| !s.is_valid()) {
        return Err(MachineError::bad_request("Invalid session attachment."));
    }
    let (cols, rows) = args.attachment.initial_size();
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
            if c.protocol != CHAT_HOST_PROTOCOL_VERSION {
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
                start_terminal(state, &record, cols, rows, args.scrollback).await?;
                DriverKind::Terminal
            } else {
                start_chat(state, &record).await?;
                DriverKind::Chat
            }
        }
    };
    touch_session(state, &record.id).await?;

    if driver == DriverKind::Chat {
        // A chat bridge owns a new virtual grid. There is no shared PTY to resize.
        let duplex = spawn_chat_terminal(state.clone(), record.id.clone(), cols, rows).await?;
        return Ok(OpenedSessionView { record, stream: SessionStream::Virtual(duplex) });
    }

    let sock_rel = StateDir::terminal_socket_rel(&record.id);
    let mut stream = ipc::connect(state, &sock_rel)
        .await?
        .ok_or_else(|| MachineError::bad_gateway("The session's terminal process is not reachable."))?;

    let attach = serde_json::json!({
        "type": "attach",
        "protocol": TERMINAL_PROTOCOL_VERSION,
        "attachment": args.attachment,
        "scrollback": args.scrollback,
        "window": args.window,
    });
    let frame = Frame::control(Bytes::from(serde_json::to_vec(&attach)?)).encode();
    stream.write_all(&frame).await?;
    stream.flush().await?;
    Ok(OpenedSessionView { record, stream: SessionStream::Ipc(stream) })
}

/// Join a running chat or terminal driver (starting chat if `args.start == true`) as a Chat stream.
pub async fn open_chat_view(
    state: &StateDir,
    args: &ChatStreamArgs,
) -> MachineResult<OpenedSessionView> {
    let _sess_lock = state
        .lock(&format!("session-{}", args.session), Duration::from_secs(60))
        .await?;
    let record = MachineDb::open(state)?.require_session(&args.session)?;
    let running = driver_status(state, &record.id).await?;
    let (driver, term_pid) = match (running.terminal.as_ref(), running.chat.as_ref()) {
        (Some(t), _) => {
            if t.protocol != TERMINAL_PROTOCOL_VERSION {
                return Err(MachineError::conflict(
                    "The running session uses an incompatible machine service. Stop it and start it again.",
                ));
            }
            (DriverKind::Terminal, Some(t.pid))
        }
        (None, Some(c)) => {
            if c.protocol != CHAT_HOST_PROTOCOL_VERSION {
                return Err(MachineError::conflict(
                    "The running session uses an incompatible machine service. Stop it and start it again.",
                ));
            }
            (DriverKind::Chat, None)
        }
        (None, None) => {
            if !args.start {
                return Err(MachineError::gone(
                    "The coding tool is stopped. Start it to continue the conversation.",
                ));
            }
            start_chat(state, &record).await?;
            (DriverKind::Chat, None)
        }
    };
    touch_session(state, &record.id).await?;

    if driver == DriverKind::Terminal {
        let pid = term_pid.unwrap_or(0);
        let duplex = spawn_terminal_chat(state.clone(), record.clone(), pid);
        return Ok(OpenedSessionView { record, stream: SessionStream::Virtual(duplex) });
    }

    let sock_rel = StateDir::chat_socket_rel(&record.id);
    let stream = ipc::connect(state, &sock_rel)
        .await?
        .ok_or_else(|| MachineError::bad_gateway("The session's chat process is not reachable."))?;
    Ok(OpenedSessionView { record, stream: SessionStream::Ipc(stream) })
}
