//! Unified SQLite (WAL) operational store: `<OUTPOST_DATA_DIR>/outpost.sqlite`.
//!
//! Replaces all legacy server JSON/SQLite/spool files (`accounts.sqlite`, `desktop-logins.sqlite`,
//! `workspace.json`, `machine-enrollments/*.json`, `chat/*.json`, `chat/messages/*.jsonl`,
//! `webhooks.json`, `log-cursors.json`, `logs/*.spool`, `secret`) with one ACID WAL database:
//! - Pool of 4 read-only WAL connections for concurrent non-blocking snapshot reads.
//! - Single serialized writer connection for contention-free writes.
//! - Every DB call executes on `tokio::task::spawn_blocking` so Tokio workers never stall.

use crate::error::{ServerError, ServerResult};
use crate::signed::{now_iso, now_ms};
use outpost_protocol::auth::AccountUser;
use outpost_protocol::error::ErrorField;
use outpost_protocol::session::{
    count_pending_prompts, SessionTodo, SessionTodoInput, SessionTodoPrompt,
};
use outpost_protocol::target::{ExecutionEnvironment, Target};
use outpost_protocol::template::{
    extract_template_variables, SessionTemplate, SessionTemplateInput, MAX_TEMPLATES,
};
use parking_lot::Mutex;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use uuid::Uuid;

const READER_POOL_SIZE: usize = 4;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,
    email TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    password_hash TEXT NOT NULL,
    verified_at TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS web_sessions (
    id TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_web_sessions_user ON web_sessions(user_id);

CREATE TABLE IF NOT EXISTS account_tokens (
    token_hash TEXT PRIMARY KEY,
    user_id TEXT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    purpose TEXT NOT NULL CHECK(purpose IN ('verify', 'reset')),
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_account_tokens_user_purpose ON account_tokens(user_id, purpose);

CREATE TABLE IF NOT EXISTS account_mail_requests (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    email TEXT NOT NULL,
    purpose TEXT NOT NULL CHECK(purpose IN ('verify', 'reset')),
    requested_at INTEGER NOT NULL,
    lease_until INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS desktop_logins (
    id TEXT PRIMARY KEY,
    token_hash TEXT NOT NULL UNIQUE,
    user_id TEXT NOT NULL,
    revision TEXT NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_desktop_logins_user ON desktop_logins(user_id);

CREATE TABLE IF NOT EXISTS targets (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('local', 'ssh', 'wsl', 'outbound')),
    name TEXT NOT NULL,
    target_json TEXT NOT NULL,
    wsl_key TEXT,
    created_at TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_targets_user_name ON targets(user_id, lower(name));
CREATE UNIQUE INDEX IF NOT EXISTS idx_targets_user_local ON targets(user_id) WHERE kind = 'local';
CREATE UNIQUE INDEX IF NOT EXISTS idx_targets_user_wsl ON targets(user_id, wsl_key) WHERE kind = 'wsl';

CREATE TABLE IF NOT EXISTS workspace_meta (
    user_id TEXT PRIMARY KEY,
    local_node_id TEXT,
    seeded INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS machine_enrollments (
    target_id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    secret_hash TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS channels (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    name TEXT NOT NULL,
    topic TEXT NOT NULL DEFAULT '',
    members_json TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_channels_user ON channels(user_id);

CREATE TABLE IF NOT EXISTS channel_messages (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    author_json TEXT NOT NULL,
    text TEXT NOT NULL,
    files_json TEXT NOT NULL DEFAULT '[]',
    mentions_json TEXT NOT NULL DEFAULT '[]',
    root TEXT NOT NULL,
    hop INTEGER NOT NULL DEFAULT 0,
    turn_json TEXT,
    draft_key TEXT,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_channel_messages_channel_seq ON channel_messages(channel_id, seq);
CREATE UNIQUE INDEX IF NOT EXISTS idx_channel_messages_draft ON channel_messages(channel_id, draft_key) WHERE draft_key IS NOT NULL;

CREATE TABLE IF NOT EXISTS channel_reads (
    user_id TEXT NOT NULL,
    channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    read_at TEXT NOT NULL,
    PRIMARY KEY (user_id, channel_id)
);

CREATE TABLE IF NOT EXISTS channel_cursors (
    channel_id TEXT NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
    member_key TEXT NOT NULL,
    last_message_id TEXT NOT NULL,
    PRIMARY KEY (channel_id, member_key)
);

CREATE TABLE IF NOT EXISTS deliveries (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    state TEXT NOT NULL,
    delivery_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_deliveries_user_state ON deliveries(user_id, state);

CREATE TABLE IF NOT EXISTS schedules (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    name TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    target_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    schedule_json TEXT NOT NULL,
    last_fired_slot TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_schedules_user ON schedules(user_id);

CREATE TABLE IF NOT EXISTS threads (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    hops INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS activity_logs (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    id TEXT NOT NULL UNIQUE,
    user_id TEXT NOT NULL,
    time TEXT NOT NULL,
    level TEXT NOT NULL,
    kind TEXT NOT NULL,
    event_type TEXT NOT NULL,
    message TEXT NOT NULL,
    machine_id TEXT,
    machine_name TEXT,
    session_id TEXT,
    session_name TEXT,
    details_json TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX IF NOT EXISTS idx_activity_logs_user_seq ON activity_logs(user_id, seq DESC);
CREATE INDEX IF NOT EXISTS idx_activity_logs_user_level_seq ON activity_logs(user_id, level, seq DESC);
CREATE INDEX IF NOT EXISTS idx_activity_logs_user_kind_seq ON activity_logs(user_id, kind, seq DESC);

-- Foreground delivery belongs to one app login. Seeing a banner never changes the terminal.
CREATE TABLE IF NOT EXISTS desktop_presentations (
    login_id TEXT NOT NULL REFERENCES desktop_logins(id) ON DELETE CASCADE,
    event_id TEXT NOT NULL REFERENCES activity_logs(id) ON DELETE CASCADE,
    PRIMARY KEY (login_id, event_id)
);
CREATE INDEX IF NOT EXISTS idx_desktop_presentations_event ON desktop_presentations(event_id);

CREATE VIRTUAL TABLE IF NOT EXISTS activity_logs_fts USING fts5(
    message,
    details_json,
    content='activity_logs',
    content_rowid='seq',
    tokenize='trigram'
);

CREATE TRIGGER IF NOT EXISTS activity_logs_ai AFTER INSERT ON activity_logs BEGIN
    INSERT INTO activity_logs_fts(rowid, message, details_json)
    VALUES (new.seq, new.message, new.details_json);
END;

CREATE TRIGGER IF NOT EXISTS activity_logs_ad AFTER DELETE ON activity_logs BEGIN
    INSERT INTO activity_logs_fts(activity_logs_fts, rowid, message, details_json)
    VALUES ('delete', old.seq, old.message, old.details_json);
END;

CREATE TABLE IF NOT EXISTS machine_log_cursors (
    user_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    last_event_seq INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (user_id, target_id)
);

CREATE TABLE IF NOT EXISTS webhooks (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    name TEXT NOT NULL,
    url TEXT NOT NULL,
    enabled INTEGER NOT NULL DEFAULT 1,
    kinds_json TEXT NOT NULL,
    level TEXT NOT NULL,
    headers_json TEXT NOT NULL DEFAULT '[]',
    last_status_json TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_webhooks_user ON webhooks(user_id);

CREATE TABLE IF NOT EXISTS session_todos (
    user_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    scratchpad TEXT NOT NULL DEFAULT '',
    prompts_json TEXT NOT NULL DEFAULT '[]',
    updated_at TEXT NOT NULL,
    PRIMARY KEY (user_id, target_id, session_id)
);
CREATE INDEX IF NOT EXISTS idx_session_todos_target ON session_todos(user_id, target_id);

CREATE TABLE IF NOT EXISTS session_templates (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    name TEXT NOT NULL,
    template_json TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_session_templates_user_name ON session_templates(user_id, lower(name));
CREATE INDEX IF NOT EXISTS idx_session_templates_user_updated ON session_templates(user_id, updated_at DESC);
"#;

#[derive(Debug, Clone)]
pub struct StoredUser {
    pub user: AccountUser,
    pub password_hash: String,
}

#[derive(Debug, Clone)]
pub struct StoredWebSession {
    pub id: String,
    pub user: AccountUser,
    pub expires_at: i64,
}

#[derive(Debug, Clone)]
pub struct StoredDesktopLogin {
    pub id: String,
    pub user_id: String,
    pub revision: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone)]
pub struct StoredEnrollment {
    pub target_id: String,
    pub user_id: String,
    pub secret_hash: String,
}

pub fn ensure_private_dir(path: &Path) -> ServerResult<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn configure_conn(conn: &Connection) -> rusqlite::Result<()> {
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "busy_timeout", 5000i64)?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    Ok(())
}

fn target_kind_str(target: &Target) -> &'static str {
    match target {
        Target::Local { .. } => "local",
        Target::Ssh { .. } => "ssh",
        Target::Wsl { .. } => "wsl",
        Target::Outbound { .. } => "outbound",
    }
}

fn target_wsl_key(target: &Target) -> Option<String> {
    match target {
        Target::Wsl { distro, user, .. } => {
            Some(format!("{}\0{}", distro.to_ascii_lowercase(), user.as_deref().unwrap_or("")))
        }
        _ => None,
    }
}

fn target_created_at(target: &Target) -> &str {
    match target {
        Target::Local { created_at, .. }
        | Target::Ssh { created_at, .. }
        | Target::Wsl { created_at, .. }
        | Target::Outbound { created_at, .. } => created_at,
    }
}

fn row_to_user(row: &rusqlite::Row<'_>) -> rusqlite::Result<AccountUser> {
    Ok(AccountUser {
        id: row.get(0)?,
        email: row.get(1)?,
        name: row.get(2)?,
        email_verified_at: row.get(3)?,
        created_at: row.get(4)?,
    })
}

/// Thread-safe handle to `<OUTPOST_DATA_DIR>/outpost.sqlite`.
#[derive(Clone)]
pub struct ServerDb {
    path: PathBuf,
    writer: Arc<Mutex<Connection>>,
    readers: Arc<Vec<Mutex<Connection>>>,
    rr: Arc<AtomicUsize>,
}

impl ServerDb {
    pub fn open(directory: &Path) -> ServerResult<Self> {
        ensure_private_dir(directory)?;
        let path = directory.join("outpost.sqlite");
        let writer = Connection::open(&path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
        }
        configure_conn(&writer)?;
        writer.execute_batch(SCHEMA_SQL)?;
        writer.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('schema_version', '1')",
            [],
        )?;
        let mut raw_secret = [0u8; 32];
        getrandom::fill(&mut raw_secret).expect("OS CSPRNG");
        let secret_hex = hex_lower(&raw_secret);
        writer.execute(
            "INSERT OR IGNORE INTO settings (key, value) VALUES ('connection_secret', ?1)",
            params![secret_hex],
        )?;

        let mut readers = Vec::with_capacity(READER_POOL_SIZE);
        for _ in 0..READER_POOL_SIZE {
            let conn = Connection::open_with_flags(
                &path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            conn.pragma_update(None, "busy_timeout", 5000i64)?;
            conn.pragma_update(None, "query_only", "ON")?;
            readers.push(Mutex::new(conn));
        }

        Ok(Self {
            path,
            writer: Arc::new(Mutex::new(writer)),
            readers: Arc::new(readers),
            rr: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Execute a read-only closure on a pooled WAL reader connection via `spawn_blocking`.
    pub async fn read<F, T>(&self, f: F) -> ServerResult<T>
    where
        F: FnOnce(&Connection) -> ServerResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let idx = self.rr.fetch_add(1, Ordering::Relaxed) % self.readers.len();
        let readers = self.readers.clone();
        tokio::task::spawn_blocking(move || {
            let guard = readers[idx].lock();
            f(&guard)
        })
        .await
        .map_err(|e| ServerError::internal(format!("DB task join error: {e}")))?
    }

    /// Execute a read-write closure on the serialized writer connection via `spawn_blocking`.
    pub async fn write<F, T>(&self, f: F) -> ServerResult<T>
    where
        F: FnOnce(&mut Connection) -> ServerResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let writer = self.writer.clone();
        tokio::task::spawn_blocking(move || {
            let mut guard = writer.lock();
            f(&mut guard)
        })
        .await
        .map_err(|e| ServerError::internal(format!("DB write task join error: {e}")))?
    }

    /// Synchronous read helper (for startup initialization and fast non-blocking checks).
    pub fn read_sync<F, T>(&self, f: F) -> ServerResult<T>
    where
        F: FnOnce(&Connection) -> ServerResult<T>,
    {
        let idx = self.rr.fetch_add(1, Ordering::Relaxed) % self.readers.len();
        let guard = self.readers[idx].lock();
        f(&guard)
    }

    /// Synchronous write helper (for startup initialization / shutdown cleanup).
    pub fn write_sync<F, T>(&self, f: F) -> ServerResult<T>
    where
        F: FnOnce(&mut Connection) -> ServerResult<T>,
    {
        let mut guard = self.writer.lock();
        f(&mut guard)
    }

    pub fn connection_secret(&self) -> ServerResult<String> {
        self.read_sync(|c| {
            let val: String = c.query_row(
                "SELECT value FROM settings WHERE key = 'connection_secret'",
                [],
                |row| row.get(0),
            )?;
            Ok(val)
        })
    }

    pub fn get_setting_sync(&self, key: &str) -> ServerResult<Option<String>> {
        let key = key.to_owned();
        self.read_sync(|c| {
            c.query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
        })
    }

    pub async fn set_setting(&self, key: String, value: String) -> ServerResult<()> {
        self.write(move |c| {
            c.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?;
            Ok(())
        })
        .await
    }

    // --------------------------------------------------------------------------------------------
    // Accounts & Web Sessions (Hosted mode)
    // --------------------------------------------------------------------------------------------

    pub async fn user_by_email(&self, email: String) -> ServerResult<Option<StoredUser>> {
        self.read(move |c| {
            c.query_row(
                "SELECT id, email, name, verified_at, created_at, password_hash FROM users WHERE email = ?1",
                params![email],
                |row| {
                    Ok(StoredUser {
                        user: row_to_user(row)?,
                        password_hash: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
        .await
    }

    pub async fn user_by_id(&self, id: String) -> ServerResult<Option<StoredUser>> {
        self.read(move |c| {
            c.query_row(
                "SELECT id, email, name, verified_at, created_at, password_hash FROM users WHERE id = ?1",
                params![id],
                |row| {
                    Ok(StoredUser {
                        user: row_to_user(row)?,
                        password_hash: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
        .await
    }

    pub fn user_by_id_sync(&self, id: &str) -> ServerResult<Option<StoredUser>> {
        self.read_sync(|c| {
            c.query_row(
                "SELECT id, email, name, verified_at, created_at, password_hash FROM users WHERE id = ?1",
                params![id],
                |row| {
                    Ok(StoredUser {
                        user: row_to_user(row)?,
                        password_hash: row.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
    }

    pub async fn verified_user_ids(&self) -> ServerResult<Vec<String>> {
        self.read(|c| {
            let mut stmt = c.prepare("SELECT id FROM users WHERE verified_at IS NOT NULL")?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .await
    }

    pub async fn create_user(
        &self,
        email: String,
        name: String,
        password_hash: String,
    ) -> ServerResult<AccountUser> {
        self.write(move |c| {
            let tx = c.transaction()?;
            let exists: Option<i64> = tx
                .query_row("SELECT 1 FROM users WHERE email = ?1", params![email], |r| r.get(0))
                .optional()?;
            if exists.is_some() {
                return Err(ServerError::conflict(
                    "This email is already registered. Sign in or reset your password.",
                ));
            }
            let id = Uuid::new_v4().to_string();
            let created_at = now_iso();
            tx.execute(
                "INSERT INTO users (id, email, name, password_hash, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, email, name, password_hash, created_at],
            )?;
            tx.commit()?;
            Ok(AccountUser {
                id,
                email,
                name,
                email_verified_at: None,
                created_at,
            })
        })
        .await
    }

    pub async fn update_user_name(&self, id: String, name: String) -> ServerResult<AccountUser> {
        self.write(move |c| {
            let changed = c.execute("UPDATE users SET name = ?1 WHERE id = ?2", params![name, id])?;
            if changed == 0 {
                return Err(ServerError::not_found("Account not found"));
            }
            let user = c.query_row(
                "SELECT id, email, name, verified_at, created_at FROM users WHERE id = ?1",
                params![id],
                row_to_user,
            )?;
            Ok(user)
        })
        .await
    }

    pub async fn issue_account_token(
        &self,
        user_id: String,
        purpose: &'static str,
        token_hash: String,
        expires_at: i64,
    ) -> ServerResult<()> {
        self.write(move |c| {
            let tx = c.transaction()?;
            tx.execute(
                "DELETE FROM account_tokens WHERE user_id = ?1 AND purpose = ?2",
                params![user_id, purpose],
            )?;
            tx.execute(
                "INSERT INTO account_tokens (token_hash, user_id, purpose, expires_at) VALUES (?1, ?2, ?3, ?4)",
                params![token_hash, user_id, purpose, expires_at],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn consume_account_token(
        &self,
        token_hash: String,
        purpose: &'static str,
        new_password_hash: Option<String>,
    ) -> ServerResult<AccountUser> {
        self.write(move |c| {
            let tx = c.transaction()?;
            let now = now_ms();
            let user_id: Option<String> = tx
                .query_row(
                    "SELECT user_id FROM account_tokens WHERE token_hash = ?1 AND purpose = ?2 AND expires_at > ?3",
                    params![token_hash, purpose, now],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(user_id) = user_id else {
                let kind = if purpose == "verify" { "Verification" } else { "Password reset" };
                return Err(ServerError::bad_request(format!(
                    "{kind} link is invalid or expired. Request a new link."
                )));
            };
            tx.execute("DELETE FROM account_tokens WHERE token_hash = ?1", params![token_hash])?;
            let verified_at = now_iso();
            if purpose == "reset" {
                let hash = new_password_hash
                    .ok_or_else(|| ServerError::internal("Missing new password hash"))?;
                tx.execute(
                    "UPDATE users SET password_hash = ?1, verified_at = COALESCE(verified_at, ?2) WHERE id = ?3",
                    params![hash, verified_at, user_id],
                )?;
                tx.execute("DELETE FROM web_sessions WHERE user_id = ?1", params![user_id])?;
                tx.execute("DELETE FROM account_tokens WHERE user_id = ?1", params![user_id])?;
            } else {
                tx.execute(
                    "UPDATE users SET verified_at = COALESCE(verified_at, ?1) WHERE id = ?2",
                    params![verified_at, user_id],
                )?;
            }
            let user = tx.query_row(
                "SELECT id, email, name, verified_at, created_at FROM users WHERE id = ?1",
                params![user_id],
                row_to_user,
            )?;
            tx.commit()?;
            Ok(user)
        })
        .await
    }

    pub async fn change_password(
        &self,
        user_id: String,
        new_hash: String,
        previous_hash: String,
    ) -> ServerResult<()> {
        self.write(move |c| {
            let tx = c.transaction()?;
            let current: Option<String> = tx
                .query_row("SELECT password_hash FROM users WHERE id = ?1", params![user_id], |r| r.get(0))
                .optional()?;
            if current.as_deref() != Some(previous_hash.as_str()) {
                return Err(ServerError::conflict(
                    "Your password changed. Sign in again before updating it.",
                ));
            }
            tx.execute("UPDATE users SET password_hash = ?1 WHERE id = ?2", params![new_hash, user_id])?;
            tx.execute("DELETE FROM web_sessions WHERE user_id = ?1", params![user_id])?;
            tx.execute("DELETE FROM account_tokens WHERE user_id = ?1", params![user_id])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn insert_web_session(
        &self,
        id: String,
        token_hash: String,
        user_id: String,
        expires_at: i64,
    ) -> ServerResult<()> {
        self.write(move |c| {
            c.execute(
                "INSERT INTO web_sessions (id, token_hash, user_id, expires_at) VALUES (?1, ?2, ?3, ?4)",
                params![id, token_hash, user_id, expires_at],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn find_web_session(&self, token_hash: String) -> ServerResult<Option<StoredWebSession>> {
        self.read(move |c| {
            let now = now_ms();
            c.query_row(
                "SELECT u.id, u.email, u.name, u.verified_at, u.created_at, s.id, s.expires_at
                 FROM web_sessions s JOIN users u ON u.id = s.user_id
                 WHERE s.token_hash = ?1 AND s.expires_at > ?2 AND u.verified_at IS NOT NULL",
                params![token_hash, now],
                |row| {
                    Ok(StoredWebSession {
                        user: row_to_user(row)?,
                        id: row.get(5)?,
                        expires_at: row.get(6)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
        .await
    }

    pub fn web_session_active_sync(&self, user_id: &str, session_id: &str) -> bool {
        let now = now_ms();
        self.read_sync(|c| {
            let ok: Option<i64> = c
                .query_row(
                    "SELECT 1 FROM web_sessions s JOIN users u ON u.id = s.user_id
                     WHERE s.id = ?1 AND s.user_id = ?2 AND s.expires_at > ?3 AND u.verified_at IS NOT NULL",
                    params![session_id, user_id, now],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(ok.is_some())
        })
        .unwrap_or(false)
    }

    pub async fn revoke_web_session(&self, token_hash: String) -> ServerResult<()> {
        self.write(move |c| {
            c.execute("DELETE FROM web_sessions WHERE token_hash = ?1", params![token_hash])?;
            Ok(())
        })
        .await
    }

    pub async fn cleanup_expired_auth(&self) -> ServerResult<()> {
        self.write(|c| {
            let now = now_ms();
            c.execute("DELETE FROM web_sessions WHERE expires_at <= ?1", params![now])?;
            c.execute("DELETE FROM account_tokens WHERE expires_at <= ?1", params![now])?;
            c.execute("DELETE FROM desktop_logins WHERE expires_at <= ?1", params![now])?;
            Ok(())
        })
        .await
    }

    // --------------------------------------------------------------------------------------------
    // Desktop Logins
    // --------------------------------------------------------------------------------------------

    pub async fn insert_desktop_login(
        &self,
        id: String,
        token_hash: String,
        user_id: String,
        revision: String,
        expires_at: i64,
    ) -> ServerResult<()> {
        self.write(move |c| {
            let tx = c.transaction()?;
            let now = now_ms();
            tx.execute("DELETE FROM desktop_logins WHERE expires_at <= ?1", params![now])?;
            tx.execute(
                "DELETE FROM desktop_logins WHERE user_id = ?1 AND revision <> ?2",
                params![user_id, revision],
            )?;
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM desktop_logins WHERE user_id = ?1",
                params![user_id],
                |r| r.get(0),
            )?;
            if count >= 64 {
                return Err(ServerError::too_many_requests(
                    "Too many app logins. Sign out of another device first.",
                ));
            }
            tx.execute(
                "INSERT INTO desktop_logins (id, token_hash, user_id, revision, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, token_hash, user_id, revision, expires_at],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub fn desktop_login_by_token_hash_sync(
        &self,
        token_hash: &str,
    ) -> ServerResult<Option<StoredDesktopLogin>> {
        self.read_sync(|c| {
            c.query_row(
                "SELECT id, user_id, revision, expires_at FROM desktop_logins WHERE token_hash = ?1",
                params![token_hash],
                |row| {
                    Ok(StoredDesktopLogin {
                        id: row.get(0)?,
                        user_id: row.get(1)?,
                        revision: row.get(2)?,
                        expires_at: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
    }

    pub fn desktop_login_by_id_sync(
        &self,
        login_id: &str,
        user_id: &str,
    ) -> ServerResult<Option<StoredDesktopLogin>> {
        self.read_sync(|c| {
            c.query_row(
                "SELECT id, user_id, revision, expires_at FROM desktop_logins WHERE id = ?1 AND user_id = ?2",
                params![login_id, user_id],
                |row| {
                    Ok(StoredDesktopLogin {
                        id: row.get(0)?,
                        user_id: row.get(1)?,
                        revision: row.get(2)?,
                        expires_at: row.get(3)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
    }

    pub async fn revoke_desktop_login(&self, login_id: String, user_id: String) -> ServerResult<()> {
        self.write(move |c| {
            c.execute(
                "DELETE FROM desktop_logins WHERE id = ?1 AND user_id = ?2",
                params![login_id, user_id],
            )?;
            Ok(())
        })
        .await
    }

    // --------------------------------------------------------------------------------------------
    // Workspace Targets & Meta
    // --------------------------------------------------------------------------------------------

    pub async fn list_targets(&self, user_id: String) -> ServerResult<Vec<Target>> {
        self.read(move |c| {
            let mut stmt = c.prepare(
                "SELECT target_json FROM targets WHERE user_id = ?1 ORDER BY rowid ASC",
            )?;
            let jsons = stmt
                .query_map(params![user_id], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut out = Vec::with_capacity(jsons.len());
            for j in jsons {
                out.push(serde_json::from_str(&j)?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_target(&self, user_id: String, target_id: String) -> ServerResult<Target> {
        self.read(move |c| {
            let raw: Option<String> = c
                .query_row(
                    "SELECT target_json FROM targets WHERE user_id = ?1 AND id = ?2",
                    params![user_id, target_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(raw) = raw else {
                return Err(ServerError::not_found("Machine not found"));
            };
            Ok(serde_json::from_str(&raw)?)
        })
        .await
    }

    pub async fn local_node_id(&self, user_id: String, fallback_target_id: String) -> ServerResult<String> {
        self.read(move |c| {
            let stored: Option<Option<String>> = c
                .query_row(
                    "SELECT local_node_id FROM workspace_meta WHERE user_id = ?1",
                    params![user_id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok(stored.flatten().unwrap_or(fallback_target_id))
        })
        .await
    }

    pub async fn add_target(&self, user_id: String, target: Target) -> ServerResult<Target> {
        self.write(move |c| {
            let tx = c.transaction()?;
            let kind = target_kind_str(&target);
            if kind == "local" {
                let has_local: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM targets WHERE user_id = ?1 AND kind = 'local'",
                        params![user_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if has_local.is_some() {
                    return Err(ServerError::conflict(
                        "The local machine is already in your list.",
                    ));
                }
            }
            let wsl_key = target_wsl_key(&target);
            if let Target::Wsl { ref distro, ref user, .. } = target {
                let dup_wsl: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM targets WHERE user_id = ?1 AND kind = 'wsl' AND wsl_key = ?2",
                        params![user_id, wsl_key],
                        |r| r.get(0),
                    )
                    .optional()?;
                if dup_wsl.is_some() {
                    let msg = match user {
                        Some(u) => format!("WSL distribution \"{distro}\" as \"{u}\" is already in your machine list."),
                        None => format!("WSL distribution \"{distro}\" is already in your machine list."),
                    };
                    return Err(ServerError::conflict(msg));
                }
            }
            let dup_id: Option<i64> = tx
                .query_row("SELECT 1 FROM targets WHERE id = ?1", params![target.id()], |r| r.get(0))
                .optional()?;
            if dup_id.is_some() {
                return Err(ServerError::conflict("A machine with this ID already exists"));
            }
            let dup_name: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM targets WHERE user_id = ?1 AND lower(name) = lower(?2)",
                    params![user_id, target.name()],
                    |r| r.get(0),
                )
                .optional()?;
            if dup_name.is_some() {
                return Err(ServerError::conflict("A machine with this name already exists"));
            }
            let json = serde_json::to_string(&target)?;
            tx.execute(
                "INSERT INTO targets (id, user_id, kind, name, target_json, wsl_key, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![target.id(), user_id, kind, target.name(), json, wsl_key, target_created_at(&target)],
            )?;
            tx.execute(
                "INSERT INTO workspace_meta (user_id, seeded) VALUES (?1, 1)
                 ON CONFLICT(user_id) DO UPDATE SET seeded = 1",
                params![user_id],
            )?;
            tx.commit()?;
            Ok(target)
        })
        .await
    }

    pub async fn rename_target(
        &self,
        user_id: String,
        target_id: String,
        new_name: String,
    ) -> ServerResult<Target> {
        self.write(move |c| {
            let tx = c.transaction()?;
            let raw: Option<String> = tx
                .query_row(
                    "SELECT target_json FROM targets WHERE user_id = ?1 AND id = ?2",
                    params![user_id, target_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(raw) = raw else {
                return Err(ServerError::not_found("Machine not found"));
            };
            let dup: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM targets WHERE user_id = ?1 AND id <> ?2 AND lower(name) = lower(?3)",
                    params![user_id, target_id, new_name],
                    |r| r.get(0),
                )
                .optional()?;
            if dup.is_some() {
                return Err(ServerError::conflict("A machine with this name already exists"));
            }
            let mut target: Target = serde_json::from_str(&raw)?;
            match &mut target {
                Target::Local { name, .. }
                | Target::Ssh { name, .. }
                | Target::Wsl { name, .. }
                | Target::Outbound { name, .. } => *name = new_name.clone(),
            }
            let updated_json = serde_json::to_string(&target)?;
            tx.execute(
                "UPDATE targets SET name = ?1, target_json = ?2 WHERE user_id = ?3 AND id = ?4",
                params![new_name, updated_json, user_id, target_id],
            )?;
            tx.commit()?;
            Ok(target)
        })
        .await
    }

    pub async fn set_target_environment(
        &self,
        user_id: String,
        target_id: String,
        env: ExecutionEnvironment,
    ) -> ServerResult<Target> {
        self.write(move |c| {
            let tx = c.transaction()?;
            let raw: Option<String> = tx
                .query_row(
                    "SELECT target_json FROM targets WHERE user_id = ?1 AND id = ?2",
                    params![user_id, target_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(raw) = raw else {
                return Err(ServerError::not_found("Machine not found"));
            };
            let mut target: Target = serde_json::from_str(&raw)?;
            match &mut target {
                Target::Local { environment, .. }
                | Target::Ssh { environment, .. }
                | Target::Wsl { environment, .. }
                | Target::Outbound { environment, .. } => *environment = Some(env),
            }
            let updated_json = serde_json::to_string(&target)?;
            tx.execute(
                "UPDATE targets SET target_json = ?1 WHERE user_id = ?2 AND id = ?3",
                params![updated_json, user_id, target_id],
            )?;
            tx.commit()?;
            Ok(target)
        })
        .await
    }

    pub async fn remove_target(&self, user_id: String, target_id: String) -> ServerResult<()> {
        self.write(move |c| {
            let tx = c.transaction()?;
            let kind: Option<String> = tx
                .query_row(
                    "SELECT kind FROM targets WHERE user_id = ?1 AND id = ?2",
                    params![user_id, target_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(kind) = kind else {
                return Err(ServerError::not_found("Machine not found"));
            };
            if kind == "local" {
                tx.execute(
                    "INSERT INTO workspace_meta (user_id, local_node_id, seeded) VALUES (?1, ?2, 1)
                     ON CONFLICT(user_id) DO UPDATE SET local_node_id = COALESCE(workspace_meta.local_node_id, excluded.local_node_id), seeded = 1",
                    params![user_id, target_id],
                )?;
            }
            tx.execute(
                "DELETE FROM session_todos WHERE user_id = ?1 AND target_id = ?2",
                params![user_id, target_id],
            )?;
            tx.execute(
                "DELETE FROM targets WHERE user_id = ?1 AND id = ?2",
                params![user_id, target_id],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Seed the local machine once on a brand-new local workspace.
    pub fn seed_local_if_new_sync(&self, user_id: &str, raw_hostname: &str) -> ServerResult<Option<Target>> {
        self.write_sync(|c| {
            let tx = c.transaction()?;
            let seeded: Option<i64> = tx
                .query_row(
                    "SELECT seeded FROM workspace_meta WHERE user_id = ?1",
                    params![user_id],
                    |r| r.get(0),
                )
                .optional()?;
            if seeded == Some(1) {
                return Ok(None);
            }
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM targets WHERE user_id = ?1",
                params![user_id],
                |r| r.get(0),
            )?;
            if count > 0 {
                tx.execute(
                    "INSERT INTO workspace_meta (user_id, seeded) VALUES (?1, 1)
                     ON CONFLICT(user_id) DO UPDATE SET seeded = 1",
                    params![user_id],
                )?;
                tx.commit()?;
                return Ok(None);
            }
            let cleaned: String = raw_hostname
                .chars()
                .filter(|&ch| ch >= ' ' && ch != '\x7f')
                .collect::<String>()
                .trim()
                .chars()
                .take(80)
                .collect();
            let name = if cleaned.is_empty() {
                "This computer".to_owned()
            } else {
                cleaned
            };
            let local = Target::Local {
                id: Uuid::new_v4().to_string(),
                name,
                created_at: now_iso(),
                environment: None,
            };
            let json = serde_json::to_string(&local)?;
            tx.execute(
                "INSERT INTO targets (id, user_id, kind, name, target_json, wsl_key, created_at)
                 VALUES (?1, ?2, 'local', ?3, ?4, NULL, ?5)",
                params![local.id(), user_id, local.name(), json, target_created_at(&local)],
            )?;
            tx.execute(
                "INSERT INTO workspace_meta (user_id, seeded) VALUES (?1, 1)
                 ON CONFLICT(user_id) DO UPDATE SET seeded = 1",
                params![user_id],
            )?;
            tx.commit()?;
            Ok(Some(local))
        })
    }

    // --------------------------------------------------------------------------------------------
    // Outbound Machine Enrollments
    // --------------------------------------------------------------------------------------------

    pub async fn get_enrollment(&self, target_id: String) -> ServerResult<Option<StoredEnrollment>> {
        self.read(move |c| {
            c.query_row(
                "SELECT target_id, user_id, secret_hash FROM machine_enrollments WHERE target_id = ?1",
                params![target_id],
                |row| {
                    Ok(StoredEnrollment {
                        target_id: row.get(0)?,
                        user_id: row.get(1)?,
                        secret_hash: row.get(2)?,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
        .await
    }

    pub async fn set_enrollment(&self, rec: StoredEnrollment) -> ServerResult<()> {
        self.write(move |c| {
            c.execute(
                "INSERT INTO machine_enrollments (target_id, user_id, secret_hash, created_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(target_id) DO UPDATE SET user_id = excluded.user_id, secret_hash = excluded.secret_hash, created_at = excluded.created_at",
                params![rec.target_id, rec.user_id, rec.secret_hash, now_iso()],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn delete_enrollment(&self, target_id: String) -> ServerResult<()> {
        self.write(move |c| {
            c.execute("DELETE FROM machine_enrollments WHERE target_id = ?1", params![target_id])?;
            Ok(())
        })
        .await
    }

    // -------------------------------------------------------------------------
    // Session TODO (per-session scratch pad + pending prompts)
    // -------------------------------------------------------------------------

    pub async fn get_session_todo(
        &self,
        user_id: String,
        target_id: String,
        session_id: String,
    ) -> ServerResult<SessionTodo> {
        self.read(move |c| {
            let row: Option<(String, String, String)> = c
                .query_row(
                    "SELECT scratchpad, prompts_json, updated_at
                     FROM session_todos
                     WHERE user_id = ?1 AND target_id = ?2 AND session_id = ?3",
                    params![user_id, target_id, session_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((scratchpad, prompts_json, updated_at)) = row else {
                return Ok(SessionTodo::default());
            };
            let prompts: Vec<SessionTodoPrompt> =
                serde_json::from_str(&prompts_json).unwrap_or_default();
            Ok(SessionTodo {
                scratchpad,
                prompts,
                updated_at: Some(updated_at),
            })
        })
        .await
    }

    pub async fn put_session_todo(
        &self,
        user_id: String,
        target_id: String,
        session_id: String,
        input: SessionTodoInput,
    ) -> ServerResult<SessionTodo> {
        input.validate().map_err(ServerError::from)?;
        self.write(move |c| {
            if input.scratchpad.is_empty() && input.prompts.is_empty() {
                c.execute(
                    "DELETE FROM session_todos WHERE user_id = ?1 AND target_id = ?2 AND session_id = ?3",
                    params![user_id, target_id, session_id],
                )?;
                return Ok(SessionTodo::default());
            }
            let prompts_json = serde_json::to_string(&input.prompts)?;
            let updated_at = now_iso();
            c.execute(
                "INSERT INTO session_todos (user_id, target_id, session_id, scratchpad, prompts_json, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT(user_id, target_id, session_id) DO UPDATE SET
                    scratchpad = excluded.scratchpad,
                    prompts_json = excluded.prompts_json,
                    updated_at = excluded.updated_at",
                params![user_id, target_id, session_id, input.scratchpad, prompts_json, updated_at],
            )?;
            Ok(SessionTodo {
                scratchpad: input.scratchpad,
                prompts: input.prompts,
                updated_at: Some(updated_at),
            })
        })
        .await
    }

    pub async fn delete_session_todo(
        &self,
        user_id: String,
        target_id: String,
        session_id: String,
    ) -> ServerResult<()> {
        self.write(move |c| {
            c.execute(
                "DELETE FROM session_todos WHERE user_id = ?1 AND target_id = ?2 AND session_id = ?3",
                params![user_id, target_id, session_id],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn pending_prompt_counts(
        &self,
        user_id: String,
        target_id: Option<String>,
    ) -> ServerResult<HashMap<(String, String), u32>> {
        self.read(move |c| {
            let mut out = HashMap::new();
            let mut collect = |tid: String, sid: String, prompts_json: String| {
                let prompts: Vec<SessionTodoPrompt> =
                    serde_json::from_str(&prompts_json).unwrap_or_default();
                let count = count_pending_prompts(&prompts);
                if count > 0 {
                    out.insert((tid, sid), count);
                }
            };
            if let Some(tid) = target_id {
                let mut stmt = c.prepare(
                    "SELECT target_id, session_id, prompts_json
                     FROM session_todos
                     WHERE user_id = ?1 AND target_id = ?2",
                )?;
                let rows = stmt.query_map(params![user_id, tid], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
                })?;
                for row in rows {
                    let (t, s, json) = row?;
                    collect(t, s, json);
                }
            } else {
                let mut stmt = c.prepare(
                    "SELECT target_id, session_id, prompts_json
                     FROM session_todos
                     WHERE user_id = ?1",
                )?;
                let rows = stmt.query_map(params![user_id], |r| {
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
                })?;
                for row in rows {
                    let (t, s, json) = row?;
                    collect(t, s, json);
                }
            }
            Ok(out)
        })
        .await
    }

    pub async fn pending_prompt_count(
        &self,
        user_id: String,
        target_id: String,
        session_id: String,
    ) -> ServerResult<u32> {
        self.read(move |c| {
            let prompts_json: Option<String> = c
                .query_row(
                    "SELECT prompts_json
                     FROM session_todos
                     WHERE user_id = ?1 AND target_id = ?2 AND session_id = ?3",
                    params![user_id, target_id, session_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(prompts_json) = prompts_json else {
                return Ok(0);
            };
            let prompts: Vec<SessionTodoPrompt> =
                serde_json::from_str(&prompts_json).unwrap_or_default();
            Ok(count_pending_prompts(&prompts))
        })
        .await
    }

    // -------------------------------------------------------------------------
    // Session Templates (reusable New Session templates with Liquid variables)
    // -------------------------------------------------------------------------

    pub async fn list_session_templates(&self, user_id: String) -> ServerResult<Vec<SessionTemplate>> {
        self.read(move |c| {
            let mut stmt = c.prepare(
                "SELECT template_json
                 FROM session_templates
                 WHERE user_id = ?1
                 ORDER BY updated_at DESC, name COLLATE NOCASE ASC",
            )?;
            let rows = stmt.query_map(params![user_id], |r| r.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                let raw = row?;
                let mut tpl: SessionTemplate = serde_json::from_str(&raw)?;
                // Always keep auto-resolved variable metadata in sync with the current parser.
                tpl.variables = extract_template_variables(&tpl.fields);
                out.push(tpl);
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_session_template(
        &self,
        user_id: String,
        template_id: String,
    ) -> ServerResult<Option<SessionTemplate>> {
        self.read(move |c| {
            let raw: Option<String> = c
                .query_row(
                    "SELECT template_json
                     FROM session_templates
                     WHERE user_id = ?1 AND id = ?2",
                    params![user_id, template_id],
                    |r| r.get(0),
                )
                .optional()?;
            match raw {
                Some(raw) => {
                    let mut tpl: SessionTemplate = serde_json::from_str(&raw)?;
                    tpl.variables = extract_template_variables(&tpl.fields);
                    Ok(Some(tpl))
                }
                None => Ok(None),
            }
        })
        .await
    }

    pub async fn create_session_template(
        &self,
        user_id: String,
        input: SessionTemplateInput,
    ) -> ServerResult<SessionTemplate> {
        let norm = input.normalized().map_err(ServerError::from)?;
        self.write(move |c| {
            let tx = c.transaction()?;
            let count: i64 = tx.query_row(
                "SELECT COUNT(*) FROM session_templates WHERE user_id = ?1",
                params![user_id],
                |r| r.get(0),
            )?;
            if count as usize >= MAX_TEMPLATES {
                return Err(ServerError::bad_request(format!(
                    "At most {MAX_TEMPLATES} session templates can be saved."
                )));
            }
            let dup: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM session_templates WHERE user_id = ?1 AND lower(name) = lower(?2)",
                    params![user_id, norm.name],
                    |r| r.get(0),
                )
                .optional()?;
            if dup.is_some() {
                return Err(
                    ServerError::conflict("A template with this name already exists.")
                        .with_field(ErrorField::Name),
                );
            }
            let now = now_iso();
            let variables = extract_template_variables(&norm.fields);
            let template = SessionTemplate {
                id: Uuid::new_v4().to_string(),
                name: norm.name,
                description: norm.description,
                fields: norm.fields,
                variables,
                created_at: now.clone(),
                updated_at: now,
            };
            let json = serde_json::to_string(&template)?;
            tx.execute(
                "INSERT INTO session_templates (id, user_id, name, template_json, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    template.id,
                    user_id,
                    template.name,
                    json,
                    template.created_at,
                    template.updated_at,
                ],
            )?;
            tx.commit()?;
            Ok(template)
        })
        .await
    }

    pub async fn update_session_template(
        &self,
        user_id: String,
        template_id: String,
        input: SessionTemplateInput,
    ) -> ServerResult<SessionTemplate> {
        let norm = input.normalized().map_err(ServerError::from)?;
        self.write(move |c| {
            let tx = c.transaction()?;
            let existing_raw: Option<String> = tx
                .query_row(
                    "SELECT template_json FROM session_templates WHERE user_id = ?1 AND id = ?2",
                    params![user_id, template_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(existing_raw) = existing_raw else {
                return Err(ServerError::not_found("Template not found."));
            };
            let existing: SessionTemplate = serde_json::from_str(&existing_raw)?;
            let dup: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM session_templates WHERE user_id = ?1 AND id <> ?2 AND lower(name) = lower(?3)",
                    params![user_id, template_id, norm.name],
                    |r| r.get(0),
                )
                .optional()?;
            if dup.is_some() {
                return Err(
                    ServerError::conflict("A template with this name already exists.")
                        .with_field(ErrorField::Name),
                );
            }
            let variables = extract_template_variables(&norm.fields);
            let updated = SessionTemplate {
                id: existing.id,
                name: norm.name,
                description: norm.description,
                fields: norm.fields,
                variables,
                created_at: existing.created_at,
                updated_at: now_iso(),
            };
            let json = serde_json::to_string(&updated)?;
            tx.execute(
                "UPDATE session_templates
                 SET name = ?1, template_json = ?2, updated_at = ?3
                 WHERE user_id = ?4 AND id = ?5",
                params![updated.name, json, updated.updated_at, user_id, template_id],
            )?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    pub async fn delete_session_template(
        &self,
        user_id: String,
        template_id: String,
    ) -> ServerResult<()> {
        self.write(move |c| {
            let affected = c.execute(
                "DELETE FROM session_templates WHERE user_id = ?1 AND id = ?2",
                params![user_id, template_id],
            )?;
            if affected == 0 {
                return Err(ServerError::not_found("Template not found."));
            }
            Ok(())
        })
        .await
    }
}

pub fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex_lower(&Sha256::digest(data))
}

pub fn sha256_b64url(data: &[u8]) -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    use sha2::{Digest, Sha256};
    URL_SAFE_NO_PAD.encode(Sha256::digest(data))
}

pub fn random_token_b64url() -> String {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).expect("OS CSPRNG");
    URL_SAFE_NO_PAD.encode(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn outpost_sqlite_targets_and_local_node_id_preservation() {
        let tmp = tempfile::tempdir().unwrap();
        let db = ServerDb::open(tmp.path()).unwrap();
        let secret = db.connection_secret().unwrap();
        assert_eq!(secret.len(), 64);

        let seeded = db.seed_local_if_new_sync("local", "my-box").unwrap().unwrap();
        assert_eq!(seeded.name(), "my-box");
        assert!(db.seed_local_if_new_sync("local", "ignored").unwrap().is_none());

        // Remove local target and verify local_node_id is preserved.
        let original_id = seeded.id().to_owned();
        db.remove_target("local".into(), original_id.clone()).await.unwrap();
        let new_local = Target::Local {
            id: Uuid::new_v4().to_string(),
            name: "Re-added".into(),
            created_at: now_iso(),
            environment: None,
        };
        let new_id = new_local.id().to_owned();
        db.add_target("local".into(), new_local).await.unwrap();
        assert_eq!(db.local_node_id("local".into(), new_id).await.unwrap(), original_id);
    }

    #[tokio::test]
    async fn session_todo_crud_and_target_cleanup() {
        let tmp = tempfile::tempdir().unwrap();
        let db = ServerDb::open(tmp.path()).unwrap();
        let target = Target::Local {
            id: Uuid::new_v4().to_string(),
            name: "Dev box".into(),
            created_at: now_iso(),
            environment: None,
        };
        let target_id = target.id().to_owned();
        let session_id = Uuid::new_v4().to_string();
        db.add_target("local".into(), target).await.unwrap();

        let empty = db
            .get_session_todo("local".into(), target_id.clone(), session_id.clone())
            .await
            .unwrap();
        assert!(empty.scratchpad.is_empty());
        assert!(empty.prompts.is_empty());
        assert!(empty.updated_at.is_none());

        let saved = db
            .put_session_todo(
                "local".into(),
                target_id.clone(),
                session_id.clone(),
                SessionTodoInput {
                    scratchpad: "Remember to update docs".into(),
                    prompts: vec![
                        SessionTodoPrompt { id: "p1".into(), text: "Write unit tests".into() },
                        SessionTodoPrompt { id: "p2".into(), text: "Run clippy\nFix warnings".into() },
                    ],
                },
            )
            .await
            .unwrap();
        assert_eq!(saved.scratchpad, "Remember to update docs");
        assert_eq!(saved.prompts.len(), 2);
        assert!(saved.updated_at.is_some());

        let loaded = db
            .get_session_todo("local".into(), target_id.clone(), session_id.clone())
            .await
            .unwrap();
        assert_eq!(loaded, saved);
        assert_eq!(
            db.pending_prompt_count("local".into(), target_id.clone(), session_id.clone())
                .await
                .unwrap(),
            2
        );
        let counts = db
            .pending_prompt_counts("local".into(), Some(target_id.clone()))
            .await
            .unwrap();
        assert_eq!(counts.get(&(target_id.clone(), session_id.clone())), Some(&2));

        // Removing the target cleans up associated session TODOs.
        db.remove_target("local".into(), target_id.clone()).await.unwrap();
        let after_remove = db
            .get_session_todo("local".into(), target_id.clone(), session_id.clone())
            .await
            .unwrap();
        assert!(after_remove.scratchpad.is_empty());
        assert!(after_remove.prompts.is_empty());
        assert!(after_remove.updated_at.is_none());
        assert_eq!(
            db.pending_prompt_count("local".into(), target_id, session_id)
                .await
                .unwrap(),
            0
        );
        assert!(db.pending_prompt_counts("local".into(), None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn session_templates_crud_and_variable_metadata() {
        use outpost_protocol::harness::HarnessId;
        use outpost_protocol::template::{SessionTemplateEnvVar, SessionTemplateFields};

        let tmp = tempfile::tempdir().unwrap();
        let db = ServerDb::open(tmp.path()).unwrap();

        let created = db
            .create_session_template(
                "local".into(),
                SessionTemplateInput {
                    name: "Feature workflow".into(),
                    description: "Spin up a feature branch session".into(),
                    fields: SessionTemplateFields {
                        session_name: "{{ ticket | upcase }} - {{ name | capitalCase }}".into(),
                        tool: Some(HarnessId::Codex),
                        root_dir: "~/dev/{{ repo | kebabCase }}".into(),
                        instructions: "Implement {{ name }}".into(),
                        env: vec![SessionTemplateEnvVar {
                            name: "ENV_NAME".into(),
                            value: "{{ env | default: 'dev' }}".into(),
                        }],
                        ..Default::default()
                    },
                },
            )
            .await
            .unwrap();
        assert_eq!(created.variables, vec!["ticket", "name", "repo", "env"]);

        // Case-insensitive duplicate name rejected with 409 on "name" field.
        let dup = db
            .create_session_template(
                "local".into(),
                SessionTemplateInput {
                    name: "FEATURE WORKFLOW".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(dup.status, axum::http::StatusCode::CONFLICT);
        assert_eq!(dup.details.field, Some(ErrorField::Name));

        // Update recomputes variables metadata and preserves created_at.
        let updated = db
            .update_session_template(
                "local".into(),
                created.id.clone(),
                SessionTemplateInput {
                    name: "Static review".into(),
                    description: "No variables".into(),
                    fields: SessionTemplateFields {
                        session_name: "PR Review".into(),
                        tool: Some(HarnessId::Claude),
                        root_dir: "~/dev/outpost".into(),
                        ..Default::default()
                    },
                },
            )
            .await
            .unwrap();
        assert_eq!(updated.id, created.id);
        assert_eq!(updated.created_at, created.created_at);
        assert!(updated.variables.is_empty());

        let listed = db.list_session_templates("local".into()).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "Static review");

        db.delete_session_template("local".into(), created.id.clone())
            .await
            .unwrap();
        assert!(db.list_session_templates("local".into()).await.unwrap().is_empty());
        assert_eq!(
            db.delete_session_template("local".into(), created.id)
                .await
                .unwrap_err()
                .status,
            axum::http::StatusCode::NOT_FOUND
        );
    }
}
