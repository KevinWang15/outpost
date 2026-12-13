//! Native Activity Log event persistence (`outpost.sqlite:activity_logs` + FTS5 trigram),
//! structured filtered query engine, live broadcast bus, and webhook fan-out sink.

use crate::auth::Owner;
use crate::db::ServerDb;
use crate::error::ServerResult;
use crate::signed::now_iso;
use dashmap::DashMap;
use outpost_protocol::logs::{
    LogDetailValue, LogEvent, LogKind, LogLevel, LogPage, NamedRef, MAX_ACTIVITY_LOGS_PER_USER,
};
use parking_lot::Mutex;
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter};
use std::collections::BTreeMap;
use std::sync::Arc;
use tokio::sync::broadcast;
use uuid::Uuid;

pub type WebhookSink = Arc<dyn Fn(Owner, LogEvent, Option<String>) + Send + Sync>;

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

    fn into_event(self, user_id: &str) -> LogEvent {
        let time = self.time.unwrap_or_else(now_iso);
        // A machine persists the transition timestamp. Replaying its cursor must
        // produce the same ID, even if the machine or session was renamed.
        let id = if self.kind == LogKind::Agent && self.event_type == "status" {
            let key = serde_json::to_vec(&(
                user_id,
                self.machine.as_ref().map(|m| &m.id),
                self.session.as_ref().map(|s| &s.id),
                &time,
                self.details.get("state"),
                self.details.get("blockedKind"),
            ))
            .expect("activity key serializes");
            crate::db::sha256_b64url(&key)
        } else {
            Uuid::new_v4().to_string()
        };
        LogEvent {
            seq: None,
            id,
            time,
            level: self.level,
            kind: self.kind,
            event_type: self.event_type,
            message: self.message,
            machine: self.machine,
            session: self.session,
            details: self.details,
        }
    }

    pub fn level(mut self, level: LogLevel) -> Self {
        self.level = level;
        self
    }

    pub fn time(mut self, time: impl Into<String>) -> Self {
        self.time = Some(time.into());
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

pub fn parse_level(s: &str) -> Option<LogLevel> {
    match s.to_ascii_lowercase().as_str() {
        "info" | "2" => Some(LogLevel::Info),
        "warning" | "warn" | "3" => Some(LogLevel::Warning),
        "error" | "fatal" | "4" | "5" => Some(LogLevel::Error),
        _ => None,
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

pub fn parse_kind(s: &str) -> Option<LogKind> {
    match s.to_ascii_lowercase().as_str() {
        "agent" => Some(LogKind::Agent),
        "message" => Some(LogKind::Message),
        "session" => Some(LogKind::Session),
        "machine" => Some(LogKind::Machine),
        "channel" => Some(LogKind::Channel),
        "schedule" => Some(LogKind::Schedule),
        "terminal" => Some(LogKind::Terminal),
        "webhook" => Some(LogKind::Webhook),
        _ => None,
    }
}

#[derive(Debug, Clone, Default)]
pub struct ActivityFilter {
    pub q: Option<String>,
    pub levels: Vec<LogLevel>,
    pub kinds: Vec<LogKind>,
    pub machine_id: Option<String>,
    pub session_id: Option<String>,
    pub fields: Vec<(String, String)>,
    pub before_seq: Option<i64>,
    pub after_seq: Option<i64>,
    pub limit: u32,
}

impl ActivityFilter {
    /// Whether a live `LogEvent` matches this filter (used for filtered SSE streams).
    pub fn matches_event(&self, event: &LogEvent) -> bool {
        if !self.levels.is_empty() && !self.levels.contains(&event.level) {
            return false;
        }
        if !self.kinds.is_empty() && !self.kinds.contains(&event.kind) {
            return false;
        }
        if let Some(ref mid) = self.machine_id
            && event.machine.as_ref().map(|m| m.id.as_str()) != Some(mid.as_str())
        {
            return false;
        }
        if let Some(ref sid) = self.session_id
            && event.session.as_ref().map(|s| s.id.as_str()) != Some(sid.as_str())
        {
            return false;
        }
        if let Some(ref q) = self.q {
            let needle = q.trim().to_ascii_lowercase();
            if !needle.is_empty() {
                let details_json =
                    serde_json::to_string(&event.details).unwrap_or_default().to_ascii_lowercase();
                if !event.message.to_ascii_lowercase().contains(&needle)
                    && !details_json.contains(&needle)
                {
                    return false;
                }
            }
        }
        if !self.fields.is_empty() && !matches_field_filters(event, &self.fields) {
            return false;
        }
        true
    }
}

fn matches_field_filters(event: &LogEvent, fields: &[(String, String)]) -> bool {
    // Group by key: multiple values for the same key are OR'ed; distinct keys are AND'ed.
    let mut grouped: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (k, v) in fields {
        grouped.entry(k.as_str()).or_default().push(v.as_str());
    }
    for (key, allowed) in grouped {
        let actual: Option<String> = match key {
            "type" => Some(event.event_type.clone()),
            "machine" => event.machine.as_ref().map(|m| m.name.clone()),
            "machineId" => event.machine.as_ref().map(|m| m.id.clone()),
            "session" => event.session.as_ref().map(|s| s.name.clone()),
            "sessionId" => event.session.as_ref().map(|s| s.id.clone()),
            other => event.details.get(other).map(detail_to_string),
        };
        let Some(actual) = actual else {
            return false;
        };
        if !allowed.iter().any(|want| actual.eq_ignore_ascii_case(want)) {
            return false;
        }
    }
    true
}

fn detail_to_string(v: &LogDetailValue) -> String {
    match v {
        LogDetailValue::String(s) => s.clone(),
        LogDetailValue::Number(n) => {
            if n.fract() == 0.0 && n.is_finite() {
                format!("{}", *n as i64)
            } else {
                n.to_string()
            }
        }
        LogDetailValue::Bool(b) => b.to_string(),
        LogDetailValue::Null => String::new(),
    }
}

pub struct ActivityBus {
    db: ServerDb,
    channels: DashMap<String, broadcast::Sender<LogEvent>>,
    webhook_sink: Mutex<Option<WebhookSink>>,
}

impl ActivityBus {
    pub fn new(db: ServerDb) -> Self {
        Self { db, channels: DashMap::new(), webhook_sink: Mutex::new(None) }
    }

    pub fn set_webhook_sink(&self, sink: WebhookSink) {
        *self.webhook_sink.lock() = Some(sink);
    }

    /// A receipt belongs to one authenticated app login, independently of
    /// reading a turn or responding to the agent. Repeated receipts are safe.
    pub async fn presented(&self, owner: Owner, id: String) -> ServerResult<()> {
        self.db.write(move |conn| {
            let found: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM activity_logs a JOIN desktop_logins l ON l.user_id = a.user_id
                 WHERE a.user_id = ?1 AND l.id = ?2 AND a.id = ?3 AND a.kind = 'agent' AND a.event_type = 'status'
                   AND json_extract(a.details_json, '$.state') IN ('waiting', 'finished', 'error'))",
                params![owner.user_id, owner.login_id, id], |r| r.get(0),
            )?;
            if !found {
                return Err(crate::error::ServerError::not_found("Activity unavailable."));
            }
            conn.execute(
                "INSERT OR IGNORE INTO desktop_presentations (login_id, event_id) VALUES (?1, ?2)",
                params![owner.login_id, id],
            )?;
            Ok(())
        }).await
    }

    pub fn subscribe(&self, user_id: &str) -> broadcast::Receiver<LogEvent> {
        self.channels
            .entry(user_id.to_owned())
            .or_insert_with(|| broadcast::channel(512).0)
            .subscribe()
    }

    /// Persist a `LogEvent` into `outpost.sqlite:activity_logs` asynchronously, forward to
    /// configured webhooks, and broadcast it to live subscribers (`/api/desktop/events`, `/api/logs/stream`).
    pub fn record(&self, owner: &Owner, input: LogInput) {
        self.record_except(owner, input, None);
    }

    /// Like [`record`], but skips delivering to `except_webhook` (used for webhook failure/recovery logs).
    pub fn record_except(&self, owner: &Owner, input: LogInput, except_webhook: Option<String>) {
        let owner_clone = owner.clone();
        let user_id = owner.user_id.clone();
        let mut event = input.into_event(&user_id);
        let db = self.db.clone();
        let tx = self.channels.get(&user_id).map(|entry| entry.value().clone());
        let sink = self.webhook_sink.lock().clone();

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
                    let changed = conn.execute(
                        "INSERT INTO activity_logs
                         (id, user_id, time, level, kind, event_type, message, machine_id, machine_name, session_id, session_name, details_json)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12) ON CONFLICT(id) DO NOTHING",
                        params![
                            id, uid, time, level, kind, etype, msg, m_id, m_name, s_id, s_name,
                            details_json
                        ],
                    )?;
                    if changed == 0 {
                        return Ok(None);
                    }
                    let seq = conn.last_insert_rowid();
                    if seq % 256 == 0 {
                        conn.execute(
                            "DELETE FROM activity_logs
                             WHERE user_id = ?1 AND seq NOT IN (
                                 SELECT seq FROM activity_logs WHERE user_id = ?1 ORDER BY seq DESC LIMIT ?2
                             )",
                            params![uid, MAX_ACTIVITY_LOGS_PER_USER as i64],
                        )?;
                    }
                    Ok(Some(seq))
                })
                .await;

            if let Ok(seq) = inserted_seq {
                let Some(seq) = seq else { return };
                event.seq = Some(seq);
            }
            if let Some(sink) = sink {
                sink(owner_clone, event.clone(), except_webhook);
            }
            if let Some(sender) = tx {
                let _ = sender.send(event);
            }
        });
    }

    /// Synchronous persistence helper primarily used in tests when an immediate read follows.
    pub async fn record_sync(&self, owner: &Owner, input: LogInput) -> ServerResult<LogEvent> {
        let user_id = owner.user_id.clone();
        let mut event = input.into_event(&user_id);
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

        let seq = self
            .db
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
                Ok(conn.last_insert_rowid())
            })
            .await?;
        event.seq = Some(seq);
        if let Some(sink) = self.webhook_sink.lock().clone() {
            sink(owner.clone(), event.clone(), None);
        }
        if let Some(sender) = self.channels.get(&user_id).map(|e| e.value().clone()) {
            let _ = sender.send(event.clone());
        }
        Ok(event)
    }

    /// Query `outpost.sqlite:activity_logs` on a pooled read-only WAL connection with FTS5 trigram
    /// search, level/kind/machine/session/field filters, and cursor pagination.
    pub async fn query(&self, user_id: &str, filter: ActivityFilter) -> ServerResult<LogPage> {
        let uid = user_id.to_owned();
        let limit = filter.limit.clamp(1, 500) as usize;
        // Fetch slightly more when structured field filters are applied post-SQL so pagination stays accurate.
        let fetch_limit = if filter.fields.is_empty() { limit + 1 } else { (limit * 4).min(2000) + 1 };

        self.db
            .read(move |conn| {
                let latest_seq: i64 = conn.query_row(
                    "SELECT COALESCE(MAX(seq), 0) FROM activity_logs WHERE user_id = ?1",
                    [&uid],
                    |r| r.get(0),
                )?;

                let mut clauses = vec!["a.user_id = ?".to_owned()];
                let mut binds: Vec<SqlValue> = vec![SqlValue::Text(uid.clone())];
                let mut join_fts = false;

                if !filter.levels.is_empty() {
                    let qs = vec!["?"; filter.levels.len()].join(",");
                    clauses.push(format!("a.level IN ({qs})"));
                    for l in &filter.levels {
                        binds.push(SqlValue::Text(level_str(*l).to_owned()));
                    }
                }
                if !filter.kinds.is_empty() {
                    let qs = vec!["?"; filter.kinds.len()].join(",");
                    clauses.push(format!("a.kind IN ({qs})"));
                    for k in &filter.kinds {
                        binds.push(SqlValue::Text(kind_str(*k).to_owned()));
                    }
                }
                if let Some(ref mid) = filter.machine_id {
                    clauses.push("a.machine_id = ?".to_owned());
                    binds.push(SqlValue::Text(mid.clone()));
                }
                if let Some(ref sid) = filter.session_id {
                    clauses.push("a.session_id = ?".to_owned());
                    binds.push(SqlValue::Text(sid.clone()));
                }
                if let Some(before) = filter.before_seq {
                    clauses.push("a.seq < ?".to_owned());
                    binds.push(SqlValue::Integer(before));
                }
                if let Some(after) = filter.after_seq {
                    clauses.push("a.seq > ?".to_owned());
                    binds.push(SqlValue::Integer(after));
                }
                if let Some(ref raw_q) = filter.q {
                    let trimmed = raw_q.trim();
                    if !trimmed.is_empty() {
                        if trimmed.chars().count() >= 3 {
                            join_fts = true;
                            let escaped = trimmed.replace('"', "\"\"");
                            clauses.push("activity_logs_fts MATCH ?".to_owned());
                            binds.push(SqlValue::Text(format!("\"{escaped}\"")));
                        } else {
                            let lower = trimmed.to_ascii_lowercase();
                            clauses.push(
                                "(instr(lower(a.message), ?) > 0 OR instr(lower(a.details_json), ?) > 0)"
                                    .to_owned(),
                            );
                            binds.push(SqlValue::Text(lower.clone()));
                            binds.push(SqlValue::Text(lower));
                        }
                    }
                }

                let order = if filter.after_seq.is_some() && filter.before_seq.is_none() {
                    "ASC"
                } else {
                    "DESC"
                };
                let from_clause = if join_fts {
                    "activity_logs a JOIN activity_logs_fts ON activity_logs_fts.rowid = a.seq"
                } else {
                    "activity_logs a"
                };
                let sql = format!(
                    "SELECT a.seq, a.id, a.time, a.level, a.kind, a.event_type, a.message,
                            a.machine_id, a.machine_name, a.session_id, a.session_name, a.details_json
                     FROM {from_clause}
                     WHERE {}
                     ORDER BY a.seq {order}
                     LIMIT ?",
                    clauses.join(" AND ")
                );
                binds.push(SqlValue::Integer(fetch_limit as i64));

                let mut stmt = conn.prepare(&sql)?;
                let mut rows = stmt.query(params_from_iter(binds))?;
                let mut events = Vec::new();
                let mut has_more = false;
                while let Some(row) = rows.next()? {
                    let seq: i64 = row.get(0)?;
                    let id: String = row.get(1)?;
                    let time: String = row.get(2)?;
                    let level_s: String = row.get(3)?;
                    let kind_s: String = row.get(4)?;
                    let event_type: String = row.get(5)?;
                    let message: String = row.get(6)?;
                    let m_id: Option<String> = row.get(7)?;
                    let m_name: Option<String> = row.get(8)?;
                    let s_id: Option<String> = row.get(9)?;
                    let s_name: Option<String> = row.get(10)?;
                    let details_json: String = row.get(11)?;

                    let machine = match (m_id, m_name) {
                        (Some(id), Some(name)) => Some(NamedRef { id, name }),
                        _ => None,
                    };
                    let session = match (s_id, s_name) {
                        (Some(id), Some(name)) => Some(NamedRef { id, name }),
                        _ => None,
                    };
                    let details: BTreeMap<String, LogDetailValue> =
                        serde_json::from_str(&details_json).unwrap_or_default();
                    let ev = LogEvent {
                        seq: Some(seq),
                        id,
                        time,
                        level: parse_level(&level_s).unwrap_or(LogLevel::Info),
                        kind: parse_kind(&kind_s).unwrap_or(LogKind::Session),
                        event_type,
                        message,
                        machine,
                        session,
                        details,
                    };
                    if !filter.fields.is_empty() && !matches_field_filters(&ev, &filter.fields) {
                        continue;
                    }
                    if events.len() >= limit {
                        has_more = true;
                        break;
                    }
                    events.push(ev);
                }

                Ok(LogPage { events, has_more, latest_seq })
            })
            .await
    }
}
