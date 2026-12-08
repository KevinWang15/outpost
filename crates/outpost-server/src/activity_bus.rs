//! Native Activity Log event persistence (`outpost.sqlite:activity_logs`) & live broadcast bus.
//!
//! Used by Phase 5 routes & `/api/desktop/events` SSE; extended in Phase 6 with full FTS5 query,
//! `/api/logs/events`, `/api/logs/stream`, `MachineEventLog`, and SSRF-pinned `Webhooks`.

use crate::auth::Owner;
use crate::db::ServerDb;
use crate::signed::now_iso;
use dashmap::DashMap;
use outpost_protocol::logs::{
    LogDetailValue, LogEvent, LogKind, LogLevel, NamedRef, MAX_ACTIVITY_LOGS_PER_USER,
};
use rusqlite::params;
use std::collections::BTreeMap;
use tokio::sync::broadcast;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct LogInput {
    pub level: LogLevel,
    pub kind: LogKind,
    pub event_type: String,
    pub message: String,
    pub machine: Option<NamedRef>,
    pub session: Option<NamedRef>,
    pub details: BTreeMap<String, LogDetailValue>,
    pub time: Option<String>,
}

impl LogInput {
    pub fn info(kind: LogKind, event_type: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            level: LogLevel::Info,
            kind,
            event_type: event_type.into(),
            message: message.into(),
            machine: None,
            session: None,
            details: BTreeMap::new(),
            time: None,
        }
    }

    pub fn level(mut self, level: LogLevel) -> Self {
        self.level = level;
        self
    }

    pub fn machine(mut self, id: impl Into<String>, name: impl Into<String>) -> Self {
        self.machine = Some(NamedRef { id: id.into(), name: name.into() });
        self
    }

    pub fn session(mut self, id: impl Into<String>, name: impl Into<String>) -> Self {
        self.session = Some(NamedRef { id: id.into(), name: name.into() });
        self
    }

    pub fn detail(mut self, key: impl Into<String>, val: impl Into<LogDetailValue>) -> Self {
        self.details.insert(key.into(), val.into());
        self
    }
}

pub fn level_str(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Info => "info",
        LogLevel::Warning => "warning",
        LogLevel::Error => "error",
    }
}

pub fn kind_str(kind: LogKind) -> &'static str {
    match kind {
        LogKind::Agent => "agent",
        LogKind::Message => "message",
        LogKind::Session => "session",
        LogKind::Machine => "machine",
        LogKind::Channel => "channel",
        LogKind::Schedule => "schedule",
        LogKind::Terminal => "terminal",
        LogKind::Webhook => "webhook",
    }
}

pub struct ActivityBus {
    db: ServerDb,
    channels: DashMap<String, broadcast::Sender<LogEvent>>,
}

impl ActivityBus {
    pub fn new(db: ServerDb) -> Self {
        Self { db, channels: DashMap::new() }
    }

    pub fn subscribe(&self, user_id: &str) -> broadcast::Receiver<LogEvent> {
        self.channels
            .entry(user_id.to_owned())
            .or_insert_with(|| broadcast::channel(512).0)
            .subscribe()
    }

    /// Persist a `LogEvent` into `outpost.sqlite:activity_logs` asynchronously and broadcast it
    /// to live subscribers (`/api/desktop/events`, `/api/logs/stream`, webhooks).
    pub fn record(&self, owner: &Owner, input: LogInput) {
        let user_id = owner.user_id.clone();
        let mut event = LogEvent {
            seq: None,
            id: Uuid::new_v4().to_string(),
            time: input.time.unwrap_or_else(now_iso),
            level: input.level,
            kind: input.kind,
            event_type: input.event_type,
            message: input.message,
            machine: input.machine,
            session: input.session,
            details: input.details,
        };
        let db = self.db.clone();
        let tx = self.channels.get(&user_id).map(|entry| entry.value().clone());

        tokio::spawn(async move {
            let details_json =
                serde_json::to_string(&event.details).unwrap_or_else(|_| "{}".to_owned());
            let id = event.id.clone();
            let uid = user_id.clone();
            let time = event.time.clone();
            let level = level_str(event.level).to_owned();
            let kind = kind_str(event.kind).to_owned();
            let etype = event.event_type.clone();
            let msg = event.message.clone();
            let m_id = event.machine.as_ref().map(|m| m.id.clone());
            let m_name = event.machine.as_ref().map(|m| m.name.clone());
            let s_id = event.session.as_ref().map(|s| s.id.clone());
            let s_name = event.session.as_ref().map(|s| s.name.clone());

            let inserted_seq = db
                .write(move |conn| {
                    conn.execute(
                        "INSERT INTO activity_logs
                         (id, user_id, time, level, kind, event_type, message, machine_id, machine_name, session_id, session_name, details_json)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                        params![
                            id, uid, time, level, kind, etype, msg, m_id, m_name, s_id, s_name,
                            details_json
                        ],
                    )?;
                    let seq = conn.last_insert_rowid();
                    // Rolling cap: prune excess rows occasionally to keep disk & FTS5 bounded.
                    if seq % 256 == 0 {
                        conn.execute(
                            "DELETE FROM activity_logs
                             WHERE user_id = ?1 AND seq NOT IN (
                                 SELECT seq FROM activity_logs WHERE user_id = ?1 ORDER BY seq DESC LIMIT ?2
                             )",
                            params![uid, MAX_ACTIVITY_LOGS_PER_USER as i64],
                        )?;
                    }
                    Ok(seq)
                })
                .await;

            if let Ok(seq) = inserted_seq {
                event.seq = Some(seq);
            }
            if let Some(sender) = tx {
                let _ = sender.send(event);
            }
        });
    }
}
