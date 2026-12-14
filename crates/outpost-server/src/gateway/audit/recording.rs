//! One recording per remote attachment. Only display events have payloads.
//! The recording and the corresponding journal event share a transaction.
use super::{Audit, Event, Journal};
use anyhow::{Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use rusqlite::{OpenFlags, OptionalExtension, params};
use serde_json::{Value, json};
use std::{path::Path, time::Instant};
use uuid::Uuid;

pub(super) const STARTS: &str =
    "operation IN ('/api/terminal','/api/gateway/terminal') AND status IS NULL";

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS gateway_recordings (
        id TEXT PRIMARY KEY, target TEXT NOT NULL, session TEXT NOT NULL,
        duration_us INTEGER, reason TEXT, frame_count INTEGER, display_bytes INTEGER
    ) WITHOUT ROWID;
    CREATE TABLE IF NOT EXISTS gateway_frames (
        recording TEXT NOT NULL, seq INTEGER NOT NULL, elapsed_us INTEGER NOT NULL,
        kind TEXT NOT NULL, bytes INTEGER NOT NULL, data BLOB,
        PRIMARY KEY(recording,seq)
    ) WITHOUT ROWID;";

pub(in crate::gateway) enum Frame {
    Output(Bytes),
    Screen(Bytes),
    Input(usize),
}

pub(in crate::gateway) struct Recording {
    event: Event,
    start: Instant,
    identified: bool,
}

impl Recording {
    pub async fn begin(audit: &Audit, event: Event) -> Result<Self> {
        let start = Instant::now();
        let initial = event.clone();
        audit
            .write(move |tx| {
                initial.append(tx)?;
                let n = tx.execute(
                    "INSERT INTO gateway_recordings(id,target,session,frame_count,display_bytes) VALUES (?1,'','',0,0)",
                    [initial.id.to_string()],
                )?;
                ensure!(n == 1, "missing terminal recording");
                Ok(())
            })
            .await?;
        Ok(Self { event, start, identified: false })
    }

    pub async fn identify(&mut self, audit: &Audit, target: String, session: String) -> Result<()> {
        ensure!(!self.identified, "duplicate terminal greeting");
        let id = self.event.id.to_string();
        audit
            .write(move |tx| {
                let n = tx.execute(
                    "UPDATE gateway_recordings SET target=?1,session=?2 WHERE id=?3",
                    params![target, session, id],
                )?;
                ensure!(n == 1, "missing recording");
                Ok(())
            })
            .await?;
        self.identified = true;
        Ok(())
    }

    // A burst already waiting at the Gateway gets one timestamp and one
    // commit. Keep individual frame boundaries and sequence numbers for replay.
    pub async fn push(&self, audit: &Audit, frames: Vec<Frame>) -> Result<()> {
        ensure!(self.identified, "terminal frame before greeting");
        let elapsed = self.start.elapsed().as_micros() as i64;
        let id = self.event.id.to_string();
        // A blocking write may finish after the relay is cancelled. Keep both
        // counters in its transaction, so a later close always sees the same prefix.
        audit
            .write(move |tx| {
                let bytes: usize = frames
                    .iter()
                    .map(|frame| match frame {
                        Frame::Output(b) | Frame::Screen(b) => b.len(),
                        Frame::Input(_) => 0,
                    })
                    .sum();
                let count = frames.len() as u64;
                let last: u64 = tx.query_row(
                    "UPDATE gateway_recordings SET frame_count=frame_count+?2,
                     display_bytes=display_bytes+?3 WHERE id=?1 AND reason IS NULL
                     RETURNING frame_count",
                    params![id, count, bytes],
                    |r| r.get(0),
                )?;
                let first = last - count + 1;
                let mut insert = tx.prepare_cached(
                    "INSERT INTO gateway_frames(recording,seq,elapsed_us,kind,bytes,data)
                     VALUES (?1,?2,?3,?4,?5,?6)",
                )?;
                for (seq, frame) in (first..).zip(frames) {
                    let (kind, bytes, data) = match frame {
                        Frame::Output(b) => ("output", b.len(), Some(b)),
                        Frame::Screen(b) => ("screen", b.len(), Some(b)),
                        Frame::Input(n) => ("input", n, None),
                    };
                    let n =
                        insert.execute(params![id, seq, elapsed, kind, bytes, data.as_deref()])?;
                    ensure!(n == 1, "missing terminal frame");
                }
                Ok(())
            })
            .await
    }

    pub async fn finish(mut self, audit: &Audit, reason: &'static str, status: u16) -> Result<()> {
        let elapsed = self.start.elapsed().as_micros() as i64;
        self.event.status = Some(status);
        audit
            .write(move |tx| {
                self.event.bytes = tx.query_row(
                    "UPDATE gateway_recordings SET duration_us=?1,reason=?2
                     WHERE id=?3 AND reason IS NULL RETURNING display_bytes",
                    params![elapsed, reason, self.event.id.to_string()],
                    |r| r.get(0),
                )?;
                self.event.append(tx)
            })
            .await
    }
}

/// The per-page limit also bounds the read transaction and memory use. A NULL
/// reason means there is no durable end record, even after an unclean restart.
pub(in crate::gateway) fn read_recording(
    path: &Path,
    id: Uuid,
    after: u64,
    overview: bool,
) -> Result<Option<Value>> {
    let mut journal = Journal::open(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let db = journal.conn.transaction()?;
    if !db.table_exists(None, "gateway_recordings")? {
        return Ok(None);
    }
    let id = id.to_string();
    let Some(mut result) = db.query_row(
        "SELECT target,session,duration_us,reason FROM gateway_recordings WHERE id=?1", [&id],
        |row| Ok(json!({"id":id,"targetId":row.get::<_,String>(0)?,"sessionId":row.get::<_,String>(1)?,
            "durationUs":row.get::<_,Option<u64>>(2)?,"reason":row.get::<_,Option<String>>(3)?}))
    ).optional()? else {return Ok(None)};
    // Old read-only archives predate the counters. Never invent a verified
    // total from the remaining frames of a legacy recording.
    if overview && after == 0 && db.column_exists(None, "gateway_recordings", "frame_count")? {
        let (frames, bytes) = db.query_row(
            "SELECT frame_count,display_bytes FROM gateway_recordings WHERE id=?1",
            [&id],
            |r| Ok((r.get::<_, Option<u64>>(0)?, r.get::<_, Option<u64>>(1)?)),
        )?;
        result["frameCount"] = json!(frames);
        result["displayBytes"] = json!(bytes);
    }
    // Snapshot the upper bound for the reviewer. Iterate the activity index
    // separately from the payload so even a long replay uses bounded memory.
    let (last, elapsed) = db
        .query_row(
            "SELECT seq,elapsed_us FROM gateway_frames
        WHERE recording=?1 ORDER BY seq DESC LIMIT 1",
            [&id],
            |r| Ok((r.get::<_, u64>(0)?, r.get::<_, u64>(1)?)),
        )
        .optional()?
        .unwrap_or_default();
    result["lastSeq"] = json!(last);
    result["lastUs"] = json!(elapsed);
    let mut q = db.prepare(if overview {
        "SELECT seq,elapsed_us,kind,CASE WHEN kind='input' THEN bytes ELSE coalesce(length(data),0) END
            FROM gateway_frames
            WHERE recording=?1 AND seq>?2 ORDER BY seq LIMIT 2049"
    } else {
        "SELECT seq,elapsed_us,kind,bytes,data FROM gateway_frames
            WHERE recording=?1 AND seq>?2 ORDER BY seq LIMIT 257"
    })?;
    let mut rows = q.query(params![id, after])?;
    let mut events = Vec::new();
    let mut size = 0;
    let mut more = false;
    while let Some(row) = rows.next()? {
        if events.len() == (if overview { 2048 } else { 256 }) || size >= 1024 * 1024 {
            more = true;
            break;
        }
        let seq = row.get::<_, u64>(0)?;
        let time = row.get::<_, u64>(1)?;
        let kind = row.get::<_, String>(2)?;
        let bytes = row.get::<_, usize>(3)?;
        if overview {
            events.push(json!({"seq":seq,"atUs":time,"kind":kind,"bytes":bytes}));
            continue;
        }
        ensure!(seq == after + events.len() as u64 + 1, "missing recording frame");
        let data = row.get::<_, Option<Vec<u8>>>(4)?;
        let body = match (kind.as_str(), data) {
            ("input", None) => Value::Null,
            ("output", Some(b)) if bytes == b.len() => json!(STANDARD.encode(b)),
            ("screen", Some(b)) if bytes == b.len() => serde_json::from_slice(&b)?,
            _ => anyhow::bail!("invalid recording frame"),
        };
        size += bytes;
        events.push(json!({"seq":seq,"atUs":time,"kind":kind,"bytes":bytes,"data":body}));
    }
    result["frames"] = Value::Array(events);
    result["more"] = json!(more);
    Ok(Some(result))
}
