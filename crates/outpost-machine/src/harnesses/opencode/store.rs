//! A source is one session in the configured OpenCode SQLite store. Its logical
//! path is <database>/<session ID>. No transcript copies are written to disk.
use super::OpenCodeHarness;
use crate::error::{MachineError, MachineResult};
use crate::harnesses::{
    Harness, HistoryBytes, HistoryMessage, HistoryMessageKind, HistoryMessageRole,
    NativeConversation,
};
use crate::stores::{MAX_LINE_BYTES, ScanCache, timestamp_from_value};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const MAX_SNAPSHOT: usize = 256 * 1024 * 1024;

fn open(db: &Path) -> MachineResult<Connection> {
    if !db.is_absolute() || !std::fs::symlink_metadata(db)?.is_file() {
        return Err(MachineError::bad_request("Invalid OpenCode database."));
    }
    let conn = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    conn.busy_timeout(Duration::from_millis(100))?;
    Ok(conn)
}

pub(super) fn sessions(db: &Path) -> MachineResult<Vec<PathBuf>> {
    let conn = open(db)?;
    let mut stmt = conn.prepare("SELECT id FROM session")?;
    let mut out = Vec::new();
    for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let id = row?;
        if OpenCodeHarness.valid_id(&id) {
            out.push(db.join(id));
        }
    }
    Ok(out)
}

pub(super) struct Session {
    pub conversation: NativeConversation,
    pub size: u64,
    pub modified: String,
}

fn source_id<'a>(path: &'a Path, db: &Path) -> MachineResult<&'a str> {
    path.file_name()
        .and_then(|p| p.to_str())
        .filter(|id| OpenCodeHarness.valid_id(id) && db.join(id) == path)
        .ok_or_else(|| MachineError::bad_request("Invalid OpenCode history source."))
}

fn describe(conn: &Connection, db: &Path, id: &str) -> MachineResult<Session> {
    // Compare per-session revisions, not the size/mtime of the shared DB or its WAL.
    let session = conn.query_row(
        "SELECT directory, parent_id, time_created,
                max(time_updated, coalesce((SELECT time_updated FROM message WHERE session_id=s.id
                    ORDER BY time_created DESC, id DESC LIMIT 1), 0)),
                (SELECT count(*) FROM message WHERE session_id=s.id)
         FROM session s WHERE id=?1",
        [id],
        |r| {
            let updated: i64 = r.get(3)?;
            Ok(Session {
                conversation: NativeConversation {
                    id: id.to_owned(),
                    root: r.get(0)?,
                    created: timestamp_from_value(Some(&json!(r.get::<_, i64>(2)?))),
                    updated: timestamp_from_value(Some(&json!(updated))),
                    history: vec![db.join(id)],
                    storage: OpenCodeHarness.storage(db.to_string_lossy().into_owned()),
                    format: "opencode".into(),
                    forked_from: r.get(1)?,
                },
                size: r.get(4)?,
                modified: (i128::from(updated) * 1_000_000).to_string(),
            })
        },
    )?;
    Ok(session)
}

pub(super) fn session(path: &Path, db: &Path, cache: &ScanCache) -> MachineResult<Arc<Session>> {
    let id = source_id(path, db)?;
    let key = format!("opencode\0{}", path.display());
    let result = cache.get_or_insert(&key, || {
        open(db).and_then(|c| describe(&c, db, id)).map(Arc::new)
    });
    result
        .as_ref()
        .as_ref()
        .cloned()
        .map_err(|_| MachineError::not_found("OpenCode session unavailable."))
}

pub(super) fn snapshot(path: &Path) -> MachineResult<HistoryBytes> {
    let db = path
        .parent()
        .ok_or_else(|| MachineError::bad_request("Invalid OpenCode source."))?;
    let id = source_id(path, db)?;
    let mut conn = open(db)?;
    let tx = conn.transaction()?;
    let session = describe(&tx, db, id)?;
    let mut data = Vec::new();
    visit(&tx, id, None, |_, record| {
        serde_json::to_writer(&mut data, &record)?;
        data.push(b'\n');
        if data.len() > MAX_SNAPSHOT {
            return Err(MachineError::payload_too_large(
                "OpenCode history exceeds 256 MiB.",
            ));
        }
        Ok(true)
    })?;
    Ok(HistoryBytes {
        data,
        incomplete: false,
        source_size: session.size,
        modified: session.modified,
    })
}

// rowid is a live insertion cursor only. Durable history positions use deterministic
// message order and the same byte fingerprints as other transcript formats.
pub(super) fn cursor(db: &Path, id: &str) -> MachineResult<u64> {
    Ok(open(db)?.query_row(
        "SELECT coalesce(max(rowid),0) FROM message WHERE session_id=?1",
        [id],
        |r| r.get(0),
    )?)
}

pub(super) fn recent(
    db: &Path,
    id: &str,
    after: u64,
) -> MachineResult<Vec<(u64, Map<String, Value>)>> {
    if !OpenCodeHarness.valid_id(id) {
        return Ok(Vec::new());
    }
    let conn = open(db)?;
    let mut recent = Vec::new();
    let mut bytes = 0;
    visit(&conn, id, Some(after), |seq, record| {
        bytes += record
            .get("message")
            .and_then(|m| m.get("text"))
            .and_then(Value::as_str)
            .map_or(0, str::len);
        recent.push((seq, record));
        Ok(bytes < 2 * 1024 * 1024 && recent.len() < 2000)
    })?;
    recent.reverse();
    Ok(recent)
}

fn visit(
    conn: &Connection,
    id: &str,
    after: Option<u64>,
    mut emit: impl FnMut(u64, Map<String, Value>) -> MachineResult<bool>,
) -> MachineResult<()> {
    let live = after.is_some();
    let order = if live {
        "rowid DESC LIMIT 2000"
    } else {
        "time_created, id"
    };
    let mut messages = conn.prepare(&format!(
        "SELECT rowid, id, time_created, data FROM message
         WHERE session_id=?1 AND rowid>?2 ORDER BY {order}"
    ))?;
    let mut parts = conn
        .prepare("SELECT id, data FROM part WHERE message_id=?1 AND session_id=?2 ORDER BY id")?;
    let mut rows = messages.query(params![id, after.unwrap_or(0)])?;
    while let Some(row) = rows.next()? {
        let seq: u64 = row.get(0)?;
        let message: String = row.get(1)?;
        let Ok(data) = row.get_ref(3)?.as_bytes() else {
            continue;
        };
        let Ok(info) = serde_json::from_slice::<Value>(data) else {
            continue;
        };
        let user = info["role"] == "user";
        if !user && (info["role"] != "assistant" || !info["time"]["completed"].is_number()) {
            continue;
        }
        let mut text = String::new();
        let timestamp = timestamp_from_value(Some(&json!(row.get::<_, i64>(2)?)));
        let turn = if user {
            Some(message.clone())
        } else {
            info["parentID"].as_str().map(str::to_owned)
        };
        // Give every tool output its own bounded history record. A large tool
        // result must not consume the text or other outputs from the same step.
        let mut write = |role, kind, text, identity, done| -> MachineResult<bool> {
            let msg = HistoryMessage::new(
                role,
                text,
                timestamp.clone(),
                turn.clone(),
                kind,
                Some(identity),
            );
            let mut record = Map::new();
            record.insert("message".into(), serde_json::to_value(msg)?);
            record.insert("done".into(), Value::Bool(done));
            emit(seq, record)
        };
        let mut pieces = parts.query(params![message, id])?;
        while let Some(piece) = pieces.next()? {
            let Ok(data) = piece.get_ref(1)?.as_bytes() else {
                continue;
            };
            if data.len() > MAX_LINE_BYTES {
                continue;
            }
            let Ok(part) = serde_json::from_slice::<Value>(data) else {
                continue;
            };
            match part["type"].as_str() {
                Some("text") if part["synthetic"] != true && part["ignored"] != true => {
                    if text.len() < MAX_LINE_BYTES {
                        text.push_str(part["text"].as_str().unwrap_or_default());
                    }
                }
                Some("tool") if !live => {
                    let state = &part["state"];
                    let output = match state["status"].as_str() {
                        Some("completed") => state["output"].as_str(),
                        Some("error") => state["error"].as_str(),
                        _ => None,
                    };
                    if let Some(value) = output.filter(|s| !s.is_empty())
                        && !write(
                            HistoryMessageRole::Tool,
                            HistoryMessageKind::ToolResult,
                            value.to_owned(),
                            piece.get::<_, String>(0)?,
                            false,
                        )?
                    {
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        let done = !user
            && info["error"].is_null()
            && info["summary"] != true
            && matches!(
                info["finish"].as_str(),
                Some("stop" | "length" | "content-filter")
            );
        if text.trim().is_empty() && !done {
            continue;
        }
        let role = if user {
            HistoryMessageRole::User
        } else {
            HistoryMessageRole::Assistant
        };
        let kind = if info["summary"] == true {
            HistoryMessageKind::Summary
        } else {
            HistoryMessageKind::Message
        };
        if !write(role, kind, text, message, done)? {
            break;
        }
    }
    Ok(())
}
