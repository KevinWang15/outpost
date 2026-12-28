//! Unified SQLite (WAL) operational store (`~/.outpost/machine.sqlite`).
//!
//! Replaces ALL legacy machine JSON/NDJSON state files (`installation/machine.json`,
//! `registry.json`, `providers.json`, `proxies.json`, `activity/*.json`, `deliveries/*.json`,
//! `events.ndjson`) with a single ACID WAL database.

use crate::error::{MachineError, MachineResult};
use crate::state::{now_iso, StateDir};
use outpost_protocol::activity::{ActivityObservation, ActivityState, BlockedKind, SessionActivity};
use outpost_protocol::files::SessionFile;
use outpost_protocol::harness::{DriverKind, HarnessId};
use outpost_protocol::machine::{MachineEvent, MachineEvents, TerminalDelivery, TerminalDeliveryState};
use outpost_protocol::provider::{Provider, ProviderApi};
use outpost_protocol::proxy::{Proxy, ProxyType};
use outpost_protocol::session::{DeliveryMode, LaunchSettings, SessionConfig};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const MAX_RETAINED_EVENTS: i64 = 10_000;
const MAX_SEEN_COMPLETIONS: i64 = 64;
const MAX_FINISHED_DELIVERIES: i64 = 50;
const MAX_SESSION_CONVERSATIONS: usize = 200;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS installation (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    mode TEXT NOT NULL CHECK (mode IN ('ssh', 'outbound')),
    generation TEXT NOT NULL,
    socket TEXT,
    server_origin TEXT,
    target_id TEXT,
    credential TEXT,
    installed_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    tool TEXT NOT NULL,
    root_dir TEXT NOT NULL,
    created_at TEXT NOT NULL,
    last_connected_at TEXT,
    storage_json TEXT NOT NULL,
    delivery TEXT NOT NULL CHECK (delivery IN ('auto', 'manual')),
    config_json TEXT NOT NULL,
    active_conversation TEXT
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_sessions_name_lower ON sessions (lower(name));

CREATE TABLE IF NOT EXISTS conversations (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    native_id TEXT NOT NULL,
    tool TEXT NOT NULL,
    started_at TEXT NOT NULL,
    moved_to TEXT,
    UNIQUE(session_id, tool, native_id)
);
CREATE INDEX IF NOT EXISTS idx_conversations_session_seq ON conversations (session_id, seq);

CREATE TABLE IF NOT EXISTS session_creations (
    request_key TEXT PRIMARY KEY,
    fingerprint TEXT NOT NULL,
    session_id TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS providers (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    api TEXT NOT NULL,
    base_url TEXT NOT NULL,
    api_key TEXT NOT NULL,
    model TEXT,
    skip_tls_verify INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_providers_name_lower ON providers (lower(name));

CREATE TABLE IF NOT EXISTS proxies (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    kind TEXT NOT NULL,
    host TEXT NOT NULL,
    port INTEGER NOT NULL,
    tls INTEGER NOT NULL DEFAULT 0,
    username TEXT,
    password TEXT,
    skip_tls_verify INTEGER NOT NULL DEFAULT 0,
    no_proxy_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_proxies_name_lower ON proxies (lower(name));

CREATE TABLE IF NOT EXISTS session_activity (
    session_id TEXT PRIMARY KEY REFERENCES sessions(id) ON DELETE CASCADE,
    state TEXT NOT NULL,
    blocked_kind TEXT,
    progress INTEGER,
    completion_id TEXT,
    detail TEXT,
    observed_at TEXT NOT NULL,
    updated_at TEXT
);

CREATE TABLE IF NOT EXISTS seen_completions (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    completion_id TEXT NOT NULL,
    seen_at TEXT NOT NULL,
    UNIQUE(session_id, completion_id)
);
CREATE INDEX IF NOT EXISTS idx_seen_completions_session ON seen_completions (session_id, seq);

CREATE TABLE IF NOT EXISTS session_deliveries (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    prompt_key TEXT NOT NULL,
    body TEXT NOT NULL,
    state TEXT NOT NULL,
    reply TEXT,
    error TEXT,
    files_json TEXT NOT NULL,
    forced INTEGER NOT NULL DEFAULT 0,
    typed_at INTEGER,
    mark_json TEXT,
    started INTEGER NOT NULL DEFAULT 0,
    finished_at INTEGER,
    idle INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE(session_id, prompt_key)
);
CREATE INDEX IF NOT EXISTS idx_deliveries_session_state ON session_deliveries (session_id, state, seq);

CREATE TABLE IF NOT EXISTS machine_events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    time TEXT NOT NULL,
    kind TEXT NOT NULL,
    session_id TEXT,
    payload_json TEXT NOT NULL
);
"#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallationMode {
    Ssh,
    Outbound,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallationRecord {
    pub mode: InstallationMode,
    pub generation: String,
    pub socket: Option<String>,
    pub server_origin: Option<String>,
    pub target_id: Option<String>,
    pub credential: Option<String>,
    pub installed_at: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredConversation {
    pub id: String,
    pub tool: HarnessId,
    pub started_at: String,
    pub moved_to: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredSession {
    pub id: String,
    pub name: String,
    pub tool: HarnessId,
    pub root_dir: String,
    pub created_at: String,
    pub last_connected_at: Option<String>,
    pub storage: BTreeMap<String, String>,
    pub delivery: DeliveryMode,
    pub config: SessionConfig,
    pub conversation: Option<String>,
    pub conversations: Vec<StoredConversation>,
}

impl StoredSession {
    pub fn primary_storage_home(&self) -> String {
        self.storage.values().next().cloned().unwrap_or_default()
    }

    pub fn current_conversation(&self) -> Option<&StoredConversation> {
        let active = self.conversation.as_deref()?;
        self.conversations.iter().rev().find(|c| c.id == active && c.tool == self.tool)
    }

    pub fn latest_conversation_for(&self, tool: HarnessId) -> Option<&StoredConversation> {
        self.conversations.iter().rev().find(|c| c.tool == tool && c.moved_to.is_none())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreationReceipt {
    pub request_key: String,
    pub fingerprint: String,
    pub session_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptMark {
    pub conversation: String,
    pub offset: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StoredDelivery {
    pub key: String,
    pub text: String,
    pub state: TerminalDeliveryState,
    pub reply: Option<String>,
    pub error: Option<String>,
    pub files: Vec<SessionFile>,
    pub forced: bool,
    pub typed_at: Option<i64>,
    pub mark: Option<TranscriptMark>,
    pub started: bool,
    pub finished_at: Option<i64>,
    pub idle: bool,
}

impl StoredDelivery {
    pub fn to_wire(&self) -> TerminalDelivery {
        TerminalDelivery {
            key: self.key.clone(),
            state: self.state,
            reply: self.reply.clone(),
            error: self.error.clone(),
            files: self.files.clone(),
        }
    }
}

/// Handle to `~/.outpost/machine.sqlite` (WAL).
pub struct MachineDb {
    conn: Connection,
}

impl MachineDb {
    pub fn open(state: &StateDir) -> MachineResult<Self> {
        state.ensure_private()?;
        let db_path = state.db_path();
        let conn = Connection::open(&db_path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600));
        }
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000i64)?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.execute_batch(SCHEMA_SQL)?;
        conn.execute(
            "INSERT OR IGNORE INTO settings(key, value) VALUES ('schema_version', '1')",
            [],
        )?;
        Ok(Self { conn })
    }

    // --------------------------------------------------------------------------------------------
    // Installation / Ownership
    // --------------------------------------------------------------------------------------------

    pub fn get_installation(&self) -> MachineResult<Option<InstallationRecord>> {
        self.conn
            .query_row(
                "SELECT mode, generation, socket, server_origin, target_id, credential, installed_at
                 FROM installation WHERE id = 1",
                [],
                |row| {
                    let mode_s: String = row.get(0)?;
                    let mode = match mode_s.as_str() {
                        "ssh" => InstallationMode::Ssh,
                        "outbound" => InstallationMode::Outbound,
                        _ => return Err(rusqlite::Error::InvalidQuery),
                    };
                    Ok(InstallationRecord {
                        mode,
                        generation: row.get(1)?,
                        socket: row.get(2)?,
                        server_origin: row.get(3)?,
                        target_id: row.get(4)?,
                        credential: row.get(5)?,
                        installed_at: row.get(6)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn set_installation(&mut self, rec: &InstallationRecord) -> MachineResult<()> {
        let mode_s = match rec.mode {
            InstallationMode::Ssh => "ssh",
            InstallationMode::Outbound => "outbound",
        };
        self.conn.execute(
            "INSERT INTO installation (id, mode, generation, socket, server_origin, target_id, credential, installed_at)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
               mode = excluded.mode,
               generation = excluded.generation,
               socket = excluded.socket,
               server_origin = excluded.server_origin,
               target_id = excluded.target_id,
               credential = excluded.credential,
               installed_at = excluded.installed_at",
            params![
                mode_s,
                rec.generation,
                rec.socket,
                rec.server_origin,
                rec.target_id,
                rec.credential,
                rec.installed_at,
            ],
        )?;
        Ok(())
    }

    pub fn clear_installation(&mut self) -> MachineResult<()> {
        self.conn.execute("DELETE FROM installation WHERE id = 1", [])?;
        Ok(())
    }

    // --------------------------------------------------------------------------------------------
    // Sessions & Conversations
    // --------------------------------------------------------------------------------------------

    fn load_conversations(&self, session_id: &str) -> MachineResult<Vec<StoredConversation>> {
        let mut stmt = self.conn.prepare(
            "SELECT native_id, tool, started_at, moved_to
             FROM conversations WHERE session_id = ?1 ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map([session_id], |row| {
            let tool_s: String = row.get(1)?;
            let tool: HarnessId =
                serde_json::from_str(&format!("\"{tool_s}\"")).map_err(|_| rusqlite::Error::InvalidQuery)?;
            Ok(StoredConversation {
                id: row.get(0)?,
                tool,
                started_at: row.get(2)?,
                moved_to: row.get(3)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    fn row_to_session(&self, row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredSession> {
        let id: String = row.get(0)?;
        let name: String = row.get(1)?;
        let tool_s: String = row.get(2)?;
        let tool: HarnessId = serde_json::from_str(&format!("\"{tool_s}\""))
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let root_dir: String = row.get(3)?;
        let created_at: String = row.get(4)?;
        let last_connected_at: Option<String> = row.get(5)?;
        let storage_json: String = row.get(6)?;
        let storage: BTreeMap<String, String> =
            serde_json::from_str(&storage_json).map_err(|_| rusqlite::Error::InvalidQuery)?;
        let delivery_s: String = row.get(7)?;
        let delivery = match delivery_s.as_str() {
            "auto" => DeliveryMode::Auto,
            "manual" => DeliveryMode::Manual,
            _ => return Err(rusqlite::Error::InvalidQuery),
        };
        let config_json: String = row.get(8)?;
        let config: SessionConfig =
            serde_json::from_str(&config_json).map_err(|_| rusqlite::Error::InvalidQuery)?;
        let conversation: Option<String> = row.get(9)?;
        Ok(StoredSession {
            id,
            name,
            tool,
            root_dir,
            created_at,
            last_connected_at,
            storage,
            delivery,
            config,
            conversation,
            conversations: Vec::new(),
        })
    }

    pub fn list_sessions(&self) -> MachineResult<Vec<StoredSession>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, tool, root_dir, created_at, last_connected_at,
                    storage_json, delivery, config_json, active_conversation
             FROM sessions ORDER BY created_at ASC",
        )?;
        let mut sessions = stmt
            .query_map([], |row| self.row_to_session(row))?
            .collect::<Result<Vec<_>, _>>()?;
        for s in &mut sessions {
            s.conversations = self.load_conversations(&s.id)?;
        }
        Ok(sessions)
    }

    pub fn get_session(&self, id: &str) -> MachineResult<Option<StoredSession>> {
        let mut session = self
            .conn
            .query_row(
                "SELECT id, name, tool, root_dir, created_at, last_connected_at,
                        storage_json, delivery, config_json, active_conversation
                 FROM sessions WHERE id = ?1",
                [id],
                |row| self.row_to_session(row),
            )
            .optional()?;
        if let Some(ref mut s) = session {
            s.conversations = self.load_conversations(&s.id)?;
        }
        Ok(session)
    }

    pub fn require_session(&self, id: &str) -> MachineResult<StoredSession> {
        self.get_session(id)?.ok_or_else(|| MachineError::not_found("Session not found"))
    }

    pub fn session_exists(&self, id: &str) -> MachineResult<bool> {
        let found: Option<i64> = self
            .conn
            .query_row("SELECT 1 FROM sessions WHERE id = ?1", [id], |r| r.get(0))
            .optional()?;
        Ok(found.is_some())
    }

    pub fn get_creation_receipt(&self, key: &str) -> MachineResult<Option<CreationReceipt>> {
        self.conn
            .query_row(
                "SELECT request_key, fingerprint, session_id FROM session_creations WHERE request_key = ?1",
                [key],
                |r| {
                    Ok(CreationReceipt {
                        request_key: r.get(0)?,
                        fingerprint: r.get(1)?,
                        session_id: r.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
    }

    pub fn insert_session(
        &mut self,
        session: &StoredSession,
        creation_receipt: Option<&CreationReceipt>,
    ) -> MachineResult<()> {
        let tx = self.conn.transaction()?;
        upsert_session_tx(&tx, session)?;
        if let Some(receipt) = creation_receipt {
            tx.execute(
                "INSERT INTO session_creations (request_key, fingerprint, session_id, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![receipt.request_key, receipt.fingerprint, receipt.session_id, now_iso()],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn save_sessions_atomic(&mut self, sessions: &[StoredSession]) -> MachineResult<()> {
        let tx = self.conn.transaction()?;
        for session in sessions {
            upsert_session_tx(&tx, session)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn touch_session(&mut self, id: &str) -> MachineResult<()> {
        let changed = self.conn.execute(
            "UPDATE sessions SET last_connected_at = ?1 WHERE id = ?2",
            params![now_iso(), id],
        )?;
        if changed == 0 {
            return Err(MachineError::not_found("Session not found"));
        }
        Ok(())
    }

    pub fn delete_session(&mut self, id: &str, reconciled_others: &[StoredSession]) -> MachineResult<()> {
        let tx = self.conn.transaction()?;
        let changed = tx.execute("DELETE FROM sessions WHERE id = ?1", [id])?;
        if changed == 0 {
            return Err(MachineError::not_found("Session not found"));
        }
        for other in reconciled_others {
            upsert_session_tx(&tx, other)?;
        }
        tx.commit()?;
        Ok(())
    }

    // --------------------------------------------------------------------------------------------
    // Providers
    // --------------------------------------------------------------------------------------------

    pub fn list_providers(&self) -> MachineResult<Vec<Provider>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, api, base_url, api_key, model, skip_tls_verify
             FROM providers ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let api_s: String = row.get(2)?;
            let api: ProviderApi = serde_json::from_str(&format!("\"{api_s}\""))
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            let skip: i64 = row.get(6)?;
            Ok(Provider {
                id: row.get(0)?,
                name: row.get(1)?,
                api,
                base_url: row.get(3)?,
                api_key: row.get(4)?,
                model: row.get(5)?,
                skip_tls_verify: skip != 0,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn get_provider(&self, id: &str) -> MachineResult<Option<Provider>> {
        Ok(self.list_providers()?.into_iter().find(|p| p.id == id))
    }

    pub fn upsert_provider(&mut self, provider: &Provider) -> MachineResult<()> {
        let api_s = serde_json::to_string(&provider.api)?;
        let api_s = api_s.trim_matches('"');
        let ts = now_iso();
        self.conn.execute(
            "INSERT INTO providers (id, name, api, base_url, api_key, model, skip_tls_verify, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)
             ON CONFLICT(id) DO UPDATE SET
               name = excluded.name,
               api = excluded.api,
               base_url = excluded.base_url,
               api_key = excluded.api_key,
               model = excluded.model,
               skip_tls_verify = excluded.skip_tls_verify,
               updated_at = excluded.updated_at",
            params![
                provider.id,
                provider.name,
                api_s,
                provider.base_url,
                provider.api_key,
                provider.model,
                i64::from(provider.skip_tls_verify),
                ts,
            ],
        )?;
        Ok(())
    }

    pub fn delete_provider(&mut self, id: &str) -> MachineResult<bool> {
        Ok(self.conn.execute("DELETE FROM providers WHERE id = ?1", [id])? > 0)
    }

    // --------------------------------------------------------------------------------------------
    // Proxies
    // --------------------------------------------------------------------------------------------

    pub fn list_proxies(&self) -> MachineResult<Vec<Proxy>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, kind, host, port, tls, username, password, skip_tls_verify, no_proxy_json
             FROM proxies ORDER BY created_at ASC, id ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let kind_s: String = row.get(2)?;
            let kind = match kind_s.as_str() {
                "http" => ProxyType::Http,
                "socks5" => ProxyType::Socks5,
                _ => return Err(rusqlite::Error::InvalidQuery),
            };
            let port: i64 = row.get(4)?;
            let tls: i64 = row.get(5)?;
            let skip: i64 = row.get(8)?;
            let no_proxy_json: String = row.get(9)?;
            let no_proxy: Vec<String> =
                serde_json::from_str(&no_proxy_json).map_err(|_| rusqlite::Error::InvalidQuery)?;
            Ok(Proxy {
                id: row.get(0)?,
                name: row.get(1)?,
                kind,
                host: row.get(3)?,
                port: port as u16,
                tls: tls != 0,
                username: row.get(6)?,
                password: row.get(7)?,
                skip_tls_verify: skip != 0,
                no_proxy,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn get_proxy(&self, id: &str) -> MachineResult<Option<Proxy>> {
        Ok(self.list_proxies()?.into_iter().find(|p| p.id == id))
    }

    pub fn upsert_proxy(&mut self, proxy: &Proxy) -> MachineResult<()> {
        let kind_s = match proxy.kind {
            ProxyType::Http => "http",
            ProxyType::Socks5 => "socks5",
        };
        let no_proxy_json = serde_json::to_string(&proxy.no_proxy)?;
        let ts = now_iso();
        self.conn.execute(
            "INSERT INTO proxies (id, name, kind, host, port, tls, username, password, skip_tls_verify, no_proxy_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)
             ON CONFLICT(id) DO UPDATE SET
               name = excluded.name,
               kind = excluded.kind,
               host = excluded.host,
               port = excluded.port,
               tls = excluded.tls,
               username = excluded.username,
               password = excluded.password,
               skip_tls_verify = excluded.skip_tls_verify,
               no_proxy_json = excluded.no_proxy_json,
               updated_at = excluded.updated_at",
            params![
                proxy.id,
                proxy.name,
                kind_s,
                proxy.host,
                i64::from(proxy.port),
                i64::from(proxy.tls),
                proxy.username,
                proxy.password,
                i64::from(proxy.skip_tls_verify),
                no_proxy_json,
                ts,
            ],
        )?;
        Ok(())
    }

    pub fn delete_proxy(&mut self, id: &str) -> MachineResult<bool> {
        Ok(self.conn.execute("DELETE FROM proxies WHERE id = ?1", [id])? > 0)
    }

    // --------------------------------------------------------------------------------------------
    // Session Activity & Seen Completions
    // --------------------------------------------------------------------------------------------

    pub fn read_activity(&self, session_id: &str) -> MachineResult<Option<(SessionActivity, Vec<String>)>> {
        let activity = self
            .conn
            .query_row(
                "SELECT state, blocked_kind, progress, completion_id, detail, observed_at, updated_at
                 FROM session_activity WHERE session_id = ?1",
                [session_id],
                |row| {
                    let state_s: String = row.get(0)?;
                    let state: ActivityState = serde_json::from_str(&format!("\"{state_s}\""))
                        .map_err(|_| rusqlite::Error::InvalidQuery)?;
                    let blocked_s: Option<String> = row.get(1)?;
                    let blocked_kind = match blocked_s {
                        Some(s) => Some(
                            serde_json::from_str::<BlockedKind>(&format!("\"{s}\""))
                                .map_err(|_| rusqlite::Error::InvalidQuery)?,
                        ),
                        None => None,
                    };
                    let progress: Option<i64> = row.get(2)?;
                    Ok(SessionActivity {
                        state,
                        blocked_kind,
                        progress: progress.map(|p| p.clamp(0, 100) as u8),
                        completion_id: row.get(3)?,
                        detail: row.get(4)?,
                        observation: ActivityObservation::Current,
                        observed_at: row.get(5)?,
                        updated_at: row.get(6)?,
                    })
                },
            )
            .optional()?;
        let Some(activity) = activity else {
            return Ok(None);
        };
        let mut stmt = self.conn.prepare(
            "SELECT completion_id FROM seen_completions WHERE session_id = ?1 ORDER BY seq ASC",
        )?;
        let seen = stmt
            .query_map([session_id], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Some((activity, seen)))
    }

    pub fn save_activity(
        &mut self,
        session_id: &str,
        activity: &SessionActivity,
        seen: &[String],
    ) -> MachineResult<Option<ActivityState>> {
        let tx = self.conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let prior = tx.query_row(
            "SELECT state, blocked_kind, completion_id FROM session_activity WHERE session_id = ?1",
            [session_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, Option<String>>(2)?)),
        ).optional()?;
        let previous = prior.as_ref().and_then(|(state, _, _)| {
            serde_json::from_value::<ActivityState>(serde_json::Value::String(state.clone())).ok()
        });

        let state_s = serde_json::to_string(&activity.state)?;
        let state_s = state_s.trim_matches('"');
        let blocked_s = match activity.blocked_kind {
            Some(k) => Some(serde_json::to_string(&k)?.trim_matches('"').to_owned()),
            None => None,
        };
        // A new reason or turn is actionable even if the broad state did not change.
        // Avoid flooding the account stream with progress and timestamp updates.
        if prior.as_ref().is_none_or(|(state, kind, completion)| {
            state != state_s || kind != &blocked_s || completion != &activity.completion_id
        }) {
            Self::insert_event(&tx, &MachineEvent::Activity {
                at: now_iso(),
                session: session_id.to_owned(),
                state: activity.state,
                previous,
                blocked_kind: activity.blocked_kind,
                detail: activity.detail.clone(),
            })?;
        }
        tx.execute(
            "INSERT INTO session_activity (session_id, state, blocked_kind, progress, completion_id, detail, observed_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(session_id) DO UPDATE SET
               state = excluded.state,
               blocked_kind = excluded.blocked_kind,
               progress = excluded.progress,
               completion_id = excluded.completion_id,
               detail = excluded.detail,
               observed_at = excluded.observed_at,
               updated_at = excluded.updated_at",
            params![
                session_id,
                state_s,
                blocked_s,
                activity.progress.map(i64::from),
                activity.completion_id,
                activity.detail,
                activity.observed_at,
                activity.updated_at,
            ],
        )?;
        let keep_start = seen.len().saturating_sub(MAX_SEEN_COMPLETIONS as usize);
        let ts = now_iso();
        for cid in &seen[keep_start..] {
            tx.execute(
                "INSERT OR IGNORE INTO seen_completions (session_id, completion_id, seen_at)
                 VALUES (?1, ?2, ?3)",
                params![session_id, cid, ts],
            )?;
        }
        tx.execute(
            "DELETE FROM seen_completions
             WHERE session_id = ?1 AND seq NOT IN (
                 SELECT seq FROM seen_completions WHERE session_id = ?1 ORDER BY seq DESC LIMIT ?2
             )",
            params![session_id, MAX_SEEN_COMPLETIONS],
        )?;
        tx.commit()?;
        Ok(previous)
    }

    // --------------------------------------------------------------------------------------------
    // Session Deliveries
    // --------------------------------------------------------------------------------------------

    pub fn load_deliveries(&self, session_id: &str) -> MachineResult<Vec<StoredDelivery>> {
        let mut stmt = self.conn.prepare(
            "SELECT prompt_key, body, state, reply, error, files_json, forced, typed_at,
                    mark_json, started, finished_at, idle
             FROM session_deliveries WHERE session_id = ?1 ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map([session_id], |row| {
            let state_s: String = row.get(2)?;
            let state: TerminalDeliveryState = serde_json::from_str(&format!("\"{state_s}\""))
                .map_err(|_| rusqlite::Error::InvalidQuery)?;
            let files_json: String = row.get(5)?;
            let files: Vec<SessionFile> =
                serde_json::from_str(&files_json).map_err(|_| rusqlite::Error::InvalidQuery)?;
            let mark_json: Option<String> = row.get(8)?;
            let mark = match mark_json {
                Some(j) => Some(
                    serde_json::from_str::<TranscriptMark>(&j)
                        .map_err(|_| rusqlite::Error::InvalidQuery)?,
                ),
                None => None,
            };
            Ok(StoredDelivery {
                key: row.get(0)?,
                text: row.get(1)?,
                state,
                reply: row.get(3)?,
                error: row.get(4)?,
                files,
                forced: row.get::<_, i64>(6)? != 0,
                typed_at: row.get(7)?,
                mark,
                started: row.get::<_, i64>(9)? != 0,
                finished_at: row.get(10)?,
                idle: row.get::<_, i64>(11)? != 0,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn save_deliveries(
        &mut self,
        session_id: &str,
        items: &[StoredDelivery],
    ) -> MachineResult<()> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM session_deliveries WHERE session_id = ?1", [session_id])?;
        let ts = now_iso();
        // Enforce rolling retention cap on finished deliveries (keep newest 50).
        let finished_count = items
            .iter()
            .filter(|i| matches!(i.state, TerminalDeliveryState::Done | TerminalDeliveryState::Failed))
            .count();
        let mut drop_finished = finished_count.saturating_sub(MAX_FINISHED_DELIVERIES as usize);

        for item in items {
            if matches!(item.state, TerminalDeliveryState::Done | TerminalDeliveryState::Failed)
                && drop_finished > 0
            {
                drop_finished -= 1;
                continue;
            }
            let state_s = serde_json::to_string(&item.state)?;
            let state_s = state_s.trim_matches('"');
            let files_json = serde_json::to_string(&item.files)?;
            let mark_json = match &item.mark {
                Some(m) => Some(serde_json::to_string(m)?),
                None => None,
            };
            tx.execute(
                "INSERT INTO session_deliveries
                 (session_id, prompt_key, body, state, reply, error, files_json, forced,
                  typed_at, mark_json, started, finished_at, idle, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14)",
                params![
                    session_id,
                    item.key,
                    item.text,
                    state_s,
                    item.reply,
                    item.error,
                    files_json,
                    i64::from(item.forced),
                    item.typed_at,
                    mark_json,
                    i64::from(item.started),
                    item.finished_at,
                    i64::from(item.idle),
                    ts,
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    // --------------------------------------------------------------------------------------------
    // Machine Events (Monotonic seq cursor)
    // --------------------------------------------------------------------------------------------

    pub fn record_event(&mut self, event: &MachineEvent) -> MachineResult<i64> {
        Self::insert_event(&self.conn, event)
    }

    fn insert_event(conn: &Connection, event: &MachineEvent) -> MachineResult<i64> {
        let (kind, time, session_id) = match event {
            MachineEvent::Activity { at, session, .. } => ("activity", at.as_str(), Some(session.as_str())),
            MachineEvent::Started { at, session, .. } => ("started", at.as_str(), Some(session.as_str())),
            MachineEvent::Conversation { at, session, .. } => {
                ("conversation", at.as_str(), Some(session.as_str()))
            }
            MachineEvent::Exited { at, session, .. } => ("exited", at.as_str(), Some(session.as_str())),
        };
        let payload_json = serde_json::to_string(event)?;
        conn.execute(
            "INSERT INTO machine_events (time, kind, session_id, payload_json) VALUES (?1, ?2, ?3, ?4)",
            params![time, kind, session_id, payload_json],
        )?;
        let seq = conn.last_insert_rowid();
        if seq % 256 == 0 {
            let _ = conn.execute(
                "DELETE FROM machine_events WHERE seq <= ?1",
                [seq - MAX_RETAINED_EVENTS],
            );
        }
        Ok(seq)
    }

    pub fn latest_event_seq(&self) -> MachineResult<i64> {
        let seq: i64 = self
            .conn
            .query_row("SELECT COALESCE(MAX(seq), 0) FROM machine_events", [], |r| r.get(0))?;
        Ok(seq)
    }

    /// Read events strictly after `after` cursor (`None` returns empty list positioned at tail,
    /// matching Outpost's initial-cursor contract so historical pre-connect events are not replayed).
    pub fn read_events(&self, after: Option<i64>, limit: usize) -> MachineResult<MachineEvents> {
        let latest = self.latest_event_seq()?;
        let Some(after_seq) = after else {
            return Ok(MachineEvents { events: Vec::new(), cursor: latest, more: false });
        };
        let fetch_limit = (limit.clamp(1, 2000) + 1) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT seq, payload_json FROM machine_events WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
        )?;
        let mut rows = stmt
            .query_map(params![after_seq, fetch_limit], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let more = rows.len() > limit.clamp(1, 2000);
        if more {
            rows.pop();
        }
        let mut cursor = after_seq;
        let mut events = Vec::with_capacity(rows.len());
        for (seq, json) in rows {
            cursor = seq;
            if let Ok(ev) = serde_json::from_str::<MachineEvent>(&json) {
                events.push(ev);
            }
        }
        if !more && latest > cursor {
            cursor = latest;
        }
        Ok(MachineEvents { events, cursor, more })
    }
}

fn upsert_session_tx(tx: &Transaction<'_>, session: &StoredSession) -> MachineResult<()> {
    let tool_s = serde_json::to_string(&session.tool)?;
    let tool_s = tool_s.trim_matches('"');
    let delivery_s = match session.delivery {
        DeliveryMode::Auto => "auto",
        DeliveryMode::Manual => "manual",
    };
    let storage_json = serde_json::to_string(&session.storage)?;
    let config_json = serde_json::to_string(&session.config)?;
    tx.execute(
        "INSERT INTO sessions (id, name, tool, root_dir, created_at, last_connected_at,
                               storage_json, delivery, config_json, active_conversation)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(id) DO UPDATE SET
           name = excluded.name,
           tool = excluded.tool,
           root_dir = excluded.root_dir,
           last_connected_at = excluded.last_connected_at,
           storage_json = excluded.storage_json,
           delivery = excluded.delivery,
           config_json = excluded.config_json,
           active_conversation = excluded.active_conversation",
        params![
            session.id,
            session.name,
            tool_s,
            session.root_dir,
            session.created_at,
            session.last_connected_at,
            storage_json,
            delivery_s,
            config_json,
            session.conversation,
        ],
    )?;
    tx.execute("DELETE FROM conversations WHERE session_id = ?1", [&session.id])?;
    let keep_from = session.conversations.len().saturating_sub(MAX_SESSION_CONVERSATIONS);
    for conv in &session.conversations[keep_from..] {
        let conv_tool = serde_json::to_string(&conv.tool)?;
        let conv_tool = conv_tool.trim_matches('"');
        tx.execute(
            "INSERT INTO conversations (session_id, native_id, tool, started_at, moved_to)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![session.id, conv.id, conv_tool, conv.started_at, conv.moved_to],
        )?;
    }
    Ok(())
}

/// Best-effort event recording helper (never fails a session).
pub fn record_event_best_effort(state: &StateDir, event: MachineEvent) {
    if let Ok(mut db) = MachineDb::open(state) {
        let _ = db.record_event(&event);
    }
}

/// Convenience helper for `LaunchSettings` normalization.
pub fn normalize_launch_settings(mut launch: LaunchSettings) -> LaunchSettings {
    launch.instructions = launch.instructions.and_then(|s| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_owned())
    });
    launch.model = launch.model.and_then(|s| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_owned())
    });
    launch.reasoning_effort = launch.reasoning_effort.and_then(|s| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_ascii_lowercase())
    });
    launch.mode = launch.mode.and_then(|s| {
        let t = s.trim();
        (!t.is_empty()).then(|| t.to_owned())
    });
    launch
}

/// Convenience driver kind string.
pub fn driver_kind_name(driver: DriverKind) -> &'static str {
    match driver {
        DriverKind::Terminal => "terminal",
        DriverKind::Chat => "chat",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_sqlite_round_trips_all_tables() {
        let tmp = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(tmp.path().join(".outpost"));
        let mut db = MachineDb::open(&state).unwrap();

        // Installation
        assert!(db.get_installation().unwrap().is_none());
        let inst = InstallationRecord {
            mode: InstallationMode::Ssh,
            generation: uuid::Uuid::new_v4().to_string(),
            socket: Some("run/node-0123456789abcdef0123456789abcdef.sock".into()),
            server_origin: None,
            target_id: None,
            credential: None,
            installed_at: now_iso(),
        };
        db.set_installation(&inst).unwrap();
        assert_eq!(db.get_installation().unwrap().as_ref(), Some(&inst));

        // Providers & Proxies
        let provider = Provider {
            id: "a".repeat(32),
            name: "Anthropic Proxy".into(),
            api: ProviderApi::Anthropic,
            base_url: "https://api.example.com".into(),
            model: Some("claude-sonnet".into()),
            skip_tls_verify: true,
            api_key: "sk-secret".into(),
        };
        db.upsert_provider(&provider).unwrap();
        assert_eq!(db.list_providers().unwrap(), vec![provider.clone()]);

        let proxy = Proxy {
            id: "b".repeat(32),
            name: "Corp Proxy".into(),
            kind: ProxyType::Http,
            host: "proxy.local".into(),
            port: 8080,
            tls: false,
            username: Some("u".into()),
            password: Some("p".into()),
            skip_tls_verify: false,
            no_proxy: vec!["localhost".into(), "10.0.0.0/8".into()],
        };
        db.upsert_proxy(&proxy).unwrap();
        assert_eq!(db.list_proxies().unwrap(), vec![proxy.clone()]);

        // Sessions & Conversations
        let sid = uuid::Uuid::new_v4().to_string();
        let mut storage = BTreeMap::new();
        storage.insert("CLAUDE_CONFIG_DIR".into(), "/home/u/.claude".into());
        let session = StoredSession {
            id: sid.clone(),
            name: "demo".into(),
            tool: HarnessId::Claude,
            root_dir: "/tmp".into(),
            created_at: now_iso(),
            last_connected_at: None,
            storage,
            delivery: DeliveryMode::Auto,
            config: SessionConfig { revision: 1, launch: LaunchSettings::default() },
            conversation: Some("11111111-2222-4333-8444-555555555555".into()),
            conversations: vec![StoredConversation {
                id: "11111111-2222-4333-8444-555555555555".into(),
                tool: HarnessId::Claude,
                started_at: now_iso(),
                moved_to: None,
            }],
        };
        db.insert_session(&session, None).unwrap();
        assert_eq!(db.require_session(&sid).unwrap(), session);

        // Activity & Seen Completions
        let act = SessionActivity {
            state: ActivityState::Finished,
            blocked_kind: None,
            progress: None,
            completion_id: Some("c".repeat(64)),
            detail: Some("Done".into()),
            observation: ActivityObservation::Current,
            observed_at: Some(now_iso()),
            updated_at: Some(now_iso()),
        };
        assert_eq!(db.save_activity(&sid, &act, &["c".repeat(64)]).unwrap(), None);
        let (loaded_act, seen) = db.read_activity(&sid).unwrap().unwrap();
        assert_eq!(loaded_act.state, ActivityState::Finished);
        assert_eq!(seen, vec!["c".repeat(64)]);

        // Repeated observations and progress stay quiet. A new completed turn
        // or blocking reason must survive even within the same broad state.
        let before = db.latest_event_seq().unwrap();
        db.save_activity(&sid, &act, &[]).unwrap();
        let mut next = act.clone();
        next.completion_id = Some("d".repeat(64));
        db.save_activity(&sid, &next, &[]).unwrap();
        next.completion_id = None;
        next.state = ActivityState::Waiting;
        next.blocked_kind = Some(BlockedKind::Permission);
        db.save_activity(&sid, &next, &[]).unwrap();
        next.progress = Some(42);
        db.save_activity(&sid, &next, &[]).unwrap();
        next.blocked_kind = Some(BlockedKind::Question);
        db.save_activity(&sid, &next, &[]).unwrap();
        let events = db.read_events(Some(before), 10).unwrap().events;
        assert_eq!(events.len(), 3);
        assert!(matches!(events[2], MachineEvent::Activity { blocked_kind: Some(BlockedKind::Question), .. }));

        // Events monotonic cursor
        let initial = db.read_events(None, 50).unwrap();
        assert!(initial.events.is_empty());
        let seq1 = db
            .record_event(&MachineEvent::Started {
                at: now_iso(),
                session: sid.clone(),
                driver: DriverKind::Terminal,
            })
            .unwrap();
        let seq2 = db
            .record_event(&MachineEvent::Exited {
                at: now_iso(),
                session: sid.clone(),
                driver: DriverKind::Terminal,
                code: Some(0),
            })
            .unwrap();
        assert!(seq2 > seq1);
        let page1 = db.read_events(Some(initial.cursor), 1).unwrap();
        assert_eq!(page1.events.len(), 1);
        assert!(page1.more);
        let page2 = db.read_events(Some(page1.cursor), 10).unwrap();
        assert_eq!(page2.events.len(), 1);
        assert!(!page2.more);
        assert_eq!(page2.cursor, seq2);

        // Cascading delete cleans up activity/conversations/deliveries
        db.delete_session(&sid, &[]).unwrap();
        assert!(db.get_session(&sid).unwrap().is_none());
        assert!(db.read_activity(&sid).unwrap().is_none());
    }
}
