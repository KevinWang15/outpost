//! Terminal WebSocket v2 and Checkpoint v1.
//! Binary frames carry PTY bytes. Text frames carry client and server messages.

use crate::activity::SessionActivity;
use crate::files::{
    image_problem, is_session_file_id, is_valid_session_file_name, SessionFile, MAX_IMAGE_BYTES,
    MAX_SAFE_FILE_SIZE, MAX_UPLOAD_BYTES, TERMINAL_FILE_CHUNK,
};
use crate::harness::HarnessId;
use crate::validate::{is_hex_lower, is_key_id};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const TERMINAL_PROTOCOL_VERSION: u32 = 2;

/// Grid ownership is independent of input. Both modes can type and receive output.
/// Only a control attachment supplies dimensions or participates in focus handoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
pub enum TerminalAttachment {
    Control { cols: u16, rows: u16 },
    Follow,
}

impl TerminalAttachment {
    pub fn is_valid(self) -> bool {
        match self {
            Self::Control { cols, rows } => valid_terminal_size(cols, rows),
            Self::Follow => true,
        }
    }

    /// Used only to create a PTY or a private virtual grid.
    pub fn initial_size(self) -> (u16, u16) {
        match self {
            Self::Control { cols, rows } => (cols, rows),
            Self::Follow => COMPACT_TERMINAL_SIZE,
        }
    }
}

/// Initial grid for a follower without measured dimensions or a private chat bridge.
pub const COMPACT_TERMINAL_SIZE: (u16, u16) = (42, 24);

pub const CHECKPOINT_VERSION: u8 = 1;
pub const MAX_CHECKPOINT_CHUNK_BYTES: usize = 64 * 1024;
pub const DEFAULT_SCROLLBACK: u32 = 10_000;
pub const MAX_SCROLLBACK_LINES: u32 = 1_000_000;
pub const MAX_TERMINAL_COLS: u16 = 400;
pub const MAX_TERMINAL_ROWS: u16 = 200;
pub const MAX_INPUT_MESSAGE_BYTES: usize = 64 * 1024;
pub const MAX_INPUT_QUEUE_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_PENDING_DELIVERIES: usize = 100;
/// Outstanding output at which the broker pauses and the machine requests a drain.
pub const OUTPUT_WINDOW_BYTES: usize = 256 * 1024;

pub const ATTACH_TIMEOUT_MS: u64 = 60_000;
pub const CLIENT_ATTACH_TIMEOUT_MS: u64 = 75_000;
pub const HEARTBEAT_MS: u64 = 15_000;
pub const PROBE_TIMEOUT_MS: u64 = 30_000;
pub const WAKE_PROBE_MS: u64 = 5_000;
pub const RETRY_MAX_MS: u64 = 30_000;
pub const STABLE_MS: u64 = 30_000;
pub const OUTPUT_STALL_MS: u64 = 60_000;

/// Encode a native editor's text for the current PTY mode. Strip embedded
/// escape sequences' introducers before adding our own paste delimiters.
pub fn paste_input(text: &str, bracketed: bool) -> String {
    let text = text.replace('\x1b', "").replace("\r\n", "\r").replace('\n', "\r");
    if bracketed { format!("\x1b[200~{text}\x1b[201~") } else { text }
}

pub fn valid_terminal_size(cols: u16, rows: u16) -> bool {
    (2..=MAX_TERMINAL_COLS).contains(&cols) && (2..=MAX_TERMINAL_ROWS).contains(&rows)
}

/// Requested normal-buffer scrollback retention: numeric line count (`0..=1_000_000`) or `"unlimited"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scrollback {
    Lines(u32),
    Unlimited,
}

impl Scrollback {
    pub fn is_valid(self) -> bool {
        match self {
            Self::Lines(n) => n <= MAX_SCROLLBACK_LINES,
            Self::Unlimited => true,
        }
    }
}

impl Serialize for Scrollback {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Lines(n) => serializer.serialize_u32(*n),
            Self::Unlimited => serializer.serialize_str("unlimited"),
        }
    }
}

impl<'de> Deserialize<'de> for Scrollback {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = Scrollback;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an integer 0..=1000000 or \"unlimited\"")
            }
            fn visit_u64<E: serde::de::Error>(self, v: u64) -> Result<Self::Value, E> {
                if v <= MAX_SCROLLBACK_LINES as u64 {
                    Ok(Scrollback::Lines(v as u32))
                } else {
                    Err(E::custom("scrollback exceeds maximum"))
                }
            }
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                if v == "unlimited" {
                    Ok(Scrollback::Unlimited)
                } else {
                    Err(E::custom("expected \"unlimited\""))
                }
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

#[cfg(feature = "ts-export")]
impl ts_rs::TS for Scrollback {
    type WithoutGenerics = Self;
    type OptionInnerType = Self;
    fn name(_: &ts_rs::Config) -> String {
        "Scrollback".to_string()
    }
    fn inline(_: &ts_rs::Config) -> String {
        "number | \"unlimited\"".to_string()
    }
    fn decl(_: &ts_rs::Config) -> String {
        "type Scrollback = number | \"unlimited\";".to_string()
    }
    fn output_path() -> Option<std::path::PathBuf> {
        Some(std::path::PathBuf::from("Scrollback.ts"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum ImagePasteMode {
    Attachment,
    Path,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum ImagePasteDelivery {
    Clipboard,
    Inline,
    Path,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum CloseReason {
    Ended,
    Expired,
    Outdated,
    Unavailable,
    Error,
}

/// Clean engine-neutral Checkpoint v1 streamed from `outpost-vt` to both Desktop (`alacritty_terminal`)
/// and Web (`xterm.js`) without xterm 6.0 packed-cell bitfields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(tag = "phase", rename_all = "lowercase")]
pub enum Checkpoint {
    /// Begins a restore, resetting the viewer to `cols × rows` and applying initial palette/modes.
    #[serde(rename_all = "camelCase")]
    Begin {
        version: u8,
        cols: u16,
        rows: u16,
        alt_screen: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        // Retained rows preceding this window. Omitted on a complete restore.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        earlier_rows: Option<u32>,
    },
    /// Chunk of sanitized VT redraw bytes (UTF-8 string; normal scrollback/screen, then alt screen if active).
    Data {
        buffer: CheckpointBuffer,
        data: String,
    },
    /// Finalizes cursor position, DEC private modes, scroll margins, tab stops, and cursor style.
    End {
        // Final VT control suffix restoring exact cursor, saved cursor, margins, modes, and tab stops.
        footer: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum CheckpointBuffer {
    Normal,
    Alternate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(tag = "type", deny_unknown_fields)]
pub enum ClientMessage {
    #[serde(rename = "file-read")]
    FileRead {
        id: String,
        file: String,
        #[cfg_attr(feature = "ts-export", ts(type = "number"))]
        offset: u64,
    },
    #[serde(rename = "image-read")]
    InlineImageRead {
        id: String,
        image: String,
        #[cfg_attr(feature = "ts-export", ts(type = "number"))]
        offset: u64,
    },
    #[serde(rename = "image-write")]
    ImageWrite { id: String, transfer: String, mime: String, size: usize, offset: usize, chunk: String },
    #[serde(rename = "image-paste")]
    ImagePaste { id: String, transfer: String, mode: ImagePasteMode },
    #[serde(rename = "file-write")]
    FileWrite {
        id: String,
        transfer: String,
        name: String,
        #[cfg_attr(feature = "ts-export", ts(type = "number"))]
        size: u64,
        #[cfg_attr(feature = "ts-export", ts(type = "number"))]
        offset: u64,
        chunk: String,
    },
    #[serde(rename = "file-commit")]
    FileCommit { id: String, transfer: String },
    #[serde(rename = "file-cancel")]
    FileCancel { id: String, transfer: String },
    #[serde(rename = "file-list")]
    FileList { id: String },
    #[serde(rename = "file-remove")]
    FileRemove { id: String, file: String },
    #[serde(rename = "ping")]
    Ping { id: String },
    #[serde(rename = "activate")]
    Activate { id: String, token: String },
    #[serde(rename = "acknowledge", rename_all = "camelCase")]
    Acknowledge { id: String, completion_id: String },
    #[serde(rename = "resize")]
    Resize { cols: u16, rows: u16 },
    #[serde(rename = "scrollback")]
    Scrollback { lines: Scrollback },
    // Expand the current checkpoint window without changing retention.
    #[serde(rename = "history")]
    History { lines: u32 },
    #[serde(rename = "focus")]
    Focus { active: bool },
    #[serde(rename = "ack")]
    Ack { bytes: u32 },
    #[serde(rename = "send")]
    Send { id: String, data: String },
    #[serde(rename = "paste")]
    Paste { id: String, data: String },
    #[serde(rename = "clear")]
    Clear { id: String },
    #[serde(rename = "draft")]
    Draft { active: bool },
    #[serde(rename = "deliver-now")]
    DeliverNow,
    #[serde(rename = "delivery-list")]
    DeliveryList { id: String },
    #[serde(rename = "delivery-delete")]
    DeliveryDelete { id: String, key: String },
}

impl ClientMessage {
    /// Strict boundary validation for transfer/control requests.
    pub fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::FileRead { id, file, offset } => {
                if !is_key_id(id)
                    || !is_session_file_id(file)
                    || *offset > MAX_SAFE_FILE_SIZE
                    || *offset % TERMINAL_FILE_CHUNK as u64 != 0
                {
                    return Err("Invalid file-read request.");
                }
            }
            Self::InlineImageRead { id, image, offset } => {
                if !is_key_id(id)
                    || !is_hex_lower(image, 32)
                    || *offset >= MAX_IMAGE_BYTES as u64
                    || *offset % TERMINAL_FILE_CHUNK as u64 != 0
                {
                    return Err("Invalid image-read request.");
                }
            }
            Self::ImageWrite { id, transfer, mime, size, offset, chunk } => {
                if !is_key_id(id) || !is_key_id(transfer) {
                    return Err("Invalid image-write identifiers.");
                }
                if let Some(problem) = image_problem(mime, *size) {
                    return Err(problem);
                }
                if *offset >= *size || *offset % TERMINAL_FILE_CHUNK != 0 {
                    return Err("Invalid image-write offset.");
                }
                let bytes = TERMINAL_FILE_CHUNK.min(*size - *offset);
                let expected_b64 = 4 * bytes.div_ceil(3);
                if chunk.len() != expected_b64 {
                    return Err("Invalid image-write chunk length.");
                }
            }
            Self::ImagePaste { id, transfer, .. } => {
                if !is_key_id(id) || !is_key_id(transfer) {
                    return Err("Invalid image-paste identifiers.");
                }
            }
            Self::FileWrite { id, transfer, name, size, offset, chunk } => {
                if !is_key_id(id) || !is_key_id(transfer) || !is_valid_session_file_name(name) {
                    return Err("Invalid file-write metadata.");
                }
                if *size > MAX_UPLOAD_BYTES || *offset % TERMINAL_FILE_CHUNK as u64 != 0 {
                    return Err("Invalid file-write bounds.");
                }
                let bytes = if *size == 0 {
                    if *offset != 0 {
                        return Err("Empty file upload must start at offset 0.");
                    }
                    0usize
                } else {
                    if *offset >= *size {
                        return Err("file-write offset exceeds size.");
                    }
                    (TERMINAL_FILE_CHUNK as u64).min(*size - *offset) as usize
                };
                let expected_b64 = 4 * bytes.div_ceil(3);
                if chunk.len() != expected_b64 {
                    return Err("Invalid file-write chunk length.");
                }
            }
            Self::FileCommit { id, transfer } | Self::FileCancel { id, transfer } => {
                if !is_key_id(id) || !is_key_id(transfer) {
                    return Err("Invalid file transfer identifiers.");
                }
            }
            Self::FileList { id }
            | Self::DeliveryList { id }
            | Self::Ping { id }
            | Self::Clear { id } => {
                if !is_key_id(id) {
                    return Err("Invalid request ID.");
                }
            }
            Self::DeliveryDelete { id, key } => {
                if !is_key_id(id) || !is_key_id(key) {
                    return Err("Invalid delivery-delete request.");
                }
            }
            Self::FileRemove { id, file } => {
                if !is_key_id(id) || !is_session_file_id(file) {
                    return Err("Invalid file-remove request.");
                }
            }
            Self::Acknowledge { id, completion_id } => {
                if !is_key_id(id) || !is_hex_lower(completion_id, 64) {
                    return Err("Invalid acknowledge request.");
                }
            }
            Self::Resize { cols, rows } => {
                if !valid_terminal_size(*cols, *rows) {
                    return Err("Invalid terminal size.");
                }
            }
            Self::History { lines } if *lines == 0 || *lines > MAX_SCROLLBACK_LINES => {
                return Err("Invalid history window.");
            }
            Self::History { .. } => {}
            Self::Scrollback { lines } => {
                if !lines.is_valid() {
                    return Err("Invalid scrollback line limit.");
                }
            }
            Self::Send { id, data } | Self::Paste { id, data } => {
                if !is_key_id(id) || data.len() > MAX_INPUT_MESSAGE_BYTES {
                    return Err("Terminal input exceeds maximum length.");
                }
            }
            Self::Activate { id, .. } => {
                if !is_key_id(id) {
                    return Err("Invalid activate request ID.");
                }
            }
            Self::Focus { .. } | Self::Ack { .. } | Self::Draft { .. } | Self::DeliverNow => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct TerminalSessionMeta {
    pub id: String,
    pub name: String,
    pub tool: HarnessId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct TerminalTargetMeta {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct SignalMessage {
    #[serde(rename = "type")]
    pub kind: String,
    pub payload: Value,
}

/// Why queued terminal deliveries are paused rather than typed in immediately.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum DeliveryWaitReason {
    /// Session delivery mode is set to Manual.
    Manual,
    /// Agent is busy (`working`/`waiting`/`error`) or another delivery is still running.
    Busy,
    /// A viewer has text open in the Compose draft box.
    Draft,
    /// Unsubmitted input or recent keystrokes detected in the terminal.
    Typing,
}

/// One queued message waiting to be typed into a terminal session, ordered most imminent first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct PendingDelivery {
    pub key: String,
    pub text: String,
    #[serde(default)]
    pub forced: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ServerMessage {
    Hello {
        resume: String,
        session: TerminalSessionMeta,
        target: TerminalTargetMeta,
    },
    Ready,
    Restore {
        checkpoint: Checkpoint,
    },
    Geometry {
        cols: u16,
        rows: u16,
    },
    Clear,
    Activity {
        activity: SessionActivity,
    },
    Deliveries {
        waiting: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<DeliveryWaitReason>,
    },
    Result {
        id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chunk: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[cfg_attr(feature = "ts-export", ts(type = "number | null"))]
        size: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mime: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        files: Option<Vec<SessionFile>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deliveries: Option<Vec<PendingDelivery>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delivery: Option<ImagePasteDelivery>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        file: Option<SessionFile>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Signal {
        signal: SignalMessage,
    },
    Closed {
        reason: CloseReason,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct TerminalTicket {
    pub id: String,
    pub token: String,
    pub expires_at: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_list_and_delete_messages_round_trip_and_validate() {
        let list: ClientMessage =
            serde_json::from_str(r#"{"type":"delivery-list","id":"req-1"}"#).unwrap();
        assert_eq!(list, ClientMessage::DeliveryList { id: "req-1".into() });
        assert!(list.validate().is_ok());

        let bad_list = ClientMessage::DeliveryList { id: "bad/id".into() };
        assert!(bad_list.validate().is_err());

        let del: ClientMessage =
            serde_json::from_str(r#"{"type":"delivery-delete","id":"req-2","key":"msg_1"}"#)
                .unwrap();
        assert_eq!(del, ClientMessage::DeliveryDelete { id: "req-2".into(), key: "msg_1".into() });
        assert!(del.validate().is_ok());

        let bad_del = ClientMessage::DeliveryDelete { id: "req-2".into(), key: "".into() };
        assert!(bad_del.validate().is_err());

        let result = ServerMessage::Result {
            id: "req-1".into(),
            ok: true,
            message: None,
            chunk: None,
            size: None,
            mime: None,
            files: None,
            deliveries: Some(vec![PendingDelivery {
                key: "msg_1".into(),
                text: "First pending prompt".into(),
                forced: true,
            }]),
            delivery: None,
            file: None,
            path: None,
        };
        let encoded = serde_json::to_string(&result).unwrap();
        let decoded: ServerMessage = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, result);
    }
}
