//! Clean Chat WebSocket v1, ChatHost v1 (ACP envelope), and compacting `ChatJournal`.

use crate::activity::SessionActivity;
use crate::error::ErrorDetails;
use crate::files::SessionFile;
use crate::session::{DeliveryMode, Session, SessionInput, SessionUpdate};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, VecDeque};

pub const CHAT_PROTOCOL_VERSION: u32 = 1;
pub const CHAT_HOST_PROTOCOL_VERSION: u32 = 1;

pub const CHAT_MAX_TEXT: usize = 32 * 1024;
pub const CHAT_MAX_MEMBERS: usize = 24;
pub const CHAT_MAX_CHANNELS: usize = 200;
pub const CHAT_MAX_SCHEDULES: usize = 100;
pub const CHAT_MAX_SCHEDULE_PROMPT: usize = 16 * 1024;
pub const CHAT_MAX_SESSION_SCHEDULES: usize = 10;
pub const CHAT_MIN_SESSION_SCHEDULE_MINUTES: u64 = 10;
pub const CHAT_DELTA_MESSAGES: usize = 30;
pub const CHAT_DELTA_BYTES: usize = 16 * 1024;
pub const CHAT_MAX_HOPS: u32 = 6;
pub const CHAT_MAX_CHAIN: u32 = 12;
pub const CHAT_SENDS_PER_MINUTE: usize = 20;
pub const CHAT_THREAD_HOPS: u32 = 6;
pub const CHAT_SESSION_STARTS_PER_HOUR: usize = 15;
pub const CHAT_PAGE_SIZE: usize = 100;

pub const JOURNAL_MAX_ENTRIES: usize = 20_000;
pub const JOURNAL_MAX_BYTES: usize = 16 * 1024 * 1024;
pub const JOURNAL_MAX_CHUNK_TEXT: usize = 64 * 1024;
pub const JOURNAL_MAX_FIELD_CHARS: usize = 64 * 1024;
pub const JOURNAL_MAX_TOOL_OUTPUT: usize = 256 * 1024;
pub const CHAT_MAX_QUEUE: usize = 32;
pub const CHAT_MAX_FILES: usize = 8;
pub const CHAT_MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;
pub const CHAT_MAX_ORIGIN_BYTES: usize = 4096;
pub const CHAT_HOST_IDLE_MS: u64 = 10 * 60_000;

const TOOL_MERGE_WINDOW: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionRef {
    pub target_id: String,
    pub session_id: String,
}

impl SessionRef {
    pub fn key(&self) -> String {
        format!("{}/{}", self.target_id, self.session_id)
    }

    pub fn parse_key(key: &str) -> Option<Self> {
        let (target_id, session_id) = key.rsplit_once('/')?;
        if target_id.is_empty() || session_id.is_empty() {
            return None;
        }
        Some(Self { target_id: target_id.to_string(), session_id: session_id.to_string() })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OriginPeer {
    pub target_id: String,
    pub session_id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum ChatOrigin {
    User,
    #[serde(rename_all = "camelCase")]
    Channel {
        channel_id: String,
        channel: String,
        message_id: String,
        summary: String,
    },
    #[serde(rename_all = "camelCase")]
    Session {
        from: OriginPeer,
        thread_id: String,
        summary: String,
    },
    #[serde(rename_all = "camelCase")]
    Reply {
        from: OriginPeer,
        thread_id: String,
        summary: String,
    },
    #[serde(rename_all = "camelCase")]
    Schedule {
        schedule_id: String,
        name: String,
    },
}

impl ChatOrigin {
    pub fn validate(&self) -> Result<(), &'static str> {
        let len = serde_json::to_vec(self).map(|v| v.len()).unwrap_or(usize::MAX);
        if len > CHAT_MAX_ORIGIN_BYTES {
            return Err("Chat origin exceeds 4 KiB.");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum NoticeLevel {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum HistoryPhase {
    Begin,
    End,
}

/// Ordered entry in a session's `ChatJournal`. ACP payload fields are kept as JSON `Value`
/// so all ACP v1 agent extensions flow through transparently without schema loss.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct ChatEntry {
    #[cfg_attr(feature = "ts-export", ts(type = "number"))]
    pub seq: u64,
    pub at: String,
    #[serde(flatten)]
    pub body: ChatEntryBody,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ChatEntryBody {
    Queued {
        turn: String,
        key: Option<String>,
        origin: ChatOrigin,
        prompt: Vec<Value>,
    },
    Unqueued {
        turn: String,
    },
    Started {
        turn: String,
    },
    #[serde(rename_all = "camelCase")]
    Ended {
        turn: String,
        stop_reason: String,
        error: Option<String>,
    },
    Update {
        turn: Option<String>,
        update: Value,
    },
    #[serde(rename_all = "camelCase")]
    Permission {
        turn: String,
        id: String,
        tool_call: Value,
        options: Vec<Value>,
    },
    #[serde(rename_all = "camelCase")]
    Resolved {
        turn: String,
        id: String,
        option_id: Option<String>,
    },
    History {
        phase: HistoryPhase,
    },
    Notice {
        level: NoticeLevel,
        text: String,
        turn: Option<String>,
    },
    File {
        turn: Option<String>,
        file: SessionFile,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum ChatHostState {
    Starting,
    Ready,
    Failed,
    Exited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum InstructionsStatus {
    Applied,
    Unsupported,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct NativeTerminalInfo {
    pub delivery: DeliveryMode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct AgentIdentity {
    pub name: String,
    pub title: Option<String>,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct ChatUsage {
    #[cfg_attr(feature = "ts-export", ts(type = "number"))]
    pub used: u64,
    #[cfg_attr(feature = "ts-export", ts(type = "number"))]
    pub size: u64,
    pub cost: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ChatInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_terminal: Option<NativeTerminalInfo>,
    pub state: ChatHostState,
    pub error: Option<String>,
    pub agent: Option<AgentIdentity>,
    pub native_id: Option<String>,
    pub modes: Option<Value>,
    pub config: Vec<Value>,
    pub commands: Vec<Value>,
    pub usage: Option<ChatUsage>,
    pub images: bool,
    pub instructions: InstructionsStatus,
    pub activity: SessionActivity,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ChatJournalSnapshot {
    #[cfg_attr(feature = "ts-export", ts(type = "number"))]
    pub last_seq: u64,
    pub truncated: bool,
    pub entries: Vec<ChatEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatHostStatus {
    pub version: String,
    pub protocol: u32,
    pub pid: u32,
    pub clients: usize,
    pub revision: u64,
    pub state: ChatHostState,
    pub native_id: Option<String>,
    pub activity: SessionActivity,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ChatHostMessage {
    Welcome {
        protocol: u32,
        instance: String,
        info: ChatInfo,
        journal: ChatJournalSnapshot,
    },
    Entry {
        entry: ChatEntry,
    },
    Info {
        info: ChatInfo,
    },
    Result {
        id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
    },
    Error {
        message: String,
    },
    Status(ChatHostStatus),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ChatHostRequest {
    Hello {
        protocol: u32,
    },
    Status,
    Prompt {
        id: String,
        key: Option<String>,
        origin: ChatOrigin,
        prompt: Vec<Value>,
        files: Vec<String>,
    },
    Cancel {
        id: String,
    },
    Unqueue {
        id: String,
        turn: String,
    },
    #[serde(rename_all = "camelCase")]
    Permission {
        id: String,
        request: String,
        option_id: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Config {
        id: String,
        config_id: String,
        value: ConfigValue,
    },
    #[serde(rename_all = "camelCase")]
    Mode {
        id: String,
        mode_id: String,
    },
    New {
        id: String,
    },
    #[serde(rename_all = "camelCase")]
    Seen {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        completion_id: String,
    },
    File {
        file: SessionFile,
    },
    Note {
        id: String,
        level: NoticeLevel,
        text: String,
    },
    Ping {
        id: String,
    },
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(untagged)]
pub enum ConfigValue {
    String(String),
    Bool(bool),
}

// Channels, Deliveries, Schedules & Chat WS -------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChannelMember {
    pub target_id: String,
    pub session_id: String,
    pub name: String,
    pub handle: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct Channel {
    pub id: String,
    pub name: String,
    pub topic: String,
    pub members: Vec<ChannelMember>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ChannelView {
    #[serde(flatten)]
    pub channel: Channel,
    pub last_at: Option<String>,
    pub read_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum MessageAuthor {
    User,
    #[serde(rename_all = "camelCase")]
    Session {
        target_id: String,
        session_id: String,
        name: String,
        handle: String,
    },
    Outpost {
        level: NoticeLevel,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct MessageTurnRef {
    pub target_id: String,
    pub session_id: String,
    pub turn: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ChannelMessage {
    pub id: String,
    pub channel_id: String,
    pub at: String,
    pub author: MessageAuthor,
    pub text: String,
    pub mentions: Vec<String>,
    pub root: String,
    pub hop: u32,
    pub turn: Option<MessageTurnRef>,
    pub key: Option<String>,
    pub files: Vec<SessionFile>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum DeliveryState {
    Pending,
    Sent,
    Running,
    Done,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum DeliveryVia {
    Chat,
    Terminal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum DeliverySource {
    #[serde(rename_all = "camelCase")]
    Channel {
        channel_id: String,
        root: String,
        hop: u32,
        through: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Session {
        thread_id: String,
        hop: u32,
        from: ChannelMember,
        reply: bool,
    },
    #[serde(rename_all = "camelCase")]
    Schedule {
        schedule_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct DeliveryRerun {
    pub root: String,
    pub hop: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct Delivery {
    pub target_id: String,
    pub session_id: String,
    pub id: String,
    pub state: DeliveryState,
    pub turn: Option<String>,
    pub source: DeliverySource,
    pub rerun: Option<DeliveryRerun>,
    pub prompt: Option<String>,
    pub files: Vec<String>,
    pub host: Option<String>,
    pub via: Option<DeliveryVia>,
    pub origin: Option<ChatOrigin>,
    pub error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum ScheduleWhen {
    #[serde(rename_all = "camelCase")]
    Repeat { cron: String, time_zone: String },
    Once { at: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum ScheduleCreator {
    User,
    Session,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct ScheduleLastRun {
    pub at: String,
    pub ok: bool,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScheduleInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub name: String,
    pub target_id: String,
    pub session_id: String,
    pub prompt: String,
    pub when: ScheduleWhen,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct Schedule {
    pub id: String,
    pub name: String,
    pub target_id: String,
    pub session_id: String,
    pub prompt: String,
    pub when: ScheduleWhen,
    pub enabled: bool,
    pub created_at: String,
    pub created_by: ScheduleCreator,
    pub last_run: Option<ScheduleLastRun>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(untagged)]
pub enum ChannelInput {
    Create {
        name: String,
        topic: String,
        members: Vec<SessionRef>,
    },
    UpdateDetails {
        id: String,
        name: String,
        topic: String,
    },
    UpdateMembers {
        id: String,
        add: Vec<SessionRef>,
        remove: Vec<SessionRef>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct ChatSession {
    #[serde(flatten)]
    pub session: Session,
    pub target_id: String,
    pub target: String,
    pub handle: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct ChatTarget {
    pub id: String,
    pub name: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum LinkState {
    Starting,
    Live,
    Stopped,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum ChatCloseReason {
    Outdated,
    Unauthorized,
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(tag = "type", deny_unknown_fields)]
pub enum ChatClientMessage {
    #[serde(rename = "open", rename_all = "camelCase")]
    Open { id: String, target_id: String, session_id: String, start: bool },
    #[serde(rename = "close", rename_all = "camelCase")]
    Close { target_id: String, session_id: String },
    #[serde(rename = "prompt", rename_all = "camelCase")]
    Prompt { id: String, target_id: String, session_id: String, key: String, text: String, files: Vec<String> },
    #[serde(rename = "cancel", rename_all = "camelCase")]
    Cancel { id: String, target_id: String, session_id: String },
    #[serde(rename = "unqueue", rename_all = "camelCase")]
    Unqueue { id: String, target_id: String, session_id: String, turn: String },
    #[serde(rename = "permission", rename_all = "camelCase")]
    Permission { id: String, target_id: String, session_id: String, request: String, option_id: Option<String> },
    #[serde(rename = "config", rename_all = "camelCase")]
    Config { id: String, target_id: String, session_id: String, config_id: String, value: ConfigValue },
    #[serde(rename = "mode", rename_all = "camelCase")]
    Mode { id: String, target_id: String, session_id: String, mode_id: String },
    #[serde(rename = "seen", rename_all = "camelCase")]
    Seen { target_id: String, session_id: String, completion_id: String },
    #[serde(rename = "stop", rename_all = "camelCase")]
    Stop { id: String, target_id: String, session_id: String },
    #[serde(rename = "session-update", rename_all = "camelCase")]
    SessionUpdate { id: String, target_id: String, session_id: String, update: SessionUpdate },
    #[serde(rename = "session-switch", rename_all = "camelCase")]
    SessionSwitch {
        id: String,
        target_id: String,
        session_id: String,
        conversation: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reclaim: Option<bool>,
    },
    #[serde(rename = "new-conversation", rename_all = "camelCase")]
    NewConversation { id: String, target_id: String, session_id: String },
    #[serde(rename = "session-delete", rename_all = "camelCase")]
    SessionDelete { id: String, target_id: String, session_id: String },
    #[serde(rename = "channel-save")]
    ChannelSave { id: String, channel: ChannelInput },
    #[serde(rename = "channel-delete", rename_all = "camelCase")]
    ChannelDelete { id: String, channel_id: String },
    #[serde(rename = "channel-history", rename_all = "camelCase")]
    ChannelHistory { id: String, channel_id: String, before: Option<String> },
    #[serde(rename = "channel-post", rename_all = "camelCase")]
    ChannelPost { id: String, channel_id: String, key: String, text: String, files: Vec<String> },
    #[serde(rename = "channel-read", rename_all = "camelCase")]
    ChannelRead { channel_id: String },
    #[serde(rename = "schedule-save")]
    ScheduleSave { id: String, schedule: ScheduleInput },
    #[serde(rename = "schedule-delete", rename_all = "camelCase")]
    ScheduleDelete { id: String, schedule_id: String },
    #[serde(rename = "schedule-run", rename_all = "camelCase")]
    ScheduleRun { id: String, schedule_id: String },
    #[serde(rename = "refresh")]
    Refresh { id: String },
    #[serde(rename = "session-options", rename_all = "camelCase")]
    SessionOptions { id: String, target_id: String },
    #[serde(rename = "directories", rename_all = "camelCase")]
    Directories { id: String, target_id: String, path: String },
    #[serde(rename = "session-create", rename_all = "camelCase")]
    SessionCreate { id: String, target_id: String, request_id: String, input: SessionInput },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(tag = "type")]
pub enum ChatServerMessage {
    #[serde(rename = "hello")]
    Hello {
        protocol: u32,
        token: String,
        channels: Vec<ChannelView>,
        schedules: Vec<Schedule>,
        deliveries: Vec<Delivery>,
    },
    #[serde(rename = "sessions")]
    Sessions { sessions: Vec<ChatSession>, targets: Vec<ChatTarget> },
    #[serde(rename = "journal", rename_all = "camelCase")]
    Journal {
        target_id: String,
        session_id: String,
        info: Option<ChatInfo>,
        journal: ChatJournalSnapshot,
    },
    #[serde(rename = "entry", rename_all = "camelCase")]
    Entry { target_id: String, session_id: String, entry: ChatEntry },
    #[serde(rename = "info", rename_all = "camelCase")]
    Info { target_id: String, session_id: String, info: ChatInfo },
    #[serde(rename = "link", rename_all = "camelCase")]
    Link { target_id: String, session_id: String, state: LinkState, message: Option<String> },
    #[serde(rename = "channel")]
    Channel { channel: ChannelView },
    #[serde(rename = "channel-removed", rename_all = "camelCase")]
    ChannelRemoved { channel_id: String },
    #[serde(rename = "message")]
    Message { message: ChannelMessage },
    #[serde(rename = "delivery")]
    Delivery { delivery: Delivery },
    #[serde(rename = "schedule")]
    Schedule { schedule: Schedule },
    #[serde(rename = "schedule-removed", rename_all = "camelCase")]
    ScheduleRemoved { schedule_id: String },
    #[serde(rename = "result")]
    Result {
        id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<Value>,
        #[serde(flatten, default)]
        details: ErrorDetails,
    },
    #[serde(rename = "closed")]
    Closed { reason: ChatCloseReason, message: String },
}

// Compacting ChatJournal --------------------------------------------------------------------

/// Truncate long strings and nested structures in agent-reported JSON values.
pub fn bounded_value(value: Value, depth: usize) -> Value {
    match value {
        Value::String(s) => {
            let count = s.chars().count();
            if count > JOURNAL_MAX_FIELD_CHARS {
                let prefix: String = s.chars().take(JOURNAL_MAX_FIELD_CHARS).collect();
                Value::String(format!(
                    "{prefix}… [{} more characters]",
                    count - JOURNAL_MAX_FIELD_CHARS
                ))
            } else {
                Value::String(s)
            }
        }
        Value::Array(arr) => {
            if depth >= 12 {
                return Value::String("[…]".into());
            }
            Value::Array(arr.into_iter().take(500).map(|v| bounded_value(v, depth + 1)).collect())
        }
        Value::Object(map) => {
            if depth >= 12 {
                return Value::String("[…]".into());
            }
            Value::Object(
                map.into_iter()
                    .take(200)
                    .map(|(k, v)| (k, bounded_value(v, depth + 1)))
                    .collect(),
            )
        }
        other => other,
    }
}

fn json_byte_len<T: Serialize>(v: &T) -> usize {
    serde_json::to_vec(v).map(|b| b.len()).unwrap_or(0)
}

fn is_chunk_update(kind: &str) -> bool {
    matches!(kind, "agent_message_chunk" | "agent_thought_chunk" | "user_message_chunk")
}

fn is_tool_update(kind: &str) -> bool {
    matches!(kind, "tool_call" | "tool_call_update")
}

fn tail_chars(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        s.chars().skip(count - max_chars).collect()
    }
}

fn normalize_acp_update(mut update: Value) -> Value {
    let Some(obj) = update.as_object_mut() else {
        return update;
    };
    let kind = obj.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
    if !is_tool_update(kind) {
        return update;
    }
    let Some(meta) = obj.get_mut("_meta").and_then(Value::as_object_mut) else {
        return update;
    };
    let delta = meta.remove("terminal_output_delta");
    let output = meta.remove("terminal_output");
    let data = [delta, output]
        .into_iter()
        .flatten()
        .find_map(|item| item.get("data").and_then(Value::as_str).map(str::to_string));
    if let Some(chunk) = data {
        let outpost = meta
            .entry("outpost")
            .or_insert_with(|| Value::Object(Map::new()));
        if !outpost.is_object() {
            *outpost = Value::Object(Map::new());
        }
        if let Some(outpost_obj) = outpost.as_object_mut() {
            outpost_obj.insert("output".into(), Value::String(tail_chars(&chunk, JOURNAL_MAX_TOOL_OUTPUT)));
        }
    }
    update
}

fn merge_tool_update(base: &mut Value, next: Value) {
    let (Some(base_obj), Value::Object(mut next_obj)) = (base.as_object_mut(), next) else {
        return;
    };
    let next_meta = next_obj.remove("_meta");
    for (k, v) in next_obj {
        if k == "sessionUpdate" {
            continue;
        }
        base_obj.insert(k, v);
    }
    if let Some(Value::Object(next_meta_obj)) = next_meta {
        let prev_output = base_obj
            .get("_meta")
            .and_then(|m| m.get("outpost"))
            .and_then(|o| o.get("output"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let added_output = next_meta_obj
            .get("outpost")
            .and_then(|o| o.get("output"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let base_meta = base_obj.entry("_meta").or_insert_with(|| Value::Object(Map::new()));
        if !base_meta.is_object() {
            *base_meta = Value::Object(Map::new());
        }
        if let Some(base_meta_obj) = base_meta.as_object_mut() {
            for (k, v) in next_meta_obj {
                base_meta_obj.insert(k, v);
            }
            if let Some(added) = added_output {
                let mut combined = prev_output;
                combined.push_str(&added);
                let tail = tail_chars(&combined, JOURNAL_MAX_TOOL_OUTPUT);
                let outpost = base_meta_obj
                    .entry("outpost")
                    .or_insert_with(|| Value::Object(Map::new()));
                if !outpost.is_object() {
                    *outpost = Value::Object(Map::new());
                }
                if let Some(outpost_obj) = outpost.as_object_mut() {
                    outpost_obj.insert("output".into(), Value::String(tail));
                }
            }
        }
    }
}

/// Ordered, byte-bounded, compacting log shared by `outpost-machine` (`chat-serve`) and `outpost-server` (`ChatLink`).
#[derive(Debug, Clone)]
pub struct ChatJournal {
    entries: VecDeque<ChatEntry>,
    sizes: VecDeque<usize>,
    measured: HashMap<u64, usize>,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
    pub last_seq: u64,
    pub truncated: bool,
    pub version: u64,
}

impl Default for ChatJournal {
    fn default() -> Self {
        Self::with_limits(JOURNAL_MAX_ENTRIES, JOURNAL_MAX_BYTES)
    }
}

impl ChatJournal {
    pub fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            sizes: VecDeque::new(),
            measured: HashMap::new(),
            bytes: 0,
            max_entries,
            max_bytes,
            last_seq: 0,
            truncated: false,
            version: 0,
        }
    }

    pub fn record(&mut self, body: ChatEntryBody, at: String) -> ChatEntry {
        let entry = ChatEntry { seq: self.last_seq + 1, at, body };
        self.apply(entry.clone());
        entry
    }

    /// Viewer side: returns `false` on sequence gap.
    pub fn accept(&mut self, entry: ChatEntry) -> bool {
        if entry.seq != self.last_seq + 1 {
            return false;
        }
        self.apply(entry);
        true
    }

    pub fn load(&mut self, snapshot: ChatJournalSnapshot) {
        self.entries.clear();
        self.sizes.clear();
        self.measured.clear();
        self.bytes = 0;
        self.last_seq = snapshot.last_seq;
        self.truncated = snapshot.truncated;
        for entry in snapshot.entries {
            let size = json_byte_len(&entry);
            self.entries.push_back(entry);
            self.sizes.push_back(size);
            self.bytes += size;
        }
        self.version += 1;
    }

    pub fn snapshot(&self) -> ChatJournalSnapshot {
        ChatJournalSnapshot {
            last_seq: self.last_seq,
            truncated: self.truncated,
            entries: self.entries.iter().cloned().collect(),
        }
    }

    pub fn entries(&self) -> &VecDeque<ChatEntry> {
        &self.entries
    }

    fn apply(&mut self, mut entry: ChatEntry) {
        self.last_seq = entry.seq;
        self.version += 1;
        let merged = match &mut entry.body {
            ChatEntryBody::Update { turn, update } => {
                let norm = normalize_acp_update(std::mem::take(update));
                *update = norm;
                self.try_merge(turn.as_deref(), update)
            }
            _ => false,
        };
        if !merged {
            let size = json_byte_len(&entry);
            self.entries.push_back(entry);
            self.sizes.push_back(size);
            self.bytes += size;
        }
        while (self.entries.len() > self.max_entries || self.bytes > self.max_bytes)
            && self.entries.len() > 1
        {
            if let Some(removed) = self.entries.pop_front() {
                self.measured.remove(&removed.seq);
            }
            if let Some(sz) = self.sizes.pop_front() {
                self.bytes = self.bytes.saturating_sub(sz);
            }
            self.truncated = true;
        }
    }

    fn try_merge(&mut self, turn: Option<&str>, update: &Value) -> bool {
        let kind = update.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");

        // 1) Coalesce adjacent text chunks of same kind/turn/messageId up to 64 KiB.
        if is_chunk_update(kind)
            && update.get("content").and_then(|c| c.get("type")).and_then(Value::as_str) == Some("text")
            && let Some(added) = update.get("content").and_then(|c| c.get("text")).and_then(Value::as_str)
        {
            let next_msg_id = update.get("messageId").and_then(Value::as_str);
            if let Some(last_idx) = self.entries.len().checked_sub(1) {
                let can_merge = match &self.entries[last_idx].body {
                    ChatEntryBody::Update { turn: prev_turn, update: prev_u } => {
                        prev_turn.as_deref() == turn
                            && prev_u.get("sessionUpdate").and_then(Value::as_str) == Some(kind)
                            && prev_u.get("messageId").and_then(Value::as_str) == next_msg_id
                            && prev_u.get("content").and_then(|c| c.get("type")).and_then(Value::as_str)
                                == Some("text")
                            && prev_u
                                .get("content")
                                .and_then(|c| c.get("text"))
                                .and_then(Value::as_str)
                                .is_some_and(|p| p.len() + added.len() <= JOURNAL_MAX_CHUNK_TEXT)
                    }
                    _ => false,
                };
                if can_merge
                    && let ChatEntryBody::Update { update: prev_u, .. } = &mut self.entries[last_idx].body
                    && let Some(prev_text) = prev_u
                        .get("content")
                        .and_then(|c| c.get("text"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                {
                    let mut combined = prev_text;
                    combined.push_str(added);
                    prev_u["content"]["text"] = Value::String(combined);
                    let delta = json_byte_len(&added).saturating_sub(2);
                    self.sizes[last_idx] += delta;
                    self.bytes += delta;
                    return true;
                }
            }
            return false;
        }

        // 2) Merge tool_call / tool_call_update by toolCallId within lookback window.
        if is_tool_update(kind)
            && let Some(tool_id) = update.get("toolCallId").and_then(Value::as_str)
        {
            let start = self.entries.len().saturating_sub(TOOL_MERGE_WINDOW);
            for idx in (start..self.entries.len()).rev() {
                let matches_tool = match &self.entries[idx].body {
                    ChatEntryBody::Update { turn: prev_turn, update: prev_u } => {
                        prev_turn.as_deref() == turn
                            && prev_u
                                .get("sessionUpdate")
                                .and_then(Value::as_str)
                                .is_some_and(is_tool_update)
                            && prev_u.get("toolCallId").and_then(Value::as_str) == Some(tool_id)
                    }
                    _ => false,
                };
                if matches_tool {
                    let seq = self.entries[idx].seq;
                    let update_len = json_byte_len(update);
                    if let ChatEntryBody::Update { update: prev_u, .. } = &mut self.entries[idx].body {
                        merge_tool_update(prev_u, update.clone());
                    }
                    let estimate = self.sizes[idx] + update_len;
                    let baseline = self.measured.get(&seq).copied().unwrap_or(self.sizes[idx]);
                    let new_size = if estimate > 2 * baseline {
                        let exact = json_byte_len(&self.entries[idx]);
                        self.measured.insert(seq, exact);
                        exact
                    } else {
                        estimate
                    };
                    self.bytes = self.bytes + new_size - self.sizes[idx];
                    self.sizes[idx] = new_size;
                    return true;
                }
            }
            return false;
        }

        // 3) Replace latest `plan` or matching `compaction_update` within current turn.
        if matches!(kind, "plan" | "compaction_update") {
            let start = self.entries.len().saturating_sub(TOOL_MERGE_WINDOW);
            for idx in (start..self.entries.len()).rev() {
                match &self.entries[idx].body {
                    ChatEntryBody::Started { turn: t } if Some(t.as_str()) == turn => break,
                    ChatEntryBody::Update { turn: prev_turn, update: prev_u }
                        if prev_turn.as_deref() == turn =>
                    {
                        let same = if kind == "plan" {
                            prev_u.get("sessionUpdate").and_then(Value::as_str) == Some("plan")
                        } else {
                            prev_u.get("sessionUpdate").and_then(Value::as_str)
                                == Some("compaction_update")
                                && prev_u.get("compactionId") == update.get("compactionId")
                        };
                        if same {
                            if let ChatEntryBody::Update { update: prev_u, .. } = &mut self.entries[idx].body {
                                *prev_u = update.clone();
                            }
                            let new_size = json_byte_len(&self.entries[idx]);
                            self.bytes = self.bytes + new_size - self.sizes[idx];
                            self.sizes[idx] = new_size;
                            return true;
                        }
                    }
                    _ => {}
                }
            }
        }
        false
    }
}
