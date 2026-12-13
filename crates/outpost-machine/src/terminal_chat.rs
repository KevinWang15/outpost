//! Chat-protocol subscriber view onto a running PTY terminal session (`TerminalChat`).
//!
//! Tails only committed native transcript records (never raw keystrokes/redraws),
//! polls `terminals/<id>.sock` status + SQLite deliveries + published files every 750ms,
//! and maps Chat `prompt` / `unqueue` / `seen` into the terminal daemon's delivery queue.

use crate::db::{MachineDb, StoredDelivery, StoredSession};
use crate::error::MachineResult;
use crate::files::{file_link, files_dir, list_files};
use crate::harnesses::{get_harness, Harness, HistoryMessageKind, HistoryMessageRole};
use crate::ipc::{self, FrameCodec};
use crate::state::{now_iso, StateDir};
use crate::stores::{file_mtime_ns, visit_lines, visit_reverse_records, Scan, ScanCache};
use bytes::Bytes;
use futures_util::StreamExt;
use outpost_protocol::activity::{ActivityState, SessionActivity};
use outpost_protocol::chat::{
    ChatEntryBody, ChatHostMessage, ChatHostState, ChatInfo, ChatJournal, ChatOrigin,
    InstructionsStatus, NativeTerminalInfo, CHAT_HOST_PROTOCOL_VERSION, CHAT_MAX_FILES,
    JOURNAL_MAX_CHUNK_TEXT,
};
use outpost_protocol::files::{is_session_file_id, SessionFile, SessionFileSource};
use outpost_protocol::frame::{Frame, FrameKind};
use outpost_protocol::machine::TerminalDeliveryState;
use outpost_protocol::validate::is_key_id;
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::io::{AsyncWriteExt, DuplexStream};
use tokio_util::codec::FramedRead;
use uuid::Uuid;

fn chat_header_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\[Outpost: Chat ([A-Za-z0-9_-]{1,80})\]\n").expect("regex"))
}

fn file_ref_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?m)\[@[^\]\n]*\]\((file://[^)\s]+)\)|^(/[^\n]+)$").expect("regex")
    })
}

fn parse_chat_prompt(text: &str) -> (Option<String>, &str) {
    if let Some(caps) = chat_header_re().captures(text)
        && let Some(full) = caps.get(0)
        && let Some(key) = caps.get(1)
    {
        return (Some(key.as_str().to_owned()), &text[full.end()..]);
    }
    (None, text)
}

/// Convert prompt text containing stored-file links or paths into ACP content blocks.
pub fn prompt_blocks(state: &StateDir, session_id: &str, text: &str) -> Vec<Value> {
    let dir = files_dir(state, session_id);
    let mut blocks = Vec::new();
    let mut rest = 0usize;
    for caps in file_ref_re().captures_iter(text) {
        let Some(full) = caps.get(0) else { continue };
        let path_opt = if let Some(uri_m) = caps.get(1) {
            url::Url::parse(uri_m.as_str())
                .ok()
                .and_then(|u| u.to_file_path().ok())
        } else {
            caps.get(2).map(|m| PathBuf::from(m.as_str()))
        };
        let Some(path) = path_opt else { continue };
        let Ok(rel) = path.strip_prefix(&dir) else { continue };
        let comps: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if comps.len() != 3 || comps[1] != "content" || comps[2].is_empty() {
            continue;
        }
        let Ok(link) = file_link(state, session_id, &comps[0]) else {
            continue;
        };
        let before = text[rest..full.start()].trim();
        if !before.is_empty() {
            blocks.push(json!({ "type": "text", "text": before }));
        }
        blocks.push(link);
        rest = full.end();
    }
    let after = text[rest..].trim();
    if !after.is_empty() || blocks.is_empty() {
        blocks.push(json!({
            "type": "text",
            "text": if blocks.is_empty() { text } else { after },
        }));
    }
    blocks
}

#[derive(Clone)]
struct TailMessage {
    id: String,
    role: HistoryMessageRole,
    text: String,
    at: String,
    turn_id: Option<String>,
}

struct ConversationTail {
    record: StoredSession,
    adapter: &'static dyn Harness,
    messages: VecDeque<TailMessage>,
    bytes: usize,
    path: Option<PathBuf>,
    identity: String,
    offset: u64,
    conversation: String,
    next_lookup: Instant,
    format: String,
    modified: String,
}

impl ConversationTail {
    fn new(record: StoredSession) -> Self {
        let adapter = get_harness(record.tool);
        Self {
            record,
            adapter,
            messages: VecDeque::new(),
            bytes: 0,
            path: None,
            identity: String::new(),
            offset: 0,
            conversation: String::new(),
            next_lookup: Instant::now(),
            format: String::new(),
            modified: String::new(),
        }
    }

    fn refresh(&mut self, conversation: &str) -> bool {
        let switched = self.conversation != conversation;
        let after = if switched { 0 } else { self.offset };
        if let Some(records) = self.adapter.transcript_records(&self.record, conversation, after) {
            if switched {
                self.messages.clear();
                self.bytes = 0;
                self.offset = 0;
                self.conversation = conversation.to_owned();
            }
            for (offset, rec) in records {
                self.add_record(&rec, offset);
            }
            return switched || self.offset != after;
        }
        if switched || Instant::now() >= self.next_lookup {
            self.path = self.adapter.transcript(&self.record, conversation);
            self.next_lookup = Instant::now()
                + Duration::from_millis(if self.path.is_some() { 5000 } else { 500 });
        }
        self.conversation = conversation.to_owned();
        let Some(ref path) = self.path.clone() else {
            if switched {
                self.messages.clear();
                self.bytes = 0;
                self.identity.clear();
                self.offset = 0;
            }
            return switched;
        };
        let Ok(meta) = fs::metadata(path) else {
            return switched;
        };
        if !meta.is_file() {
            return switched;
        }
        let mtime = file_mtime_ns(&meta);
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            format!("{}:{}:{}", path.display(), meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let identity = format!("{}", path.display());

        let reset = switched
            || identity != self.identity
            || meta.len() < self.offset
            || (meta.len() == self.offset && mtime != self.modified);
        self.modified = mtime;

        if reset {
            self.messages.clear();
            self.bytes = 0;
            self.identity = identity;
            self.offset = 0;
            self.format = self
                .adapter
                .history_session(
                    path,
                    &self.adapter.store_of(&self.record),
                    &Scan::new(5, 16 * 1024 * 1024),
                    &ScanCache::default(),
                )
                .map(|c| c.format)
                .unwrap_or_default();
            let mut recent: Vec<(Map<String, Value>, u64)> = Vec::new();
            let size = meta.len();
            visit_reverse_records(path, size, |rec, off| {
                recent.push((rec, off));
                recent.len() < 2000 && size.saturating_sub(off) <= 2 * 1024 * 1024
            });
            for (rec, off) in recent.into_iter().rev() {
                self.add_record(&rec, off);
            }
            return true;
        }
        if self.offset == meta.len() {
            return false;
        }
        let before = self.offset;
        let mut collected = Vec::new();
        visit_lines(path, self.offset, |line| {
            collected.push((line.record, line.end_offset));
            true
        });
        for (rec, end) in collected {
            self.offset = end;
            if let Some(r) = rec {
                self.add_record(&r, end);
            }
        }
        before != self.offset
    }

    fn add_record(&mut self, record: &Map<String, Value>, offset: u64) {
        self.offset = offset;
        let mut idx = 0usize;
        for m in self.adapter.history_messages(record, &self.format) {
            if m.kind != HistoryMessageKind::Message
                || m.role == HistoryMessageRole::Tool
                || m.text.trim().is_empty()
            {
                continue;
            }
            let text: String = m.text.chars().take(JOURNAL_MAX_CHUNK_TEXT).collect();
            self.bytes += text.len();
            self.messages.push_back(TailMessage {
                id: format!("{offset}-{idx}"),
                role: m.role,
                text,
                at: m.timestamp.unwrap_or_default(),
                turn_id: m.turn_id,
            });
            idx += 1;
            while self.messages.len() > 300 || self.bytes > 512 * 1024 {
                if let Some(dropped) = self.messages.pop_front() {
                    self.bytes = self.bytes.saturating_sub(dropped.text.len());
                }
            }
        }
    }
}

/// Spawn a `TerminalChat` virtual stream exposing a running PTY terminal session over ChatHost v1.
pub fn spawn_terminal_chat(state: StateDir, record: StoredSession, pid: u32) -> DuplexStream {
    let (client_io, server_io) = tokio::io::duplex(256 * 1024);
    tokio::spawn(async move {
        let _ = run_terminal_chat(state, record, pid, server_io).await;
    });
    client_io
}

struct TerminalChatState {
    state: StateDir,
    record: StoredSession,
    pid: u32,
    socket: String,
    instance: String,
    started: String,
    tail: ConversationTail,
    journal: ChatJournal,
    previous: Vec<(ChatEntryBody, String)>,
    last_activity_sig: String,
    last_deliveries_sig: String,
    last_files_sig: String,
    receipts: Vec<StoredDelivery>,
    published_files: Vec<SessionFile>,
    conversation: String,
}

impl TerminalChatState {
    fn build_info(&self, activity: &SessionActivity) -> ChatInfo {
        ChatInfo {
            native_terminal: Some(NativeTerminalInfo { delivery: self.record.delivery }),
            state: ChatHostState::Ready,
            error: None,
            agent: None,
            native_id: if self.conversation.is_empty() {
                None
            } else {
                Some(self.conversation.clone())
            },
            modes: None,
            config: Vec::new(),
            commands: Vec::new(),
            usage: None,
            images: false,
            instructions: InstructionsStatus::None,
            activity: activity.clone(),
        }
    }

    async fn refresh(&mut self, first: bool) -> (bool, Vec<ChatHostMessage>) {
        let status_reply = ipc::request(
            &self.state,
            &self.socket,
            &json!({ "type": "status" }),
            Duration::from_secs(5),
        )
        .await
        .ok()
        .flatten();
        let Some(status) = status_reply else {
            return (false, Vec::new());
        };
        if status.get("pid").and_then(Value::as_u64) != Some(u64::from(self.pid)) {
            return (false, Vec::new());
        }
        let Some(act) = status
            .get("activity")
            .cloned()
            .and_then(|v| serde_json::from_value::<SessionActivity>(v).ok())
        else {
            return (false, Vec::new());
        };
        if let Ok(db) = MachineDb::open(&self.state)
            && let Ok(Some(fresh)) = db.get_session(&self.record.id)
        {
            self.record = fresh.clone();
            self.tail.record = fresh;
        }
        let act_sig = serde_json::to_string(&(&act, self.record.delivery)).unwrap_or_default();
        let info_changed = self.last_activity_sig != act_sig;
        self.last_activity_sig = act_sig;

        self.conversation = self
            .record
            .current_conversation()
            .map(|c| c.id.clone())
            .unwrap_or_default();
        let tail_changed = if !self.conversation.is_empty() {
            self.tail.refresh(&self.conversation)
        } else {
            false
        };

        let all_deliv = MachineDb::open(&self.state)
            .ok()
            .and_then(|db| db.load_deliveries(&self.record.id).ok())
            .unwrap_or_default();
        let chat_deliv: Vec<StoredDelivery> = all_deliv
            .into_iter()
            .filter(|d| parse_chat_prompt(&d.text).0.as_deref() == Some(d.key.as_str()))
            .collect();
        let deliv_sig = serde_json::to_string(&chat_deliv).unwrap_or_default();
        let queue_changed = self.last_deliveries_sig != deliv_sig;
        if queue_changed {
            self.last_deliveries_sig = deliv_sig;
            self.receipts = chat_deliv;
        }

        let pub_files: Vec<SessionFile> = list_files(&self.state, &self.record.id)
            .into_iter()
            .filter(|f| f.source == SessionFileSource::Published)
            .rev()
            .collect();
        let files_sig = serde_json::to_string(&pub_files).unwrap_or_default();
        let files_changed = self.last_files_sig != files_sig;
        if files_changed {
            self.last_files_sig = files_sig;
            self.published_files = pub_files;
        }

        let mut outbound: Vec<ChatHostMessage> = Vec::new();
        if first || tail_changed || queue_changed || info_changed || files_changed {
            let mut entries: Vec<(ChatEntryBody, String)> = Vec::new();
            let mut cur_turn: Option<String> = None;
            let mut at = self.started.clone();
            let mut seen_keys: HashSet<String> = HashSet::new();
            let mut native_turns: HashMap<String, String> = HashMap::new();

            for m in &self.tail.messages {
                at = if m.at.is_empty() { self.started.clone() } else { m.at.clone() };
                if m.role == HistoryMessageRole::User {
                    if let Some(t) = cur_turn.take() {
                        entries.push((
                            ChatEntryBody::Ended {
                                turn: t,
                                stop_reason: "end_turn".into(),
                                error: None,
                            },
                            at.clone(),
                        ));
                    }
                    let (key, body) = parse_chat_prompt(&m.text);
                    if let Some(ref k) = key {
                        seen_keys.insert(k.clone());
                    }
                    let turn_id = key
                        .clone()
                        .unwrap_or_else(|| format!("terminal-{}", m.id));
                    if let Some(ref nt) = m.turn_id {
                        native_turns.insert(nt.clone(), turn_id.clone());
                    }
                    let prompt_text = key
                        .as_deref()
                        .and_then(|k| self.receipts.iter().find(|d| d.key == k))
                        .map(|d| parse_chat_prompt(&d.text).1)
                        .unwrap_or(body);
                    entries.push((
                        ChatEntryBody::Queued {
                            turn: turn_id.clone(),
                            key,
                            origin: ChatOrigin::User,
                            prompt: prompt_blocks(&self.state, &self.record.id, prompt_text),
                        },
                        at.clone(),
                    ));
                    entries.push((ChatEntryBody::Started { turn: turn_id.clone() }, at.clone()));
                    cur_turn = Some(turn_id);
                } else {
                    let mapped_turn = m
                        .turn_id
                        .as_deref()
                        .and_then(|nt| native_turns.get(nt).cloned())
                        .or_else(|| cur_turn.clone());
                    entries.push((
                        ChatEntryBody::Update {
                            turn: mapped_turn,
                            update: json!({
                                "sessionUpdate": "agent_message_chunk",
                                "messageId": m.id,
                                "content": { "type": "text", "text": m.text },
                            }),
                        },
                        at.clone(),
                    ));
                }
            }
            if !matches!(act.state, ActivityState::Working | ActivityState::Waiting)
                && let Some(t) = cur_turn.take()
            {
                entries.push((
                    ChatEntryBody::Ended {
                        turn: t,
                        stop_reason: "end_turn".into(),
                        error: None,
                    },
                    at.clone(),
                ));
            }

            let earliest_tail_ms = self
                .tail
                .messages
                .front()
                .and_then(|m| m.at.parse::<jiff::Timestamp>().ok())
                .map(|t| t.as_millisecond());
            for d in &self.receipts {
                if seen_keys.contains(&d.key) {
                    continue;
                }
                if let (Some(typed_at), Some(first_ms)) = (d.typed_at, earliest_tail_ms)
                    && typed_at < first_ms - 1000
                    && d.state == TerminalDeliveryState::Done
                {
                    continue;
                }
                let d_at = d
                    .typed_at
                    .and_then(|ms| jiff::Timestamp::from_millisecond(ms).ok())
                    .map(|t| t.to_string())
                    .unwrap_or_else(|| self.started.clone());
                let (_, prompt_body) = parse_chat_prompt(&d.text);
                entries.push((
                    ChatEntryBody::Queued {
                        turn: d.key.clone(),
                        key: Some(d.key.clone()),
                        origin: ChatOrigin::User,
                        prompt: prompt_blocks(&self.state, &self.record.id, prompt_body),
                    },
                    d_at.clone(),
                ));
                if d.state == TerminalDeliveryState::Waiting {
                    continue;
                }
                entries.push((ChatEntryBody::Started { turn: d.key.clone() }, d_at.clone()));
                if d.state == TerminalDeliveryState::Typed {
                    continue;
                }
                if let Some(ref reply) = d.reply {
                    entries.push((
                        ChatEntryBody::Update {
                            turn: Some(d.key.clone()),
                            update: json!({
                                "sessionUpdate": "agent_message_chunk",
                                "content": { "type": "text", "text": reply },
                            }),
                        },
                        d_at.clone(),
                    ));
                }
                entries.push((
                    ChatEntryBody::Ended {
                        turn: d.key.clone(),
                        stop_reason: if d.state == TerminalDeliveryState::Failed {
                            "error".into()
                        } else {
                            "end_turn".into()
                        },
                        error: d.error.clone(),
                    },
                    d_at,
                ));
            }

            let mut file_turns: HashMap<&str, &str> = HashMap::new();
            for d in &self.receipts {
                for f in &d.files {
                    file_turns.insert(f.id.as_str(), d.key.as_str());
                }
            }
            for f in &self.published_files {
                let turn = file_turns.get(f.id.as_str()).map(|s| (*s).to_owned());
                entries.push((
                    ChatEntryBody::File { turn, file: f.clone() },
                    f.created_at.clone(),
                ));
            }

            let extends = !first
                && self.previous.len() <= entries.len()
                && self
                    .previous
                    .iter()
                    .zip(entries.iter())
                    .all(|(a, b)| a.1 == b.1 && a.0 == b.0);
            if !extends {
                self.journal = ChatJournal::default();
            }
            let start_idx = if extends { self.previous.len() } else { 0 };
            for (body, ts) in entries[start_idx..].iter().cloned() {
                let entry = self.journal.record(body, ts);
                if extends {
                    outbound.push(ChatHostMessage::Entry { entry });
                }
            }
            self.previous = entries;
            if !extends {
                outbound.push(ChatHostMessage::Welcome {
                    protocol: CHAT_HOST_PROTOCOL_VERSION,
                    instance: self.instance.clone(),
                    info: self.build_info(&act),
                    journal: self.journal.snapshot(),
                });
            }
        }
        if !first && info_changed {
            outbound.push(ChatHostMessage::Info { info: self.build_info(&act) });
        }
        (true, outbound)
    }
}

async fn send_chat_msg(wr: &mut tokio::io::WriteHalf<DuplexStream>, msg: &ChatHostMessage) {
    if let Ok(v) = serde_json::to_vec(msg) {
        let pkt = Frame::control(Bytes::from(v)).encode();
        let _ = wr.write_all(&pkt).await;
        let _ = wr.flush().await;
    }
}

async fn run_terminal_chat(
    state: StateDir,
    record: StoredSession,
    pid: u32,
    viewer_io: DuplexStream,
) -> MachineResult<()> {
    let (viewer_rd, mut viewer_wr) = tokio::io::split(viewer_io);
    let mut framed = FramedRead::new(viewer_rd, FrameCodec::new());

    // Wait for `hello` handshake first.
    let Some(Ok(first_frame)) = framed.next().await else {
        return Ok(());
    };
    if first_frame.kind != FrameKind::Control {
        return Ok(());
    }
    let Ok(Value::Object(hello)) = serde_json::from_slice::<Value>(&first_frame.payload) else {
        return Ok(());
    };
    if hello.get("type").and_then(Value::as_str) != Some("hello")
        || hello.get("protocol").and_then(Value::as_u64) != Some(u64::from(CHAT_HOST_PROTOCOL_VERSION))
    {
        return Ok(());
    }

    let socket = StateDir::terminal_socket_rel(&record.id);
    let instance = format!("pty-{}-{pid}", record.id);
    let tail = ConversationTail::new(record.clone());
    let mut chat = TerminalChatState {
        state: state.clone(),
        record,
        pid,
        socket: socket.clone(),
        instance,
        started: now_iso(),
        tail,
        journal: ChatJournal::default(),
        previous: Vec::new(),
        last_activity_sig: String::new(),
        last_deliveries_sig: String::new(),
        last_files_sig: String::new(),
        receipts: Vec::new(),
        published_files: Vec::new(),
        conversation: String::new(),
    };

    let (alive, msgs) = chat.refresh(true).await;
    if !alive {
        return Ok(());
    }
    for msg in msgs {
        send_chat_msg(&mut viewer_wr, &msg).await;
    }

    let mut poll = tokio::time::interval(Duration::from_millis(750));
    loop {
        tokio::select! {
            _ = poll.tick() => {
                let (alive, msgs) = chat.refresh(false).await;
                if !alive {
                    break;
                }
                for msg in msgs {
                    send_chat_msg(&mut viewer_wr, &msg).await;
                }
            }
            item = framed.next() => {
                let Some(Ok(frame)) = item else { break };
                if frame.kind != FrameKind::Control {
                    break;
                }
                let Ok(Value::Object(m)) = serde_json::from_slice::<Value>(&frame.payload) else {
                    break;
                };
                let Some(req_id) = m.get("id").and_then(Value::as_str).filter(|s| is_key_id(s)).map(str::to_owned) else {
                    break;
                };
                let mtype = m.get("type").and_then(Value::as_str).unwrap_or("");
                match mtype {
                    "ping" => {
                        send_chat_msg(&mut viewer_wr, &ChatHostMessage::Result { id: req_id, ok: true, message: None, data: None }).await;
                    }
                    "seen" => {
                        let cid = m.get("completionId").and_then(Value::as_str).unwrap_or("");
                        let _ = ipc::request(&state, &socket, &json!({ "type": "acknowledge", "completionId": cid }), Duration::from_secs(5)).await;
                        send_chat_msg(&mut viewer_wr, &ChatHostMessage::Result { id: req_id, ok: true, message: None, data: None }).await;
                    }
                    "unqueue" => {
                        let turn = m.get("turn").and_then(Value::as_str).unwrap_or("");
                        let r = ipc::request(&state, &socket, &json!({ "type": "undeliver", "key": turn }), Duration::from_secs(5))
                            .await
                            .ok()
                            .flatten();
                        let ok = r.as_ref().and_then(|v| v.get("ok")).and_then(Value::as_bool) == Some(true);
                        send_chat_msg(&mut viewer_wr, &ChatHostMessage::Result {
                            id: req_id,
                            ok,
                            message: if ok { None } else { Some("This message already started or was removed.".into()) },
                            data: None,
                        }).await;
                    }
                    "prompt" => {
                        let origin_ok = m
                            .get("origin")
                            .cloned()
                            .and_then(|v| serde_json::from_value::<ChatOrigin>(v).ok())
                            .is_some_and(|o| o.validate().is_ok());
                        if !origin_ok {
                            send_chat_msg(&mut viewer_wr, &ChatHostMessage::Result {
                                id: req_id,
                                ok: false,
                                message: Some("Invalid message origin.".into()),
                                data: None,
                            }).await;
                            continue;
                        }
                        let files_arr = m.get("files").and_then(Value::as_array);
                        let prompt_arr = m.get("prompt").and_then(Value::as_array);
                        let (Some(files_arr), Some(prompt_arr)) = (files_arr, prompt_arr) else {
                            send_chat_msg(&mut viewer_wr, &ChatHostMessage::Result {
                                id: req_id,
                                ok: false,
                                message: Some("Invalid message or attachments.".into()),
                                data: None,
                            }).await;
                            continue;
                        };
                        let files: Option<Vec<String>> = if files_arr.len() <= CHAT_MAX_FILES {
                            files_arr
                                .iter()
                                .map(|v| v.as_str().filter(|s| is_session_file_id(s)).map(str::to_owned))
                                .collect()
                        } else {
                            None
                        };
                        let texts: Option<Vec<&str>> = prompt_arr
                            .iter()
                            .map(|b| {
                                (b.get("type").and_then(Value::as_str) == Some("text"))
                                    .then(|| b.get("text").and_then(Value::as_str))
                                    .flatten()
                            })
                            .collect();
                        let (Some(files), Some(texts)) = (files, texts) else {
                            send_chat_msg(&mut viewer_wr, &ChatHostMessage::Result {
                                id: req_id,
                                ok: false,
                                message: Some("Invalid message or attachments.".into()),
                                data: None,
                            }).await;
                            continue;
                        };
                        let key = match m.get("key") {
                            None | Some(Value::Null) => Uuid::new_v4().to_string(),
                            Some(Value::String(s)) if is_key_id(s) => s.clone(),
                            _ => {
                                send_chat_msg(&mut viewer_wr, &ChatHostMessage::Result {
                                    id: req_id,
                                    ok: false,
                                    message: Some("Invalid message key.".into()),
                                    data: None,
                                }).await;
                                continue;
                            }
                        };
                        let body = texts.join("\n");
                        if body.trim().is_empty() && files.is_empty() {
                            send_chat_msg(&mut viewer_wr, &ChatHostMessage::Result {
                                id: req_id,
                                ok: false,
                                message: Some("Write a message first.".into()),
                                data: None,
                            }).await;
                            continue;
                        }
                        let reply = ipc::request(
                            &state,
                            &socket,
                            &json!({
                                "type": "deliver",
                                "key": key,
                                "text": format!("[Outpost: Chat {key}]\n{body}"),
                                "files": files,
                            }),
                            Duration::from_secs(10),
                        )
                        .await
                        .ok()
                        .flatten();
                        if reply.as_ref().and_then(|v| v.get("ok")).and_then(Value::as_bool) != Some(true) {
                            send_chat_msg(&mut viewer_wr, &ChatHostMessage::Result {
                                id: req_id,
                                ok: false,
                                message: Some("The terminal stopped before accepting this message.".into()),
                                data: None,
                            }).await;
                            continue;
                        }
                        let (alive, msgs) = chat.refresh(false).await;
                        for msg in msgs {
                            send_chat_msg(&mut viewer_wr, &msg).await;
                        }
                        send_chat_msg(&mut viewer_wr, &ChatHostMessage::Result {
                            id: req_id,
                            ok: true,
                            message: None,
                            data: Some(json!({ "turn": key })),
                        }).await;
                        if !alive {
                            break;
                        }
                    }
                    _ => {
                        send_chat_msg(&mut viewer_wr, &ChatHostMessage::Result {
                            id: req_id,
                            ok: false,
                            message: Some("Use the coding tool's terminal for this action.".into()),
                            data: None,
                        }).await;
                    }
                }
            }
        }
    }

    let _ = viewer_wr.shutdown().await;
    Ok(())
}

#[allow(dead_code)]
fn _path_ref(_: &Path) {}
