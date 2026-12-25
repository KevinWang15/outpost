//! Multiplexed node protocol between `outpost-server` and `outpost-terminal node`.

use crate::activity::ActivityState;
use crate::error::ErrorDetails;
use crate::files::SessionFile;
use crate::harness::DriverKind;
use crate::terminal::{Scrollback, TerminalAttachment};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MACHINE_PROTOCOL_VERSION: u32 = 2;
/// Magic banner written by `outpost-terminal node` before its first frame (skips login-shell noise).
pub const NODE_MAGIC: &[u8] = b"\0OUTPOST-NODE-1\0";
/// Per-stream sliding flow-control window (4 MiB).
pub const STREAM_WINDOW_BYTES: usize = 4 * 1024 * 1024;
/// Outbound data frame chunk size (64 KiB).
pub const STREAM_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OutboundEnrollmentReply {
    pub target_id: String,
    pub socket: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StreamKind {
    #[serde(rename = "terminal")]
    Terminal,
    #[serde(rename = "chat")]
    Chat,
    #[serde(rename = "file-read")]
    FileRead,
    #[serde(rename = "file-receive")]
    FileReceive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TerminalDeliveryState {
    Waiting,
    Typed,
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalDelivery {
    pub key: String,
    pub state: TerminalDeliveryState,
    pub reply: Option<String>,
    pub error: Option<String>,
    pub files: Vec<SessionFile>,
}

/// Reply to `sessions.deliver`: either an accepted terminal delivery receipt, or `UseChat`
/// when `start: true` finds the session already running in Chat or using a chat-only tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TerminalDeliverReply {
    Accepted(TerminalDelivery),
    UseChat {
        #[serde(rename = "useChat")]
        use_chat: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteError {
    pub message: String,
    pub status: u16,
    #[serde(flatten, default)]
    pub details: ErrorDetails,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum MachineMessage {
    /// node -> server, once, immediately after `NODE_MAGIC`.
    Hello { version: String, protocol: u32, pid: u32 },
    /// Bidirectional RPC call (`server -> node` ops; `node -> server` op `"agent"`).
    Call { id: String, op: String, args: Value },
    /// RPC reply (`ok: true` carries `data`, `ok: false` carries `error`).
    Result {
        id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<RemoteError>,
    },
    /// server -> node: open a multiplexed byte stream.
    Open { stream: u32, kind: StreamKind, args: Value },
    /// node -> server: stream accepted.
    Opened { stream: u32, data: Value },
    /// Either side closes a stream (optional error or final receiver answer).
    Close {
        stream: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<RemoteError>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
    },
    /// Receiver grants additional flow-control bytes for `stream`.
    Credit { stream: u32, bytes: u32 },
    /// node -> server: wake up server to fetch newly appended machine events.
    Events,
}

/// Lifecycle/activity event stored in `machine.sqlite:machine_events` (monotonic integer `seq` cursor).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum MachineEvent {
    Activity {
        at: String,
        session: String,
        state: ActivityState,
        previous: Option<ActivityState>,
        #[serde(rename = "blockedKind", skip_serializing_if = "Option::is_none")]
        blocked_kind: Option<crate::activity::BlockedKind>,
        detail: Option<String>,
    },
    Started {
        at: String,
        session: String,
        driver: DriverKind,
    },
    Conversation {
        at: String,
        session: String,
        driver: DriverKind,
        conversation: String,
        previous: Option<String>,
    },
    Exited {
        at: String,
        session: String,
        driver: DriverKind,
        code: Option<i32>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineEvents {
    pub events: Vec<MachineEvent>,
    /// Monotonic integer sequence cursor (replaces old `inode:offset` NDJSON string cursors).
    pub cursor: i64,
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentCall {
    pub session: Option<String>,
    pub tool: String,
    pub arguments: Value,
}

/// A windowed viewer can replace its display with another checkpoint while
/// attached. Only a direct, adaptive viewer may skip intermediate output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TerminalWindow {
    Lossless,
    Adaptive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TerminalStreamArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<TerminalWindow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scrollback: Option<Scrollback>,
    pub session: String,
    pub attachment: TerminalAttachment,
    pub start: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatStreamArgs {
    pub session: String,
    pub start: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileReadArgs {
    pub session: String,
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<FileRange>,
}

/// A single byte range, resolved by the machine that owns the snapshot.
/// The end is exclusive. An empty selection is unsatisfiable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FileRange {
    From { start: u64, end: Option<u64> },
    Suffix(u64),
}

impl FileRange {
    pub fn resolve(self, size: u64) -> std::ops::Range<u64> {
        match self {
            Self::From { start, end } => {
                let end = end.unwrap_or(size).min(size);
                start.min(end)..end
            }
            Self::Suffix(n) => size.saturating_sub(n)..size,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FileReadReply {
    Partial { file: SessionFile, range: std::ops::Range<u64> },
    Full(SessionFile),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileReceiveArgs {
    pub session: String,
    pub name: String,
    pub size: u64,
    #[serde(default)]
    pub terminal: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TerminalUpload {
    pub file: SessionFile,
    pub path: String,
}
