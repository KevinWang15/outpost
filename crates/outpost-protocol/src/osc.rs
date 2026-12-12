//! Private OSC 7770 (`open-session` + SSH bridge), PUA SSH-bridge input scanner, and OSC 7502 inline images.

use crate::files::{ImageMediaType, MAX_IMAGE_BYTES};
use crate::harness::HarnessId;
use crate::history::HISTORY_TOOLS_JSON;
use crate::terminal::{ImagePasteDelivery, ImagePasteMode};
use crate::validate::{has_control_chars, is_hex_lower, is_uuid_ci, server_origin};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::OnceLock;

// ============================================================================================
// OSC 7770: Open Session Signal (`outpost new`, `outpost attach`)
// ============================================================================================

pub const OPEN_SESSION_OSC: u16 = 7770;
pub const OPEN_SESSION_PREFIX: &str = "outpost;open-session;";
pub const LOCAL_JOB_PREFIX: &str = "outpost;job;";
pub const MAX_OPEN_SESSION_OSC_BYTES: usize = 4096;
pub const MAX_LOCAL_JOB_OSC_BYTES: usize = 512;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenSessionRequest {
    pub v: u8,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<HarnessId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
}

/// Encode an OSC 7770 open-session frame, wrapping in tmux or GNU Screen DCS passthrough if present.
pub fn encode_open_session_osc(
    mut req: OpenSessionRequest,
    in_tmux: bool,
    in_screen: bool,
) -> String {
    req.v = 1;
    if let Some(ref mut n) = req.name {
        *n = n.chars().take(80).collect();
    }
    if let Some(ref mut h) = req.hostname {
        *h = h.chars().take(128).collect();
    }
    let json = serde_json::to_string(&req).expect("OpenSessionRequest serializes");
    let encoded = URL_SAFE_NO_PAD.encode(json.as_bytes());
    let osc = format!("\x1b]{OPEN_SESSION_OSC};{OPEN_SESSION_PREFIX}{encoded}\x07");
    if in_tmux {
        format!("\x1bPtmux;{}\x1b\\", osc.replace('\x1b', "\x1b\x1b"))
    } else if in_screen {
        format!("\x1bP{osc}\x1b\\")
    } else {
        osc
    }
}

fn clean_opt_text(value: Option<String>, max_chars: usize) -> Option<String> {
    let s = value?;
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.chars().count() > max_chars || has_control_chars(trimmed) {
        return None;
    }
    Some(trimmed.to_string())
}

pub fn parse_open_session_osc_data(data: &str) -> Option<OpenSessionRequest> {
    if data.len() > MAX_OPEN_SESSION_OSC_BYTES {
        return None;
    }
    let encoded = data.strip_prefix(OPEN_SESSION_PREFIX)?;
    let bytes = URL_SAFE_NO_PAD.decode(encoded.as_bytes()).ok()?;
    let req: OpenSessionRequest = serde_json::from_slice(&bytes).ok()?;
    if req.v != 1 || !is_uuid_ci(&req.session_id) {
        return None;
    }
    let origin = match req.origin {
        Some(ref raw) => Some(server_origin(raw).ok()?),
        None => None,
    };
    let target_id = match req.target_id {
        Some(ref t) => {
            if t.is_empty()
                || t.len() > 128
                || !t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return None;
            }
            Some(t.clone())
        }
        None => None,
    };
    Some(OpenSessionRequest {
        v: 1,
        session_id: req.session_id,
        name: clean_opt_text(req.name, 80),
        tool: req.tool,
        origin,
        target_id,
        hostname: clean_opt_text(req.hostname, 128),
    })
}

/// Parse a private OSC 7770 local job-title context frame (`outpost;job;<label>`).
/// Returns `Some(Some(label))` to push an active foreground job label (e.g. `ssh root@host`),
/// `Some(None)` to pop/clear it on exit, or `None` if the payload is not a local-job frame.
pub fn parse_local_job_osc_data(data: &str) -> Option<Option<String>> {
    if data.len() > MAX_LOCAL_JOB_OSC_BYTES {
        return None;
    }
    let raw = data.strip_prefix(LOCAL_JOB_PREFIX)?;
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(128)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        Some(None)
    } else {
        Some(Some(trimmed.to_owned()))
    }
}

// ============================================================================================
// Interactive SSH Bridge Protocol (OSC 7770 Remote->Desktop, PUA U+E077..U+E078 Desktop->Remote)
// ============================================================================================

pub const SSH_BRIDGE_PREFIX: &str = "outpost;ssh;";
pub const SSH_BRIDGE_INPUT_START: &str = "\u{E077}";
pub const SSH_BRIDGE_INPUT_END: &str = "\u{E078}";
pub const SSH_IMAGE_CHUNK_BYTES: usize = 16 * 1024;
pub const MAX_SSH_BRIDGE_PAYLOAD_BYTES: usize = 32 * 1024;
const MAX_SKIP_BYTES: usize = 128 * 1024;

/// MCP tool names permitted in standalone SSH mode (read-only cross-machine tools).
pub fn is_standalone_agent_tool(tool: &str) -> bool {
    static ALLOWED: OnceLock<HashSet<String>> = OnceLock::new();
    let set = ALLOWED.get_or_init(|| {
        let mut s = HashSet::new();
        if let Ok(defs) = serde_json::from_str::<Vec<serde_json::Value>>(HISTORY_TOOLS_JSON) {
            for def in defs {
                if let Some(name) = def.get("name").and_then(|v| v.as_str()) {
                    s.insert(name.to_string());
                }
            }
        }
        s.insert("list_machines".to_string());
        s.insert("list_sessions".to_string());
        s
    });
    set.contains(tool)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum SshRemoteMessage {
    #[serde(rename = "ready")]
    Ready { v: u8, session: String, tool: HarnessId, clipboard: bool },
    #[serde(rename = "bye")]
    Bye { v: u8, session: String },
    #[serde(rename = "shell")]
    Shell { v: u8 },
    #[serde(rename = "img.ack", rename_all = "camelCase")]
    ImgAck {
        v: u8,
        id: String,
        next: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        chunk_size: Option<usize>,
    },
    #[serde(rename = "img.done")]
    ImgDone {
        v: u8,
        id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delivery: Option<ImagePasteDelivery>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum SshDesktopMessage {
    #[serde(rename = "img.begin")]
    ImgBegin {
        v: u8,
        session: String,
        id: String,
        mime: ImageMediaType,
        size: usize,
        mode: ImagePasteMode,
    },
    #[serde(rename = "img.data")]
    ImgData { v: u8, id: String, offset: usize, data: String },
    #[serde(rename = "img.cancel")]
    ImgCancel { v: u8, id: String },
}

pub fn encode_ssh_bridge_osc(msg: &SshRemoteMessage, use_st: bool) -> String {
    let json = serde_json::to_string(msg).expect("SshRemoteMessage serializes");
    let encoded = URL_SAFE_NO_PAD.encode(json.as_bytes());
    let end = if use_st { "\x1b\\" } else { "\x07" };
    format!("\x1b]{OPEN_SESSION_OSC};{SSH_BRIDGE_PREFIX}{encoded}{end}")
}

pub fn encode_ssh_bridge_input(msg: &SshDesktopMessage) -> String {
    let json = serde_json::to_string(msg).expect("SshDesktopMessage serializes");
    let encoded = URL_SAFE_NO_PAD.encode(json.as_bytes());
    format!("{SSH_BRIDGE_INPUT_START}{SSH_BRIDGE_PREFIX}{encoded}{SSH_BRIDGE_INPUT_END}")
}

fn valid_ssh_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn parse_ssh_remote_payload(data: &str) -> Option<SshRemoteMessage> {
    if data.len() > MAX_SSH_BRIDGE_PAYLOAD_BYTES {
        return None;
    }
    let encoded = data.strip_prefix(SSH_BRIDGE_PREFIX)?.trim_end_matches('=');
    if encoded.is_empty() {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(encoded.as_bytes()).ok()?;
    let msg: SshRemoteMessage = serde_json::from_slice(&bytes).ok()?;
    match &msg {
        SshRemoteMessage::Ready { v, session, .. } => {
            if *v != 1 || !valid_ssh_id(session) {
                return None;
            }
        }
        SshRemoteMessage::Bye { v, session } => {
            if *v != 1 || !valid_ssh_id(session) {
                return None;
            }
        }
        SshRemoteMessage::Shell { v } => {
            if *v != 1 {
                return None;
            }
        }
        SshRemoteMessage::ImgAck { v, id, next, chunk_size } => {
            if *v != 1 || !valid_ssh_id(id) || *next > MAX_IMAGE_BYTES {
                return None;
            }
            if let Some(sz) = chunk_size
                && !(512..=SSH_IMAGE_CHUNK_BYTES).contains(sz)
            {
                return None;
            }
        }
        SshRemoteMessage::ImgDone { v, id, ok, delivery, message } => {
            if *v != 1 || !valid_ssh_id(id) {
                return None;
            }
            if *ok && delivery.is_none() {
                return None;
            }
            if let Some(m) = message
                && m.len() > 512
            {
                return None;
            }
        }
    }
    Some(msg)
}

pub fn parse_ssh_desktop_payload(data: &str) -> Option<SshDesktopMessage> {
    if data.len() > MAX_SSH_BRIDGE_PAYLOAD_BYTES {
        return None;
    }
    let encoded = data.strip_prefix(SSH_BRIDGE_PREFIX)?;
    let bytes = URL_SAFE_NO_PAD.decode(encoded.as_bytes()).ok()?;
    let msg: SshDesktopMessage = serde_json::from_slice(&bytes).ok()?;
    match &msg {
        SshDesktopMessage::ImgBegin { v, session, id, size, .. } => {
            if *v != 1 || !valid_ssh_id(session) || !valid_ssh_id(id) || *size == 0 || *size > MAX_IMAGE_BYTES {
                return None;
            }
        }
        SshDesktopMessage::ImgData { v, id, offset, data } => {
            let max_b64 = SSH_IMAGE_CHUNK_BYTES.div_ceil(3) * 4 + 4;
            if *v != 1 || !valid_ssh_id(id) || *offset > MAX_IMAGE_BYTES || data.is_empty() || data.len() > max_b64 {
                return None;
            }
        }
        SshDesktopMessage::ImgCancel { v, id } => {
            if *v != 1 || !valid_ssh_id(id) {
                return None;
            }
        }
    }
    Some(msg)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InputState {
    Ground,
    Header,
    Payload,
    End,
}

/// Zero-latency byte-stream splitter for Desktop -> Remote PUA-framed SSH bridge messages.
#[derive(Debug)]
pub struct SshBridgeInputScanner {
    state: InputState,
    header_idx: usize,
    end_idx: usize,
    pending: Vec<u8>,
    payload: Vec<u8>,
    oversized: bool,
    skipped: usize,
}

impl Default for SshBridgeInputScanner {
    fn default() -> Self {
        Self {
            state: InputState::Ground,
            header_idx: 0,
            end_idx: 0,
            pending: Vec::new(),
            payload: Vec::new(),
            oversized: false,
            skipped: 0,
        }
    }
}

impl SshBridgeInputScanner {
    // UTF-8 encoding of `\u{E077}outpost;ssh;` and `\u{E078}`.
    const HEADER: &'static [u8] = "\u{E077}outpost;ssh;".as_bytes();
    const END: &'static [u8] = "\u{E078}".as_bytes();

    fn clear_payload(&mut self) {
        self.payload.clear();
        self.oversized = false;
        self.skipped = 0;
    }

    fn finish_payload(&mut self, messages: &mut Vec<SshDesktopMessage>) {
        if !self.oversized
            && let Ok(text) = std::str::from_utf8(&self.payload)
        {
            let full = format!("{SSH_BRIDGE_PREFIX}{text}");
            if let Some(msg) = parse_ssh_desktop_payload(&full) {
                messages.push(msg);
            }
        }
        self.clear_payload();
    }

    pub fn scan(&mut self, bytes: &[u8]) -> (Vec<u8>, Vec<SshDesktopMessage>) {
        if self.state == InputState::Ground && !bytes.contains(&Self::HEADER[0]) {
            return (bytes.to_vec(), Vec::new());
        }
        let mut out = Vec::with_capacity(bytes.len());
        let mut messages = Vec::new();
        for &b in bytes {
            match self.state {
                InputState::Ground => {
                    if b == Self::HEADER[0] {
                        self.pending.clear();
                        self.pending.push(b);
                        self.header_idx = 1;
                        self.state = InputState::Header;
                    } else {
                        out.push(b);
                    }
                }
                InputState::Header => {
                    if b == Self::HEADER[self.header_idx] {
                        self.pending.push(b);
                        self.header_idx += 1;
                        if self.header_idx == Self::HEADER.len() {
                            self.pending.clear();
                            self.clear_payload();
                            self.state = InputState::Payload;
                        }
                    } else if b == Self::HEADER[0] {
                        out.extend_from_slice(&self.pending);
                        self.pending.clear();
                        self.pending.push(b);
                        self.header_idx = 1;
                    } else {
                        out.extend_from_slice(&self.pending);
                        out.push(b);
                        self.pending.clear();
                        self.state = InputState::Ground;
                    }
                }
                InputState::Payload => {
                    if b == Self::END[0] {
                        self.end_idx = 1;
                        self.state = InputState::End;
                    } else if matches!(b, 0x1b | 0x03 | 0x04) {
                        self.clear_payload();
                        out.push(b);
                        self.state = InputState::Ground;
                    } else if !self.oversized && self.payload.len() < MAX_SSH_BRIDGE_PAYLOAD_BYTES {
                        self.payload.push(b);
                    } else {
                        self.oversized = true;
                        self.skipped += 1;
                        if self.skipped >= MAX_SKIP_BYTES {
                            self.clear_payload();
                            self.state = InputState::Ground;
                        }
                    }
                }
                InputState::End => {
                    if b == Self::END[self.end_idx] {
                        self.end_idx += 1;
                        if self.end_idx == Self::END.len() {
                            self.finish_payload(&mut messages);
                            self.state = InputState::Ground;
                        }
                    } else if self.end_idx == 2 && b == Self::HEADER[2] {
                        self.clear_payload();
                        self.pending.clear();
                        self.pending.extend_from_slice(&Self::HEADER[..3]);
                        self.header_idx = 3;
                        self.state = InputState::Header;
                    } else {
                        self.clear_payload();
                        self.state = InputState::Ground;
                    }
                }
            }
        }
        (out, messages)
    }
}

// ============================================================================================
// OSC 7502: Inline Image Placements & Tile URIs
// ============================================================================================

pub const INLINE_IMAGE_OSC: u16 = 7502;
pub const INLINE_IMAGE_TILE_PREFIX: &str = "outpost-image:";
pub const MAX_INLINE_IMAGE_COLS: u16 = 400;
pub const MAX_INLINE_IMAGE_ROWS: u16 = 200;

/// Optional vertical source-pixel crop slice (`y` offset and `h` height in source pixels),
/// matching Kitty graphics `y=` / `h=` vertical clipping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InlineImageCrop {
    pub y: u32,
    pub h: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineImagePlacement {
    pub id: String,
    pub cols: u16,
    pub rows: u16,
    pub fixed: bool,
    pub crop: Option<InlineImageCrop>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineImageRemove {
    /// Remove visible fixed placements overlapping the active screen (`a=d,d=a` / `d=A`).
    Visible,
    /// Remove fixed placements matching one image ID across screen and scrollback (`a=d,d=i`/`I`).
    Id(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineImageCommand {
    Place(InlineImagePlacement),
    Remove(InlineImageRemove),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineImageTile {
    pub id: String,
    pub row: u16,
    pub left: u16,
    pub cols: u16,
    pub rows: u16,
    pub fixed: bool,
    pub crop: Option<InlineImageCrop>,
}

pub fn placement_sequence(p: &InlineImagePlacement) -> String {
    match (p.fixed, p.crop) {
        (true, Some(crop)) => format!(
            "\x1b]{INLINE_IMAGE_OSC};{};{};{};fixed;y={};h={}\x07",
            p.id, p.cols, p.rows, crop.y, crop.h
        ),
        (true, None) => {
            format!("\x1b]{INLINE_IMAGE_OSC};{};{};{};fixed\x07", p.id, p.cols, p.rows)
        }
        (false, _) => format!("\x1b]{INLINE_IMAGE_OSC};{};{};{}\x07", p.id, p.cols, p.rows),
    }
}

pub fn remove_image_sequence(remove: &InlineImageRemove) -> String {
    match remove {
        InlineImageRemove::Visible => format!("\x1b]{INLINE_IMAGE_OSC};remove\x07"),
        InlineImageRemove::Id(id) => format!("\x1b]{INLINE_IMAGE_OSC};remove;{id}\x07"),
    }
}

fn parse_crop(y_str: &str, h_str: &str) -> Option<InlineImageCrop> {
    let y: u32 = y_str.parse().ok()?;
    let h: u32 = h_str.parse().ok()?;
    (h > 0 && y.checked_add(h).is_some()).then_some(InlineImageCrop { y, h })
}

pub fn parse_inline_image_command(data: &str) -> Option<InlineImageCommand> {
    let parts: Vec<&str> = data.split(';').collect();
    if parts.first() == Some(&"remove") {
        return match parts.as_slice() {
            ["remove"] => Some(InlineImageCommand::Remove(InlineImageRemove::Visible)),
            ["remove", id] if is_hex_lower(id, 32) => {
                Some(InlineImageCommand::Remove(InlineImageRemove::Id((*id).to_string())))
            }
            _ => None,
        };
    }
    let (id, cols_s, rows_s, fixed, crop) = match parts.as_slice() {
        [id, c, r] => (*id, *c, *r, false, None),
        [id, c, r, "fixed"] => (*id, *c, *r, true, None),
        [id, c, r, "fixed", y_part, h_part] => {
            let y_s = y_part.strip_prefix("y=")?;
            let h_s = h_part.strip_prefix("h=")?;
            (*id, *c, *r, true, Some(parse_crop(y_s, h_s)?))
        }
        _ => return None,
    };
    if !is_hex_lower(id, 32) {
        return None;
    }
    let cols: u16 = cols_s.parse().ok()?;
    let rows: u16 = rows_s.parse().ok()?;
    if cols == 0 || rows == 0 || cols > MAX_INLINE_IMAGE_COLS || rows > MAX_INLINE_IMAGE_ROWS {
        return None;
    }
    Some(InlineImageCommand::Place(InlineImagePlacement {
        id: id.to_string(),
        cols,
        rows,
        fixed,
        crop,
    }))
}

pub fn tile_uri(tile: &InlineImageTile) -> String {
    match (tile.fixed, tile.crop) {
        (true, Some(crop)) => format!(
            "{INLINE_IMAGE_TILE_PREFIX}{}/{}/{}/{}/{}/fixed/{}/{}",
            tile.id, tile.row, tile.left, tile.cols, tile.rows, crop.y, crop.h
        ),
        (true, None) => format!(
            "{INLINE_IMAGE_TILE_PREFIX}{}/{}/{}/{}/{}/fixed",
            tile.id, tile.row, tile.left, tile.cols, tile.rows
        ),
        (false, _) => format!(
            "{INLINE_IMAGE_TILE_PREFIX}{}/{}/{}/{}/{}",
            tile.id, tile.row, tile.left, tile.cols, tile.rows
        ),
    }
}

pub fn parse_tile_uri(uri: &str) -> Option<InlineImageTile> {
    let rest = uri.strip_prefix(INLINE_IMAGE_TILE_PREFIX)?;
    let parts: Vec<&str> = rest.split('/').collect();
    let (id, row_s, left_s, cols_s, rows_s, fixed, crop) = match parts.as_slice() {
        [id, row, left, cols, rows] => (*id, *row, *left, *cols, *rows, false, None),
        [id, row, left, cols, rows, "fixed"] => (*id, *row, *left, *cols, *rows, true, None),
        [id, row, left, cols, rows, "fixed", y_s, h_s] => {
            (*id, *row, *left, *cols, *rows, true, Some(parse_crop(y_s, h_s)?))
        }
        _ => return None,
    };
    if !is_hex_lower(id, 32) {
        return None;
    }
    let row: u16 = row_s.parse().ok()?;
    let left: u16 = left_s.parse().ok()?;
    let cols: u16 = cols_s.parse().ok()?;
    let rows: u16 = rows_s.parse().ok()?;
    if cols == 0
        || rows == 0
        || cols > MAX_INLINE_IMAGE_COLS
        || rows > MAX_INLINE_IMAGE_ROWS
        || row >= rows
    {
        return None;
    }
    Some(InlineImageTile { id: id.to_string(), row, left, cols, rows, fixed, crop })
}

/// Fit an image of pixel size `(img_w, img_h)` into cell box `(box_w, box_h)` preserving aspect ratio.
pub fn fit_image(img_w: f64, img_h: f64, box_w: f64, box_h: f64) -> (f64, f64) {
    if img_w <= 0.0 || img_h <= 0.0 || box_w <= 0.0 || box_h <= 0.0 {
        return (0.0, 0.0);
    }
    let scale = (box_w / img_w).min(box_h / img_h);
    (img_w * scale, img_h * scale)
}
