//! Interactive Terminal-protocol view onto an active ACP `chat-serve` session.
//!
//! Pure-Rust ANSI line editor + Checkpoint v1 empty-screen handshake (zero `@xterm/headless`).

use crate::error::MachineResult;
use crate::files::{list_files, read_file_chunk, remove_file, save_session_image, StoredFile};
use crate::inline_images::{TerminalImage, TerminalImages, TerminalUploads};
use crate::ipc::{self, FrameCodec};
use crate::state::StateDir;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use bytes::Bytes;
use futures_util::StreamExt;
use outpost_protocol::chat::{
    ChatEntry, ChatEntryBody, ChatHostMessage, CHAT_HOST_PROTOCOL_VERSION, CHAT_MAX_FILES,
    CHAT_MAX_IMAGE_BYTES,
};
use outpost_protocol::files::{is_session_file_id, SessionFileSource};
use outpost_protocol::frame::{Frame, FrameKind};
use outpost_protocol::terminal::{
    valid_terminal_size, ImagePasteDelivery, ImagePasteMode, MAX_INPUT_MESSAGE_BYTES,
};
use outpost_protocol::validate::is_key_id;
use outpost_vt::headless::HeadlessTerm;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use tokio::io::{AsyncWriteExt, DuplexStream};
use tokio::sync::mpsc;
use tokio_util::codec::FramedRead;
use uuid::Uuid;

const MAX_DRAFT_LEN: usize = 128 * 1024;
const MAX_HISTORY: usize = 80;
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

fn printable(text: &str) -> String {
    text.chars()
        .filter(|&c| c == '\n' || c == '\t' || (c >= ' ' && !('\x7f'..='\u{9f}').contains(&c)))
        .collect()
}

fn content_text(block: &Value) -> String {
    match block.get("type").and_then(Value::as_str) {
        Some("text") => block
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        Some("resource_link") => block
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("file")
            .to_owned(),
        Some(other) => format!("[{other}]"),
        None => String::new(),
    }
}

/// Minimal pure-Rust ANSI line editor with UTF-8 cursor, history, and bracketed paste.
struct LineEditor {
    prompt: String,
    line: String,
    /// Cursor position in Unicode scalar indices (`0..=chars`).
    cursor: usize,
    history: VecDeque<String>,
    history_pos: Option<usize>,
    esc_buf: Vec<u8>,
    in_esc: bool,
    partial: Vec<u8>,
    paste_buf: Option<Vec<u8>>,
}

enum EditorAction {
    Submit(String),
    SigInt,
    BackspaceOnEmpty,
}

impl LineEditor {
    fn new() -> Self {
        Self {
            prompt: "> ".into(),
            line: String::new(),
            cursor: 0,
            history: VecDeque::new(),
            history_pos: None,
            esc_buf: Vec::new(),
            in_esc: false,
            partial: Vec::new(),
            paste_buf: None,
        }
    }

    fn set_prompt(&mut self, prompt: String) {
        self.prompt = prompt;
    }

    fn char_len(&self) -> usize {
        self.line.chars().count()
    }

    fn byte_index(&self, char_idx: usize) -> usize {
        self.line
            .char_indices()
            .nth(char_idx)
            .map(|(i, _)| i)
            .unwrap_or(self.line.len())
    }

    fn render_prompt(&self) -> String {
        let mut out = format!("\r\x1b[2K{}{}", self.prompt, self.line);
        let tail = self.char_len().saturating_sub(self.cursor);
        if tail > 0 {
            out.push_str(&format!("\x1b[{tail}D"));
        }
        out
    }

    fn insert_paste(&mut self, text: &str) -> Result<String, &'static str> {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let draft = printable(&normalized).replace('\n', "\u{2028}");
        if self.line.len() + draft.len() > MAX_DRAFT_LEN {
            return Err("Terminal input is too long.");
        }
        let byte_pos = self.byte_index(self.cursor);
        self.line.insert_str(byte_pos, &draft);
        self.cursor += draft.chars().count();
        Ok(self.render_prompt())
    }

    fn clear_line(&mut self) -> String {
        self.line.clear();
        self.cursor = 0;
        self.history_pos = None;
        self.render_prompt()
    }

    fn feed(&mut self, input: &[u8]) -> Result<(String, Vec<EditorAction>), &'static str> {
        let mut bytes = if self.partial.is_empty() {
            input.to_vec()
        } else {
            let mut combined = std::mem::take(&mut self.partial);
            combined.extend_from_slice(input);
            combined
        };
        let mut display = String::new();
        let mut actions = Vec::new();

        while !bytes.is_empty() {
            let marker = if self.paste_buf.is_some() { PASTE_END } else { PASTE_START };
            let idx = bytes.windows(marker.len()).position(|w| w == marker);
            let mut take_len = idx.unwrap_or(bytes.len());
            if idx.is_none() {
                for n in (1..marker.len().min(take_len + 1)).rev() {
                    if bytes[take_len - n..take_len] == marker[..n] {
                        self.partial = bytes[take_len - n..take_len].to_vec();
                        take_len -= n;
                        break;
                    }
                }
            }
            let part = &bytes[..take_len];
            if let Some(ref mut pbuf) = self.paste_buf {
                if pbuf.len() + part.len() > MAX_DRAFT_LEN {
                    return Err("Terminal paste is too long.");
                }
                pbuf.extend_from_slice(part);
            } else if !part.is_empty() {
                self.process_keys(part, &mut display, &mut actions)?;
            }
            let Some(found) = idx else { break };
            if let Some(pasted) = self.paste_buf.take() {
                let s = String::from_utf8_lossy(&pasted);
                display.push_str(&self.insert_paste(&s)?);
            } else {
                self.paste_buf = Some(Vec::new());
            }
            bytes = bytes[found + marker.len()..].to_vec();
        }
        Ok((display, actions))
    }

    fn process_keys(
        &mut self,
        part: &[u8],
        display: &mut String,
        actions: &mut Vec<EditorAction>,
    ) -> Result<(), &'static str> {
        let text = String::from_utf8_lossy(part);
        for ch in text.chars() {
            if self.in_esc {
                self.esc_buf.push(ch as u8);
                if self.esc_buf.len() == 1 && ch == '[' {
                    continue;
                }
                if self.esc_buf.len() >= 2 {
                    let seq = std::mem::take(&mut self.esc_buf);
                    self.in_esc = false;
                    match seq.as_slice() {
                        b"[D" if self.cursor > 0 => {
                            self.cursor -= 1;
                            display.push_str(&self.render_prompt());
                        }
                        b"[C" if self.cursor < self.char_len() => {
                            self.cursor += 1;
                            display.push_str(&self.render_prompt());
                        }
                        b"[H" => {
                            self.cursor = 0;
                            display.push_str(&self.render_prompt());
                        }
                        b"[F" => {
                            self.cursor = self.char_len();
                            display.push_str(&self.render_prompt());
                        }
                        b"[A" if !self.history.is_empty() => {
                            let next = match self.history_pos {
                                None => self.history.len() - 1,
                                Some(p) => p.saturating_sub(1),
                            };
                            self.history_pos = Some(next);
                            self.line = self.history[next].clone();
                            self.cursor = self.char_len();
                            display.push_str(&self.render_prompt());
                        }
                        b"[B" => {
                            if let Some(p) = self.history_pos {
                                if p + 1 < self.history.len() {
                                    self.history_pos = Some(p + 1);
                                    self.line = self.history[p + 1].clone();
                                } else {
                                    self.history_pos = None;
                                    self.line.clear();
                                }
                                self.cursor = self.char_len();
                                display.push_str(&self.render_prompt());
                            }
                        }
                        _ => {}
                    }
                } else {
                    self.esc_buf.clear();
                    self.in_esc = false;
                }
                continue;
            }
            match ch {
                '\x1b' => {
                    self.in_esc = true;
                    self.esc_buf.clear();
                }
                '\r' | '\n' => {
                    display.push_str("\r\n");
                    let submitted = std::mem::take(&mut self.line);
                    self.cursor = 0;
                    self.history_pos = None;
                    if !submitted.trim().is_empty() {
                        self.history.push_back(submitted.clone());
                        if self.history.len() > MAX_HISTORY {
                            self.history.pop_front();
                        }
                    }
                    actions.push(EditorAction::Submit(submitted));
                }
                '\x03' => {
                    actions.push(EditorAction::SigInt);
                }
                '\x15' => {
                    display.push_str(&self.clear_line());
                }
                '\x01' => {
                    self.cursor = 0;
                    display.push_str(&self.render_prompt());
                }
                '\x05' => {
                    self.cursor = self.char_len();
                    display.push_str(&self.render_prompt());
                }
                '\x7f' | '\x08' => {
                    if self.line.is_empty() {
                        actions.push(EditorAction::BackspaceOnEmpty);
                    } else if self.cursor > 0 {
                        let start = self.byte_index(self.cursor - 1);
                        let end = self.byte_index(self.cursor);
                        self.line.replace_range(start..end, "");
                        self.cursor -= 1;
                        display.push_str(&self.render_prompt());
                    }
                }
                c if c >= ' ' || c == '\t' => {
                    if self.line.len() + c.len_utf8() > MAX_DRAFT_LEN {
                        return Err("Terminal input is too long.");
                    }
                    let pos = self.byte_index(self.cursor);
                    self.line.insert(pos, c);
                    self.cursor += 1;
                    display.push_str(&self.render_prompt());
                }
                _ => {}
            }
        }
        Ok(())
    }
}

struct PendingApproval {
    id: String,
    title: String,
    options: Vec<(String, String)>,
}

/// Spawn a `ChatTerminal` virtual stream bridging a Terminal client onto `chats/<session>.sock`.
pub async fn spawn_chat_terminal(
    state: StateDir,
    session_id: String,
    cols: u16,
    rows: u16,
) -> MachineResult<DuplexStream> {
    let sock_rel = StateDir::chat_socket_rel(&session_id);
    let host_stream = ipc::connect(&state, &sock_rel)
        .await?
        .ok_or_else(|| {
            crate::error::MachineError::bad_gateway("The session's chat process is not reachable.")
        })?;

    let (client_io, server_io) = tokio::io::duplex(256 * 1024);

    tokio::spawn(async move {
        let _ = run_chat_terminal(state, session_id, cols, rows, host_stream, server_io).await;
    });

    Ok(client_io)
}

async fn run_chat_terminal(
    state: StateDir,
    session_id: String,
    mut cols: u16,
    mut rows: u16,
    host_stream: crate::ipc::IpcStream,
    viewer_io: DuplexStream,
) -> MachineResult<()> {
    let (host_rd, mut host_wr) = tokio::io::split(host_stream);
    let (viewer_rd, mut viewer_wr) = tokio::io::split(viewer_io);

    let (host_tx, mut host_rx) = mpsc::unbounded_channel::<Bytes>();
    let (viewer_tx, mut viewer_rx) = mpsc::unbounded_channel::<Bytes>();

    let host_write_task = tokio::spawn(async move {
        while let Some(pkt) = host_rx.recv().await {
            if host_wr.write_all(&pkt).await.is_err() || host_wr.flush().await.is_err() {
                break;
            }
        }
        let _ = host_wr.shutdown().await;
    });

    let viewer_write_task = tokio::spawn(async move {
        while let Some(pkt) = viewer_rx.recv().await {
            if viewer_wr.write_all(&pkt).await.is_err() || viewer_wr.flush().await.is_err() {
                break;
            }
        }
        let _ = viewer_wr.shutdown().await;
    });

    let send_host = |val: &Value| {
        if let Ok(raw) = serde_json::to_vec(val) {
            let _ = host_tx.send(Frame::control(Bytes::from(raw)).encode());
        }
    };
    let send_ctrl = |val: &Value| {
        if let Ok(raw) = serde_json::to_vec(val) {
            let _ = viewer_tx.send(Frame::control(Bytes::from(raw)).encode());
        }
    };
    let send_out = |text: &str| {
        if !text.is_empty() {
            let _ = viewer_tx.send(Frame::output(Bytes::copy_from_slice(text.as_bytes())).encode());
        }
    };

    // Say hello to chat-serve.
    send_host(&json!({ "type": "hello", "protocol": CHAT_HOST_PROTOCOL_VERSION }));

    let mut host_frames = FramedRead::new(host_rd, FrameCodec::new());
    let mut viewer_frames = FramedRead::new(viewer_rd, FrameCodec::new());

    let mut editor = LineEditor::new();
    let mut permissions: HashMap<String, PendingApproval> = HashMap::new();
    let mut images_enabled = false;
    let mut draft_images: Vec<StoredFile> = Vec::new();
    let mut pending_text = String::new();
    let mut replaying = false;
    let mut ready = false;
    let mut images = TerminalImages::default();
    let mut uploads = TerminalUploads::new(state.clone(), session_id.clone());

    let refresh_prompt = |draft_images: &[StoredFile], editor: &mut LineEditor, send_out: &dyn Fn(&str)| {
        if draft_images.is_empty() {
            editor.set_prompt("> ".into());
        } else {
            let tags: Vec<String> = (1..=draft_images.len()).map(|i| format!("[Image {i}]")).collect();
            editor.set_prompt(format!("{} (Backspace on empty to remove) > ", tags.join(" ")));
        }
        send_out(&editor.render_prompt());
    };

    let print_line = |text: &str, replaying: bool, ready: bool, editor: &LineEditor, send_out: &dyn Fn(&str)| {
        if text.is_empty() {
            return;
        }
        let body = printable(text).replace('\n', "\r\n");
        send_out(&format!("\r\x1b[2K{body}\r\n"));
        if !replaying && ready {
            send_out(&editor.render_prompt());
        }
    };

    let flush_pending = |pending_text: &mut String,
                         replaying: bool,
                         ready: bool,
                         editor: &LineEditor,
                         send_out: &dyn Fn(&str)| {
        if !pending_text.is_empty() {
            let out = pending_text.trim_end().to_owned();
            pending_text.clear();
            print_line(&out, replaying, ready, editor, send_out);
        }
    };

    let print_permission = |p: &PendingApproval, replaying: bool, ready: bool, editor: &LineEditor, send_out: &dyn Fn(&str)| {
        let prefix: String = p.id.chars().take(8).collect();
        let mut lines = vec![format!("Approval requested: {}", p.title)];
        for (i, (_, name)) in p.options.iter().enumerate() {
            lines.push(format!("/answer {prefix} {}  {name}", i + 1));
        }
        print_line(&lines.join("\n"), replaying, ready, editor, send_out);
    };

    let handle_entry = |entry: &ChatEntry,
                            replaying: bool,
                            ready: bool,
                            pending_text: &mut String,
                            permissions: &mut HashMap<String, PendingApproval>,
                            editor: &LineEditor| {
        match &entry.body {
            ChatEntryBody::Update { turn, update } => {
                let kind = update.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
                if kind == "agent_message_chunk" {
                    if let Some(c) = update.get("content") {
                        pending_text.push_str(&content_text(c));
                    }
                    if let Some(nl) = pending_text.rfind('\n') {
                        let head = pending_text[..=nl].trim_end().to_owned();
                        pending_text.drain(..=nl);
                        print_line(&head, replaying, ready, editor, &send_out);
                    } else if pending_text.len() >= 4096 {
                        let head = std::mem::take(pending_text);
                        print_line(head.trim_end(), replaying, ready, editor, &send_out);
                    }
                    return;
                }
                if kind == "user_message_chunk" && turn.is_none() {
                    flush_pending(pending_text, replaying, ready, editor, &send_out);
                    if let Some(c) = update.get("content") {
                        print_line(&format!("You: {}", content_text(c)), replaying, ready, editor, &send_out);
                    }
                } else if kind == "tool_call" {
                    flush_pending(pending_text, replaying, ready, editor, &send_out);
                    let title = update.get("title").and_then(Value::as_str).unwrap_or("tool");
                    print_line(&format!("Tool: {title}"), replaying, ready, editor, &send_out);
                }
            }
            ChatEntryBody::Queued { prompt, .. } => {
                flush_pending(pending_text, replaying, ready, editor, &send_out);
                let text = prompt.iter().map(content_text).collect::<Vec<_>>().join("\n");
                print_line(&format!("You: {text}"), replaying, ready, editor, &send_out);
            }
            ChatEntryBody::Permission { id, tool_call, options, .. } => {
                flush_pending(pending_text, replaying, ready, editor, &send_out);
                let title = tool_call
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("Tool call")
                    .to_owned();
                let opts: Vec<(String, String)> = options
                    .iter()
                    .filter_map(|o| {
                        Some((
                            o.get("optionId").and_then(Value::as_str)?.to_owned(),
                            o.get("name").and_then(Value::as_str)?.to_owned(),
                        ))
                    })
                    .collect();
                let approval = PendingApproval { id: id.clone(), title, options: opts };
                if !replaying {
                    print_permission(&approval, replaying, ready, editor, &send_out);
                }
                permissions.insert(id.clone(), approval);
            }
            ChatEntryBody::Resolved { id, .. } => {
                flush_pending(pending_text, replaying, ready, editor, &send_out);
                permissions.remove(id);
                if !replaying {
                    print_line("Approval answered.", replaying, ready, editor, &send_out);
                }
            }
            ChatEntryBody::Ended { error: Some(err), .. } => {
                flush_pending(pending_text, replaying, ready, editor, &send_out);
                print_line(err, replaying, ready, editor, &send_out);
            }
            ChatEntryBody::Notice { text, .. } => {
                flush_pending(pending_text, replaying, ready, editor, &send_out);
                print_line(text, replaying, ready, editor, &send_out);
            }
            ChatEntryBody::File { file, .. } => {
                flush_pending(pending_text, replaying, ready, editor, &send_out);
                print_line(&format!("File: {}", file.name), replaying, ready, editor, &send_out);
                if !replaying {
                    send_ctrl(&json!({ "type": "files" }));
                }
            }
            _ => {
                flush_pending(pending_text, replaying, ready, editor, &send_out);
            }
        }
    };

    loop {
        tokio::select! {
            host_item = host_frames.next() => {
                let Some(Ok(frame)) = host_item else {
                    flush_pending(&mut pending_text, replaying, ready, &editor, &send_out);
                    send_out("\x1b[?2004l");
                    send_ctrl(&json!({ "type": "exit", "reason": "ended" }));
                    break;
                };
                if frame.kind != FrameKind::Control {
                    break;
                }
                let Ok(msg) = serde_json::from_slice::<ChatHostMessage>(&frame.payload) else {
                    break;
                };
                match msg {
                    ChatHostMessage::Welcome { info, journal, .. } => {
                        images_enabled = info.images;
                        replaying = true;
                        let term = HeadlessTerm::new(cols, rows, None);
                        for part in term.capture_checkpoint(None) {
                            send_ctrl(&json!({ "type": "restore", "checkpoint": part }));
                        }
                        send_out("\x1b[?2004h");
                        print_line("Outpost Chat · Type a message and press Enter.", replaying, ready, &editor, &send_out);
                        let tail = journal.entries.len().saturating_sub(200);
                        for (i, e) in journal.entries.iter().enumerate() {
                            if i >= tail
                                || matches!(e.body, ChatEntryBody::Permission { .. } | ChatEntryBody::Resolved { .. })
                            {
                                handle_entry(e, replaying, ready, &mut pending_text, &mut permissions, &editor);
                            }
                        }
                        flush_pending(&mut pending_text, replaying, ready, &editor, &send_out);
                        for p in permissions.values() {
                            print_permission(p, replaying, ready, &editor, &send_out);
                        }
                        replaying = false;
                        ready = true;
                        send_out(&editor.render_prompt());
                        send_ctrl(&json!({ "type": "activity", "activity": info.activity }));
                        send_ctrl(&json!({ "type": "ready", "strictImagePaste": true }));
                    }
                    ChatHostMessage::Entry { entry } => {
                        handle_entry(&entry, replaying, ready, &mut pending_text, &mut permissions, &editor);
                    }
                    ChatHostMessage::Info { info } => {
                        images_enabled = info.images;
                        send_ctrl(&json!({ "type": "activity", "activity": info.activity }));
                    }
                    ChatHostMessage::Result { ok: false, message, .. } => {
                        print_line(
                            message.as_deref().unwrap_or("The request was declined."),
                            replaying,
                            ready,
                            &editor,
                            &send_out,
                        );
                    }
                    ChatHostMessage::Error { message } => {
                        print_line(&message, replaying, ready, &editor, &send_out);
                    }
                    _ => {}
                }
            }
            viewer_item = viewer_frames.next() => {
                let Some(Ok(frame)) = viewer_item else {
                    break;
                };
                if frame.kind == FrameKind::Input {
                    if frame.payload.len() > MAX_INPUT_MESSAGE_BYTES {
                        break;
                    }
                    match editor.feed(&frame.payload) {
                        Err(_) => break,
                        Ok((disp, actions)) => {
                            send_out(&disp);
                            for action in actions {
                                handle_editor_action(
                                    action,
                                    &state,
                                    &session_id,
                                    &mut editor,
                                    &mut draft_images,
                                    &permissions,
                                    &host_tx,
                                    &viewer_tx,
                                    replaying,
                                    ready,
                                )
                                .await;
                            }
                        }
                    }
                    continue;
                }
                if frame.kind != FrameKind::Control {
                    break;
                }
                let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(&frame.payload) else {
                    break;
                };
                let mtype = m.get("type").and_then(Value::as_str).unwrap_or("");
                let req_id = m.get("id").and_then(Value::as_str).map(str::to_owned);
                match mtype {
                    "send" | "paste" => {
                        let Some(data) = m.get("data").and_then(Value::as_str) else {
                            break;
                        };
                        if data.len() > MAX_INPUT_MESSAGE_BYTES {
                            break;
                        }
                        if mtype == "paste" {
                            match editor.insert_paste(data) {
                                Ok(disp) => send_out(&disp),
                                Err(_) => break,
                            }
                        } else {
                            match editor.feed(data.as_bytes()) {
                                Err(_) => break,
                                Ok((disp, actions)) => {
                                    send_out(&disp);
                                    for action in actions {
                                        handle_editor_action(
                                            action,
                                            &state,
                                            &session_id,
                                            &mut editor,
                                            &mut draft_images,
                                            &permissions,
                                            &host_tx,
                                            &viewer_tx,
                                            replaying,
                                            ready,
                                        )
                                        .await;
                                    }
                                }
                            }
                        }
                        if let Some(id) = req_id {
                            send_ctrl(&json!({ "type": "result", "id": id, "ok": true }));
                        }
                    }
                    "image-write" => {
                        let transfer = m.get("transfer").and_then(Value::as_str).unwrap_or("");
                        let mime = m.get("mime").and_then(Value::as_str).unwrap_or("");
                        let size = m.get("size").and_then(Value::as_u64).unwrap_or(0) as usize;
                        let offset = m.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
                        let chunk = m.get("chunk").and_then(Value::as_str).unwrap_or("");
                        let res = images.write_b64_chunk(transfer, mime, size, offset, chunk);
                        if let Some(id) = req_id {
                            match res {
                                Ok(()) => send_ctrl(&json!({ "type": "result", "id": id, "ok": true })),
                                Err(e) => send_ctrl(&json!({ "type": "result", "id": id, "ok": false, "message": e.message })),
                            }
                        }
                    }
                    "image-paste" => {
                        let transfer = m.get("transfer").and_then(Value::as_str).unwrap_or("");
                        let mode: Option<ImagePasteMode> = m
                            .get("mode")
                            .and_then(|v| serde_json::from_value(v.clone()).ok());
                        let res: Result<ImagePasteDelivery, String> = match mode.filter(|_| is_key_id(transfer)) {
                            None => Err("Invalid image paste.".into()),
                            Some(mode) => match images.take_ready(transfer) {
                                Err(e) => Err(e.message),
                                Ok((img, _guard)) => paste_chat_image_impl(
                                    &state,
                                    &session_id,
                                    &img,
                                    mode,
                                    images_enabled,
                                    &mut draft_images,
                                    &mut editor,
                                    &send_out,
                                    &refresh_prompt,
                                ),
                            },
                        };
                        if let Some(id) = req_id {
                            match res {
                                Ok(delivery) => send_ctrl(&json!({ "type": "result", "id": id, "ok": true, "delivery": delivery })),
                                Err(msg) => send_ctrl(&json!({ "type": "result", "id": id, "ok": false, "message": msg })),
                            }
                        }
                    }
                    "file-write" => {
                        let transfer = m.get("transfer").and_then(Value::as_str).unwrap_or("");
                        let name = m.get("name").and_then(Value::as_str).unwrap_or("");
                        let size = m.get("size").and_then(Value::as_u64).unwrap_or(0);
                        let offset = m.get("offset").and_then(Value::as_u64).unwrap_or(0);
                        let chunk = m.get("chunk").and_then(Value::as_str).unwrap_or("");
                        let res = uploads.write(transfer, name, size, offset, chunk);
                        if let Some(id) = req_id {
                            match res {
                                Ok(()) => send_ctrl(&json!({ "type": "result", "id": id, "ok": true })),
                                Err(e) => send_ctrl(&json!({ "type": "result", "id": id, "ok": false, "message": e.message })),
                            }
                        }
                    }
                    "file-commit" => {
                        let transfer = m.get("transfer").and_then(Value::as_str).unwrap_or("");
                        let res = uploads.commit(transfer).await;
                        if let Some(id) = req_id {
                            match res {
                                Ok((file, path)) => {
                                    send_ctrl(&json!({ "type": "files" }));
                                    send_ctrl(&json!({ "type": "result", "id": id, "ok": true, "file": file, "path": path }));
                                }
                                Err(e) => send_ctrl(&json!({ "type": "result", "id": id, "ok": false, "message": e.message })),
                            }
                        }
                    }
                    "file-cancel" => {
                        let transfer = m.get("transfer").and_then(Value::as_str).unwrap_or("");
                        uploads.cancel(transfer);
                        if let Some(id) = req_id {
                            send_ctrl(&json!({ "type": "result", "id": id, "ok": true }));
                        }
                    }
                    "file-list" => {
                        let files = list_files(&state, &session_id);
                        if let Some(id) = req_id {
                            send_ctrl(&json!({ "type": "result", "id": id, "ok": true, "files": files }));
                        }
                    }
                    "file-remove" => {
                        let fid = m.get("file").and_then(Value::as_str).unwrap_or("");
                        let res = if is_session_file_id(fid) {
                            remove_file(&state, &session_id, fid).await
                        } else {
                            Err(crate::error::MachineError::bad_request("Invalid file ID."))
                        };
                        if let Some(id) = req_id {
                            match res {
                                Ok(()) => {
                                    send_ctrl(&json!({ "type": "files" }));
                                    send_ctrl(&json!({ "type": "result", "id": id, "ok": true }));
                                }
                                Err(e) => send_ctrl(&json!({ "type": "result", "id": id, "ok": false, "message": e.message })),
                            }
                        }
                    }
                    "file-read" => {
                        let fid = m.get("file").and_then(Value::as_str).unwrap_or("");
                        let offset = m.get("offset").and_then(Value::as_u64).unwrap_or(0);
                        let res = if is_session_file_id(fid) {
                            read_file_chunk(&state, &session_id, fid, offset)
                        } else {
                            Err(crate::error::MachineError::bad_request("Invalid file ID."))
                        };
                        if let Some(id) = req_id {
                            match res {
                                Ok(bytes) => send_ctrl(&json!({ "type": "result", "id": id, "ok": true, "chunk": STANDARD.encode(&bytes) })),
                                Err(e) => send_ctrl(&json!({ "type": "result", "id": id, "ok": false, "message": e.message })),
                            }
                        }
                    }
                    "ping" => {
                        if let Some(id) = req_id {
                            send_ctrl(&json!({ "type": "result", "id": id, "ok": true }));
                        }
                    }
                    "acknowledge" => {
                        let cid = m.get("completionId").and_then(Value::as_str).unwrap_or("");
                        send_host(&json!({
                            "type": "seen",
                            "id": Uuid::new_v4().to_string(),
                            "completionId": cid,
                        }));
                        if let Some(id) = req_id {
                            send_ctrl(&json!({ "type": "result", "id": id, "ok": true }));
                        }
                    }
                    "clear" => {
                        send_ctrl(&json!({ "type": "clear" }));
                        send_out(&editor.render_prompt());
                        if let Some(id) = req_id {
                            send_ctrl(&json!({ "type": "result", "id": id, "ok": true }));
                        }
                    }
                    "resize" => {
                        let c = m.get("cols").and_then(Value::as_u64).unwrap_or(0) as u16;
                        let r = m.get("rows").and_then(Value::as_u64).unwrap_or(0) as u16;
                        if !valid_terminal_size(c, r) {
                            break;
                        }
                        cols = c;
                        rows = r;
                        send_ctrl(&json!({ "type": "geometry", "cols": cols, "rows": rows }));
                    }
                    "scrollback" | "focus" | "draft" | "deliver-now" => {}
                    "delivery-list" => {
                        if let Some(id) = req_id {
                            send_ctrl(&json!({ "type": "result", "id": id, "ok": true, "deliveries": [] }));
                        }
                    }
                    "delivery-delete" => {
                        if let Some(id) = req_id {
                            send_ctrl(&json!({
                                "type": "result",
                                "id": id,
                                "ok": false,
                                "message": "This message already started or was removed.",
                            }));
                        }
                    }
                    _ => break,
                }
            }
        }
    }

    for f in draft_images {
        f.abort();
    }
    images.close();
    uploads.close();
    drop(host_tx);
    drop(viewer_tx);
    let _ = host_write_task.await;
    let _ = viewer_write_task.await;
    Ok(())
}

type RefreshPromptFn<'a> = &'a dyn Fn(&[StoredFile], &mut LineEditor, &dyn Fn(&str));

#[allow(clippy::too_many_arguments)]
fn paste_chat_image_impl(
    state: &StateDir,
    session_id: &str,
    image: &TerminalImage,
    mode: ImagePasteMode,
    images_enabled: bool,
    draft_images: &mut Vec<StoredFile>,
    editor: &mut LineEditor,
    send_out: &dyn Fn(&str),
    refresh_prompt: RefreshPromptFn<'_>,
) -> Result<ImagePasteDelivery, String> {
    if mode == ImagePasteMode::Path
        || !images_enabled
        || image.bytes.len() > CHAT_MAX_IMAGE_BYTES
    {
        let path = save_session_image(state, session_id, image.mime, &image.bytes)
            .map_err(|e| e.message)?;
        let disp = editor.insert_paste(&path.to_string_lossy())?;
        send_out(&disp);
        return Ok(ImagePasteDelivery::Path);
    }
    if draft_images.len() >= CHAT_MAX_FILES {
        return Err(format!("Attach at most {CHAT_MAX_FILES} images per prompt."));
    }
    let name = format!("clipboard.{}", image.mime.extension());
    let mut stored = StoredFile::create(state, session_id, &name, SessionFileSource::Received)
        .map_err(|e| e.message)?;
    if let Err(err) = stored.write_chunk(&image.bytes) {
        stored.abort();
        return Err(err.message);
    }
    draft_images.push(stored);
    refresh_prompt(draft_images, editor, send_out);
    Ok(ImagePasteDelivery::Inline)
}

#[allow(clippy::too_many_arguments)]
async fn handle_editor_action(
    action: EditorAction,
    state: &StateDir,
    session_id: &str,
    editor: &mut LineEditor,
    draft_images: &mut Vec<StoredFile>,
    permissions: &HashMap<String, PendingApproval>,
    host_tx: &mpsc::UnboundedSender<Bytes>,
    viewer_tx: &mpsc::UnboundedSender<Bytes>,
    replaying: bool,
    ready: bool,
) {
    let send_host = |val: &Value| {
        if let Ok(raw) = serde_json::to_vec(val) {
            let _ = host_tx.send(Frame::control(Bytes::from(raw)).encode());
        }
    };
    let send_out = |text: &str| {
        if !text.is_empty() {
            let _ = viewer_tx.send(Frame::output(Bytes::copy_from_slice(text.as_bytes())).encode());
        }
    };
    let refresh_prompt = |draft_images: &[StoredFile], editor: &mut LineEditor| {
        if draft_images.is_empty() {
            editor.set_prompt("> ".into());
        } else {
            let tags: Vec<String> = (1..=draft_images.len()).map(|i| format!("[Image {i}]")).collect();
            editor.set_prompt(format!("{} (Backspace on empty to remove) > ", tags.join(" ")));
        }
        send_out(&editor.render_prompt());
    };
    let print_line = |text: &str, editor: &LineEditor| {
        if text.is_empty() {
            return;
        }
        let body = printable(text).replace('\n', "\r\n");
        send_out(&format!("\r\x1b[2K{body}\r\n"));
        if !replaying && ready {
            send_out(&editor.render_prompt());
        }
    };

    match action {
        EditorAction::BackspaceOnEmpty => {
            if let Some(f) = draft_images.pop() {
                f.abort();
                refresh_prompt(draft_images, editor);
            }
        }
        EditorAction::SigInt => {
            if !editor.line.is_empty() || !draft_images.is_empty() {
                for f in draft_images.drain(..) {
                    f.abort();
                }
                let disp = editor.clear_line();
                send_out(&disp);
                refresh_prompt(draft_images, editor);
            } else {
                send_host(&json!({ "type": "cancel", "id": Uuid::new_v4().to_string() }));
            }
        }
        EditorAction::Submit(line) => {
            let text = line.replace('\u{2028}', "\n").trim().to_owned();
            if text.is_empty() && draft_images.is_empty() {
                send_out(&editor.render_prompt());
                return;
            }
            if draft_images.is_empty()
                && let Some(rest) = text.strip_prefix("/answer ")
                && let Some((prefix, choice_str)) = rest.split_once(' ')
                && let Ok(choice_num) = choice_str.trim().parse::<usize>()
                && choice_num >= 1
            {
                let matches: Vec<&PendingApproval> = permissions
                    .values()
                    .filter(|p| p.id.starts_with(prefix) && prefix.len() == 8)
                    .collect();
                if matches.len() == 1
                    && let Some((opt_id, _)) = matches[0].options.get(choice_num - 1)
                {
                    send_host(&json!({
                        "type": "permission",
                        "id": Uuid::new_v4().to_string(),
                        "request": matches[0].id,
                        "optionId": opt_id,
                    }));
                } else {
                    print_line("Use the answer command shown on the pending approval.", editor);
                }
                refresh_prompt(draft_images, editor);
                return;
            }

            let pending: Vec<StoredFile> = std::mem::take(draft_images);
            let mut committed = Vec::new();
            let mut err_msg: Option<String> = None;
            for img in pending {
                match img.commit().await {
                    Ok(f) => committed.push(f.id),
                    Err(e) => {
                        err_msg = Some(e.message);
                        break;
                    }
                }
            }
            if let Some(msg) = err_msg {
                for fid in committed {
                    let _ = remove_file(state, session_id, &fid).await;
                }
                if let Ok(disp) = editor.insert_paste(&line) {
                    send_out(&disp);
                }
                print_line(&msg, editor);
            } else {
                let prompt = if text.is_empty() {
                    Vec::new()
                } else {
                    vec![json!({ "type": "text", "text": text })]
                };
                send_host(&json!({
                    "type": "prompt",
                    "id": Uuid::new_v4().to_string(),
                    "key": Uuid::new_v4().to_string(),
                    "origin": { "kind": "user" },
                    "prompt": prompt,
                    "files": committed,
                }));
            }
            refresh_prompt(draft_images, editor);
        }
    }
}
