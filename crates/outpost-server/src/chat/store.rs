//! SQLite-backed Chat persistence over `outpost.sqlite` (`channels`, `channel_messages`,
//! `channel_reads`, `channel_cursors`, `deliveries`, `schedules`, `threads`).
//! Eliminates all legacy `chat/*.json` atomic rewrites and `chat/messages/*.jsonl` files.

use crate::db::ServerDb;
use crate::error::ServerResult;
use crate::signed::now_iso;
use outpost_protocol::chat::{
    Channel, ChannelMember, ChannelMessage, ChannelView, Delivery, DeliveryState, MessageAuthor,
    MessageTurnRef, Schedule,
};
use outpost_protocol::files::SessionFile;
use rusqlite::{params, OptionalExtension};
use std::collections::HashMap;

const KEEP_COMPLETED_DELIVERIES: i64 = 300;
const KEEP_THREADS: i64 = 500;

#[derive(Clone)]
pub struct ChatStore {
    db: ServerDb,
}

impl ChatStore {
    pub fn new(db: ServerDb) -> Self {
        Self { db }
    }

    // --------------------------------------------------------------------------------------------
    // Channels, Reads & Member Cursors
    // --------------------------------------------------------------------------------------------

    pub async fn list_channels(&self, user_id: &str) -> ServerResult<Vec<Channel>> {
        let uid = user_id.to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, name, topic, members_json, created_at
                     FROM channels WHERE user_id = ?1 ORDER BY created_at ASC, id ASC",
                )?;
                let mut rows = stmt.query([&uid])?;
                let mut out = Vec::new();
                while let Some(r) = rows.next()? {
                    out.push(row_to_channel(r)?);
                }
                Ok(out)
            })
            .await
    }

    pub async fn list_channel_views(&self, user_id: &str) -> ServerResult<Vec<ChannelView>> {
        let uid = user_id.to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT c.id, c.name, c.topic, c.members_json, c.created_at,
                            r.read_at,
                            (SELECT m.created_at FROM channel_messages m
                             WHERE m.channel_id = c.id ORDER BY m.seq DESC LIMIT 1) AS last_at
                     FROM channels c
                     LEFT JOIN channel_reads r ON r.user_id = c.user_id AND r.channel_id = c.id
                     WHERE c.user_id = ?1
                     ORDER BY c.created_at ASC, c.id ASC",
                )?;
                let mut rows = stmt.query([&uid])?;
                let mut out = Vec::new();
                while let Some(r) = rows.next()? {
                    let ch = row_to_channel(r)?;
                    let read_at: Option<String> = r.get(5)?;
                    let last_at: Option<String> = r.get(6)?;
                    out.push(ChannelView { channel: ch, last_at, read_at });
                }
                Ok(out)
            })
            .await
    }

    pub async fn channel_view(
        &self,
        user_id: &str,
        channel_id: &str,
    ) -> ServerResult<Option<ChannelView>> {
        let uid = user_id.to_owned();
        let cid = channel_id.to_owned();
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT c.id, c.name, c.topic, c.members_json, c.created_at,
                            r.read_at,
                            (SELECT m.created_at FROM channel_messages m
                             WHERE m.channel_id = c.id ORDER BY m.seq DESC LIMIT 1) AS last_at
                     FROM channels c
                     LEFT JOIN channel_reads r ON r.user_id = c.user_id AND r.channel_id = c.id
                     WHERE c.user_id = ?1 AND c.id = ?2",
                    params![uid, cid],
                    |r| {
                        let ch = row_to_channel(r)?;
                        Ok(ChannelView { channel: ch, last_at: r.get(6)?, read_at: r.get(5)? })
                    },
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    pub async fn get_channel(&self, user_id: &str, channel_id: &str) -> ServerResult<Option<Channel>> {
        let uid = user_id.to_owned();
        let cid = channel_id.to_owned();
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT id, name, topic, members_json, created_at
                     FROM channels WHERE user_id = ?1 AND id = ?2",
                    params![uid, cid],
                    row_to_channel,
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    pub async fn upsert_channel(&self, user_id: &str, channel: &Channel) -> ServerResult<()> {
        let uid = user_id.to_owned();
        let ch = channel.clone();
        let now = now_iso();
        self.db
            .write(move |conn| {
                let members_json = serde_json::to_string(&ch.members)?;
                conn.execute(
                    "INSERT INTO channels (id, user_id, name, topic, members_json, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                     ON CONFLICT(id) DO UPDATE SET
                       name = excluded.name,
                       topic = excluded.topic,
                       members_json = excluded.members_json,
                       updated_at = excluded.updated_at",
                    params![ch.id, uid, ch.name, ch.topic, members_json, ch.created_at, now],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn delete_channel(&self, user_id: &str, channel_id: &str) -> ServerResult<bool> {
        let uid = user_id.to_owned();
        let cid = channel_id.to_owned();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "DELETE FROM channels WHERE user_id = ?1 AND id = ?2",
                    params![uid, cid],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    pub async fn mark_read(&self, user_id: &str, channel_id: &str, read_at: &str) -> ServerResult<()> {
        let uid = user_id.to_owned();
        let cid = channel_id.to_owned();
        let at = read_at.to_owned();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO channel_reads (user_id, channel_id, read_at)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(user_id, channel_id) DO UPDATE SET read_at = excluded.read_at",
                    params![uid, cid, at],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn get_cursor(&self, channel_id: &str, member_key: &str) -> ServerResult<Option<String>> {
        let cid = channel_id.to_owned();
        let mk = member_key.to_owned();
        self.db
            .read(move |conn| {
                conn.query_row(
                    "SELECT last_message_id FROM channel_cursors WHERE channel_id = ?1 AND member_key = ?2",
                    params![cid, mk],
                    |r| r.get(0),
                )
                .optional()
                .map_err(Into::into)
            })
            .await
    }

    pub async fn set_cursor(
        &self,
        channel_id: &str,
        member_key: &str,
        last_message_id: &str,
    ) -> ServerResult<()> {
        let cid = channel_id.to_owned();
        let mk = member_key.to_owned();
        let mid = last_message_id.to_owned();
        self.db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO channel_cursors (channel_id, member_key, last_message_id)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(channel_id, member_key) DO UPDATE SET last_message_id = excluded.last_message_id",
                    params![cid, mk, mid],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn delete_cursor(&self, channel_id: &str, member_key: &str) -> ServerResult<()> {
        let cid = channel_id.to_owned();
        let mk = member_key.to_owned();
        self.db
            .write(move |conn| {
                conn.execute(
                    "DELETE FROM channel_cursors WHERE channel_id = ?1 AND member_key = ?2",
                    params![cid, mk],
                )?;
                Ok(())
            })
            .await
    }

    // --------------------------------------------------------------------------------------------
    // Channel Messages (unique partial draft_key dedup + O(log N) indexed pagination)
    // --------------------------------------------------------------------------------------------

    /// Insert a channel message. If `msg.key` matches an existing message in this channel,
    /// returns `Ok(Some(existing_id))` without inserting a duplicate; otherwise returns `Ok(None)`.
    pub async fn append_message_dedup(&self, msg: &ChannelMessage) -> ServerResult<Option<String>> {
        let m = msg.clone();
        self.db
            .write(move |conn| {
                if let Some(ref key) = m.key {
                    let existing: Option<String> = conn
                        .query_row(
                            "SELECT id FROM channel_messages WHERE channel_id = ?1 AND draft_key = ?2",
                            params![m.channel_id, key],
                            |r| r.get(0),
                        )
                        .optional()?;
                    if existing.is_some() {
                        return Ok(existing);
                    }
                }
                let author_json = serde_json::to_string(&m.author)?;
                let files_json = serde_json::to_string(&m.files)?;
                let mentions_json = serde_json::to_string(&m.mentions)?;
                let turn_json = m
                    .turn
                    .as_ref()
                    .map(serde_json::to_string)
                    .transpose()?;
                conn.execute(
                    "INSERT INTO channel_messages
                     (id, channel_id, author_json, text, files_json, mentions_json, root, hop, turn_json, draft_key, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        m.id,
                        m.channel_id,
                        author_json,
                        m.text,
                        files_json,
                        mentions_json,
                        m.root,
                        m.hop as i64,
                        turn_json,
                        m.key,
                        m.at,
                    ],
                )?;
                Ok(None)
            })
            .await
    }

    pub async fn message_page(
        &self,
        channel_id: &str,
        before_id: Option<&str>,
        limit: usize,
    ) -> ServerResult<(Vec<ChannelMessage>, bool)> {
        let cid = channel_id.to_owned();
        let before = before_id.map(ToOwned::to_owned);
        let lim = limit.clamp(1, 500) as i64;
        self.db
            .read(move |conn| {
                let before_seq: Option<i64> = if let Some(ref bid) = before {
                    conn.query_row(
                        "SELECT seq FROM channel_messages WHERE channel_id = ?1 AND id = ?2",
                        params![cid, bid],
                        |r| r.get(0),
                    )
                    .optional()?
                } else {
                    None
                };

                let mut messages = Vec::new();
                if let Some(bseq) = before_seq {
                    let mut stmt = conn.prepare(
                        "SELECT id, channel_id, created_at, author_json, text, mentions_json, root, hop, turn_json, draft_key, files_json
                         FROM channel_messages
                         WHERE channel_id = ?1 AND seq < ?2
                         ORDER BY seq DESC
                         LIMIT ?3",
                    )?;
                    let mut rows = stmt.query(params![cid, bseq, lim + 1])?;
                    while let Some(r) = rows.next()? {
                        messages.push(row_to_message(r)?);
                    }
                } else {
                    let mut stmt = conn.prepare(
                        "SELECT id, channel_id, created_at, author_json, text, mentions_json, root, hop, turn_json, draft_key, files_json
                         FROM channel_messages
                         WHERE channel_id = ?1
                         ORDER BY seq DESC
                         LIMIT ?2",
                    )?;
                    let mut rows = stmt.query(params![cid, lim + 1])?;
                    while let Some(r) = rows.next()? {
                        messages.push(row_to_message(r)?);
                    }
                }

                let more = messages.len() > lim as usize;
                if more {
                    messages.truncate(lim as usize);
                }
                messages.reverse();
                Ok((messages, more))
            })
            .await
    }

    /// Return messages strictly after `after_id` (or the latest 500 messages if `after_id` is `None` or missing).
    pub async fn messages_since(
        &self,
        channel_id: &str,
        after_id: Option<&str>,
    ) -> ServerResult<Vec<ChannelMessage>> {
        let cid = channel_id.to_owned();
        let after = after_id.map(ToOwned::to_owned);
        self.db
            .read(move |conn| {
                let after_seq: Option<i64> = if let Some(ref aid) = after {
                    conn.query_row(
                        "SELECT seq FROM channel_messages WHERE channel_id = ?1 AND id = ?2",
                        params![cid, aid],
                        |r| r.get(0),
                    )
                    .optional()?
                } else {
                    None
                };

                let mut messages = Vec::new();
                if let Some(aseq) = after_seq {
                    let mut stmt = conn.prepare(
                        "SELECT id, channel_id, created_at, author_json, text, mentions_json, root, hop, turn_json, draft_key, files_json
                         FROM channel_messages
                         WHERE channel_id = ?1 AND seq > ?2
                         ORDER BY seq ASC
                         LIMIT 500",
                    )?;
                    let mut rows = stmt.query(params![cid, aseq])?;
                    while let Some(r) = rows.next()? {
                        messages.push(row_to_message(r)?);
                    }
                } else {
                    let mut stmt = conn.prepare(
                        "SELECT id, channel_id, created_at, author_json, text, mentions_json, root, hop, turn_json, draft_key, files_json
                         FROM channel_messages
                         WHERE channel_id = ?1
                         ORDER BY seq DESC
                         LIMIT 500",
                    )?;
                    let mut rows = stmt.query([&cid])?;
                    while let Some(r) = rows.next()? {
                        messages.push(row_to_message(r)?);
                    }
                    messages.reverse();
                }
                Ok(messages)
            })
            .await
    }

    // --------------------------------------------------------------------------------------------
    // Deliveries
    // --------------------------------------------------------------------------------------------

    pub async fn list_deliveries(&self, user_id: &str) -> ServerResult<Vec<Delivery>> {
        self.deliveries(user_id, false).await
    }

    pub async fn active_deliveries(&self, user_id: &str) -> ServerResult<Vec<Delivery>> {
        self.deliveries(user_id, true).await
    }

    async fn deliveries(&self, user_id: &str, active_only: bool) -> ServerResult<Vec<Delivery>> {
        let uid = user_id.to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT delivery_json FROM deliveries WHERE user_id = ?1
                     AND (NOT ?2 OR state IN ('pending', 'sent', 'running')) ORDER BY created_at ASC, id ASC",
                )?;
                let mut rows = stmt.query(params![uid, active_only])?;
                let mut out = Vec::new();
                while let Some(r) = rows.next()? {
                    let raw: String = r.get(0)?;
                    if let Ok(d) = serde_json::from_str::<Delivery>(&raw) {
                        out.push(d);
                    }
                }
                Ok(out)
            })
            .await
    }

    pub async fn insert_delivery(&self, user_id: &str, delivery: &Delivery) -> ServerResult<()> {
        let uid = user_id.to_owned();
        let d = delivery.clone();
        self.db.write(move |conn| insert_delivery(conn, &uid, &d)).await
    }

    /// Apply an event to the current row, never to a snapshot taken before an await.
    /// Only the winning transition can create a reply, in the same commit as completion.
    pub async fn update_delivery(
        &self,
        user_id: &str,
        id: &str,
        reply: Option<Delivery>,
        change: impl FnOnce(&mut Delivery) + Send + 'static,
    ) -> ServerResult<Option<(DeliveryState, Delivery)>> {
        let uid = user_id.to_owned();
        let id = id.to_owned();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                let raw: Option<String> = tx.query_row(
                    "SELECT delivery_json FROM deliveries
                     WHERE user_id = ?1 AND id = ?2 AND state NOT IN ('done', 'failed')",
                    params![uid, id],
                    |row| row.get(0),
                ).optional()?;
                let Some(raw) = raw else { return Ok(None) };
                let mut d: Delivery = serde_json::from_str(&raw)?;
                let before = d.clone();
                change(&mut d);
                if d == before {
                    return Ok(None);
                }
                d.updated_at = now_iso();
                tx.execute(
                    "UPDATE deliveries SET state = ?1, delivery_json = ?2, updated_at = ?3 WHERE id = ?4",
                    params![delivery_state_str(d.state), serde_json::to_string(&d)?, d.updated_at, id],
                )?;
                if matches!(d.state, DeliveryState::Done | DeliveryState::Failed) {
                    if let Some(reply) = reply {
                        insert_delivery(&tx, &uid, &reply)?;
                    }
                    tx.execute(
                        "DELETE FROM deliveries
                         WHERE user_id = ?1 AND state IN ('done', 'failed')
                           AND id NOT IN (
                               SELECT id FROM deliveries
                               WHERE user_id = ?1 AND state IN ('done', 'failed')
                               ORDER BY updated_at DESC, id DESC
                               LIMIT ?2
                           )",
                        params![uid, KEEP_COMPLETED_DELIVERIES],
                    )?;
                }
                tx.commit()?;
                Ok(Some((before.state, d)))
            })
            .await
    }

    // --------------------------------------------------------------------------------------------
    // Schedules & Fired Slots
    // --------------------------------------------------------------------------------------------

    pub async fn list_schedules(
        &self,
        user_id: &str,
    ) -> ServerResult<(Vec<Schedule>, HashMap<String, String>)> {
        let uid = user_id.to_owned();
        self.db
            .read(move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, schedule_json, last_fired_slot FROM schedules WHERE user_id = ?1 ORDER BY created_at ASC, id ASC",
                )?;
                let mut rows = stmt.query([&uid])?;
                let mut list = Vec::new();
                let mut fired = HashMap::new();
                while let Some(r) = rows.next()? {
                    let id: String = r.get(0)?;
                    let raw: String = r.get(1)?;
                    let slot: Option<String> = r.get(2)?;
                    if let Ok(s) = serde_json::from_str::<Schedule>(&raw) {
                        list.push(s);
                        if let Some(sl) = slot {
                            fired.insert(id, sl);
                        }
                    }
                }
                Ok((list, fired))
            })
            .await
    }

    pub async fn save_schedule(
        &self,
        user_id: &str,
        schedule: &Schedule,
        last_fired_slot: Option<&str>,
    ) -> ServerResult<()> {
        let uid = user_id.to_owned();
        let s = schedule.clone();
        let slot = last_fired_slot.map(ToOwned::to_owned);
        let now = now_iso();
        self.db
            .write(move |conn| {
                let json = serde_json::to_string(&s)?;
                conn.execute(
                    "INSERT INTO schedules (id, user_id, name, enabled, target_id, session_id, schedule_json, last_fired_slot, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                     ON CONFLICT(id) DO UPDATE SET
                       name = excluded.name,
                       enabled = excluded.enabled,
                       target_id = excluded.target_id,
                       session_id = excluded.session_id,
                       schedule_json = excluded.schedule_json,
                       last_fired_slot = COALESCE(excluded.last_fired_slot, schedules.last_fired_slot),
                       updated_at = excluded.updated_at",
                    params![
                        s.id,
                        uid,
                        s.name,
                        i32::from(s.enabled),
                        s.target_id,
                        s.session_id,
                        json,
                        slot,
                        s.created_at,
                        now,
                    ],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn set_schedule_fired_slot(
        &self,
        user_id: &str,
        schedule_id: &str,
        slot: &str,
    ) -> ServerResult<()> {
        let uid = user_id.to_owned();
        let sid = schedule_id.to_owned();
        let sl = slot.to_owned();
        self.db
            .write(move |conn| {
                conn.execute(
                    "UPDATE schedules SET last_fired_slot = ?1 WHERE user_id = ?2 AND id = ?3",
                    params![sl, uid, sid],
                )?;
                Ok(())
            })
            .await
    }

    pub async fn delete_schedule(&self, user_id: &str, schedule_id: &str) -> ServerResult<bool> {
        let uid = user_id.to_owned();
        let sid = schedule_id.to_owned();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "DELETE FROM schedules WHERE user_id = ?1 AND id = ?2",
                    params![uid, sid],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    // --------------------------------------------------------------------------------------------
    // Agent Conversation Threads (hop cap enforcement)
    // --------------------------------------------------------------------------------------------

    pub async fn bump_thread_hop(
        &self,
        user_id: &str,
        thread_id: &str,
        max_hops: u32,
    ) -> ServerResult<Option<u32>> {
        let uid = user_id.to_owned();
        let tid = thread_id.to_owned();
        let now = now_iso();
        self.db
            .write(move |conn| {
                let cur: u32 = conn
                    .query_row(
                        "SELECT hops FROM threads WHERE id = ?1 AND user_id = ?2",
                        params![tid, uid],
                        |r| r.get::<_, i64>(0),
                    )
                    .optional()?
                    .map(|v| v.max(0) as u32)
                    .unwrap_or(0);
                let next = cur + 1;
                if next > max_hops {
                    return Ok(None);
                }
                conn.execute(
                    "INSERT INTO threads (id, user_id, hops, updated_at)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(id) DO UPDATE SET hops = excluded.hops, updated_at = excluded.updated_at",
                    params![tid, uid, next as i64, now],
                )?;
                conn.execute(
                    "DELETE FROM threads
                     WHERE user_id = ?1 AND id NOT IN (
                         SELECT id FROM threads WHERE user_id = ?1 ORDER BY updated_at DESC, id DESC LIMIT ?2
                     )",
                    params![uid, KEEP_THREADS],
                )?;
                Ok(Some(next))
            })
            .await
    }
}

fn insert_delivery(conn: &rusqlite::Connection, uid: &str, d: &Delivery) -> ServerResult<()> {
    conn.execute(
        "INSERT INTO deliveries (id, user_id, target_id, session_id, state, delivery_json, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![d.id, uid, d.target_id, d.session_id, delivery_state_str(d.state),
            serde_json::to_string(d)?, d.created_at, d.updated_at],
    )?;
    Ok(())
}

fn delivery_state_str(state: DeliveryState) -> &'static str {
    match state {
        DeliveryState::Pending => "pending",
        DeliveryState::Sent => "sent",
        DeliveryState::Running => "running",
        DeliveryState::Done => "done",
        DeliveryState::Failed => "failed",
    }
}

fn row_to_channel(r: &rusqlite::Row<'_>) -> rusqlite::Result<Channel> {
    let members_json: String = r.get(3)?;
    let members: Vec<ChannelMember> = serde_json::from_str(&members_json).unwrap_or_default();
    Ok(Channel {
        id: r.get(0)?,
        name: r.get(1)?,
        topic: r.get(2)?,
        members,
        created_at: r.get(4)?,
    })
}

fn row_to_message(r: &rusqlite::Row<'_>) -> rusqlite::Result<ChannelMessage> {
    let author_json: String = r.get(3)?;
    let mentions_json: String = r.get(5)?;
    let turn_json: Option<String> = r.get(8)?;
    let files_json: String = r.get(10)?;
    let author: MessageAuthor =
        serde_json::from_str(&author_json).unwrap_or(MessageAuthor::User);
    let mentions: Vec<String> = serde_json::from_str(&mentions_json).unwrap_or_default();
    let turn: Option<MessageTurnRef> =
        turn_json.as_deref().and_then(|s| serde_json::from_str(s).ok());
    let files: Vec<SessionFile> = serde_json::from_str(&files_json).unwrap_or_default();
    Ok(ChannelMessage {
        id: r.get(0)?,
        channel_id: r.get(1)?,
        at: r.get(2)?,
        author,
        text: r.get(4)?,
        mentions,
        root: r.get(6)?,
        hop: r.get::<_, i64>(7)?.max(0) as u32,
        turn,
        key: r.get(9)?,
        files,
    })
}
