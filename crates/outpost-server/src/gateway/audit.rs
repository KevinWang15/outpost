//! The Gateway journal stores metadata for workspace operations and separate display
//! frames for remote terminals. Never copy search payloads into the journal.
mod recording;
mod socket;
use crate::{auth::Owner, db::sha256_hex, signed::now_ms};
use anyhow::{Context, Result, ensure};
pub(super) use recording::{Frame, Recording, read_recording};
use rusqlite::{Connection, OpenFlags, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
pub(super) use socket::SocketAudit;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{sync::Mutex, time::timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct JournalConfig {
    pub database: PathBuf,
    pub notice: String,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(tag = "mode", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum AuditConfig {
    Off {
        #[serde(skip_serializing_if = "Option::is_none")]
        archive: Option<JournalConfig>,
    },
    Required(JournalConfig),
}

impl AuditConfig {
    pub fn journal(&self) -> Option<&JournalConfig> {
        match self {
            Self::Off { archive } => archive.as_ref(),
            Self::Required(journal) => Some(journal),
        }
    }
}

pub(super) struct Audit {
    pub notice: Option<String>,
    writer: Option<Arc<Mutex<Journal>>>,
    pub failed: CancellationToken,
}

#[derive(Clone)]
pub(super) struct Event {
    pub id: Uuid,
    pub owner: Owner,
    revision: Uuid,
    workstation: String,
    operation: String,
    pub bytes: usize,
    pub status: Option<u16>,
    pub results: Option<usize>,
    notice_sha256: Option<String>,
}

impl Event {
    pub fn request(
        owner: Owner,
        workstation: String,
        revision: Uuid,
        operation: String,
        bytes: usize,
    ) -> Self {
        Self {
            id: Uuid::new_v4(),
            owner,
            revision,
            workstation,
            operation,
            bytes,
            status: None,
            results: None,
            notice_sha256: None,
        }
    }

    pub fn acknowledgement(
        owner: Owner,
        workstation: String,
        revision: Uuid,
        notice: &str,
    ) -> Self {
        Self {
            notice_sha256: Some(sha256_hex(notice.as_bytes())),
            ..Self::request(owner, workstation, revision, super::ACKNOWLEDGE_PATH.into(), 0)
        }
    }

    fn append(&self, tx: &rusqlite::Transaction) -> Result<()> {
        let count = tx.execute(
            "INSERT INTO gateway_events
             (at_ms, id, account, login, workstation, revision, operation, bytes, status, results, notice_sha256)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
            params![
                now_ms(),
                self.id.to_string(),
                self.owner.user_id,
                self.owner.login_id,
                self.workstation,
                self.revision.to_string(),
                self.operation,
                self.bytes,
                self.status,
                self.results,
                self.notice_sha256
            ],
        )?;
        ensure!(count == 1, "no audit record written");
        Ok(())
    }
}

struct Journal {
    conn: Connection,
    path: PathBuf,
    #[cfg(unix)]
    original: fs::Metadata,
}

impl Journal {
    fn initialize(path: &Path) -> Result<Self> {
        let journal = Self::writable(path)?;
        let conn = &journal.conn;
        let mode: String = conn.query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))?;
        ensure!(mode == "delete", "audit database requires a rollback journal");
        conn.execute_batch(
            "
            PRAGMA synchronous = EXTRA;
            CREATE TABLE IF NOT EXISTS gateway_events (
                seq INTEGER PRIMARY KEY, at_ms INTEGER NOT NULL, id TEXT NOT NULL,
                account TEXT NOT NULL, login TEXT NOT NULL, workstation TEXT NOT NULL,
                revision TEXT NOT NULL, operation TEXT NOT NULL, bytes INTEGER NOT NULL,
                status INTEGER, results INTEGER, notice_sha256 TEXT
            );",
        )?;
        if !conn.column_exists(None, "gateway_events", "notice_sha256")? {
            conn.execute_batch("ALTER TABLE gateway_events ADD COLUMN notice_sha256 TEXT")?;
        }
        conn.execute_batch(recording::SCHEMA)?;
        for column in ["frame_count", "display_bytes"] {
            if !conn.column_exists(None, "gateway_recordings", column)? {
                conn.execute_batch(&format!(
                    "ALTER TABLE gateway_recordings ADD COLUMN {column} INTEGER"
                ))?;
            }
        }
        conn.execute_batch(&format!(
            "CREATE INDEX IF NOT EXISTS gateway_terminal_starts
            ON gateway_events(seq) WHERE {}",
            recording::STARTS
        ))?;
        Ok(journal)
    }

    fn writable(path: &Path) -> Result<Self> {
        let journal = Self::open(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        ensure!(!journal.conn.is_readonly("main")?, "audit database must be writable");
        Ok(journal)
    }

    fn open(path: &Path, access: OpenFlags) -> Result<Self> {
        // No CREATE or URI flags. A missing audit volume must never be replaced
        // with a new database. Resolve parent aliases such as /var on macOS.
        ensure!(path.is_absolute(), "audit database requires an absolute path");
        let path = path
            .parent()
            .context("missing audit directory")?
            .canonicalize()?
            .join(path.file_name().context("missing audit file name")?);
        let original = path.symlink_metadata().context("audit database must already exist")?;
        ensure!(original.is_file(), "audit database must be a regular file");
        let conn = Connection::open_with_flags(
            &path,
            access | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let journal = Self {
            conn,
            path,
            #[cfg(unix)]
            original,
        };
        journal.check_file()?;
        let conn = &journal.conn;
        conn.busy_timeout(Duration::from_secs(2))?;
        conn.execute_batch("PRAGMA trusted_schema = OFF;")?;
        // In particular, don't turn the account or history database into a
        // journal or change its journaling mode on a configuration mistake.
        let unrelated: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema
             WHERE name NOT GLOB 'sqlite_*'
             AND NOT (type='index' AND name='gateway_terminal_starts' AND tbl_name='gateway_events')
             AND NOT (type='table' AND name IN ('gateway_events','gateway_recordings','gateway_frames')))",
            [],
            |row| row.get(0),
        )?;
        ensure!(!unrelated, "audit requires a dedicated Gateway journal");
        Ok(journal)
    }

    fn check_file(&self) -> Result<()> {
        let file = self.path.symlink_metadata()?;
        ensure!(file.is_file(), "audit database must be a regular file");
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let original = &self.original;
            ensure!(
                file.nlink() == 1
                    && file.dev() == original.dev()
                    && file.ino() == original.ino()
                    && file.uid() == original.uid()
                    && file.gid() == original.gid(),
                "audit database identity changed or has multiple links"
            );
            let mode = file.mode() & 0o777;
            ensure!(
                matches!(mode, 0o600 | 0o640)
                    || (matches!(mode, 0o400 | 0o440) && self.conn.is_readonly("main")?),
                "audit file requires mode 0600 or 0640"
            );
            ensure!(
                self.path.parent().unwrap().metadata()?.mode() & 0o022 == 0,
                "audit directory must not be writable by group or others"
            );
        }
        Ok(())
    }
}

/// First setup only. A staged enable can be undone before the first
/// restart, so the new file must already be readable as an empty archive.
pub(super) fn provision(directory: &Path) -> Result<PathBuf> {
    let path = directory.join("audit.sqlite");
    if !path.try_exists()? {
        let file = tempfile::NamedTempFile::new_in(directory)?;
        drop(Journal::initialize(file.path())?);
        file.persist_noclobber(&path)?;
    }
    Ok(path)
}

/// Check an operator-selected journal without initializing its schema or
/// switching the live writer. Only an explicit first setup can create a file.
pub(super) fn preflight(path: &Path) -> Result<()> {
    Journal::writable(path)?;
    Ok(())
}

/// Read one bounded page as the calling OS user. Release SQLite's read lock
/// before writing any output, even if the caller pipes it to a slow consumer.
pub fn read_audit(path: &Path, after: Option<i64>, limit: usize) -> Result<Vec<Value>> {
    let mut page = read_page(path, after, None, limit, false)?;
    if after.is_none() {
        page.reverse();
    }
    Ok(page)
}

pub(super) fn read_page(
    path: &Path,
    after: Option<i64>,
    before: Option<i64>,
    limit: usize,
    recordings: bool,
) -> Result<Vec<Value>> {
    ensure!(after.is_none_or(|seq| seq >= 0), "--after must be nonnegative");
    ensure!((1..=1000).contains(&limit), "--limit must be between 1 and 1000");
    let journal = Journal::open(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let conn = &journal.conn;
    let order = if after.is_some() { "ASC" } else { "DESC" };
    // Older archives can be inspected without upgrading them.
    let notice = if conn.column_exists(None, "gateway_events", "notice_sha256")? {
        "notice_sha256"
    } else {
        "NULL"
    };
    let filter = if recordings { recording::STARTS } else { "1" };
    let (join, fields) = if conn.table_exists(None, "gateway_recordings")? {
        ("LEFT JOIN gateway_recordings r ON r.id=e.id", "r.target,r.session,r.reason,r.duration_us")
    } else {
        ("", "NULL,NULL,NULL,NULL")
    };
    let mut query = conn.prepare(&format!(
        "SELECT seq, at_ms, e.id, account, login, workstation, revision, operation, bytes,
                status, results, {notice}, {fields}
         FROM gateway_events e {join} WHERE seq > ?1 AND seq <= ?2 AND {filter} ORDER BY seq {order} LIMIT ?3"
    ))?;
    let mut rows = query.query(params![
        after.unwrap_or(0),
        before.map_or(i64::MAX, |n| n.saturating_sub(1)),
        limit
    ])?;
    let mut page = Vec::new();
    while let Some(row) = rows.next()? {
        let status: Option<u16> = row.get(9)?;
        let notice: Option<String> = row.get(11)?;
        let operation: String = row.get(7)?;
        let phase = match (&notice, status) {
            _ if operation.starts_with("WS ") => "activity",
            (Some(_), _) => "acknowledgement",
            (_, Some(_)) => "response",
            _ => "request",
        };
        let mut item = json!({
            "seq": row.get::<_, i64>(0)?,
            "time": jiff::Timestamp::from_millisecond(row.get(1)?)?.to_string(),
            "phase": phase,
            "operationId": row.get::<_, String>(2)?,
            "accountId": row.get::<_, String>(3)?,
            "loginId": row.get::<_, String>(4)?,
            "serverId": row.get::<_, String>(5)?,
            "revision": row.get::<_, String>(6)?,
            "operation": operation,
            "bytes": row.get::<_, usize>(8)?,
            "status": status,
            "resultCount": row.get::<_, Option<usize>>(10)?,
            "noticeSha256": notice,
        });
        if let Some(target) = row.get::<_, Option<String>>(12)? {
            item["targetId"] = json!(target);
            item["sessionId"] = json!(row.get::<_, String>(13)?);
            item["reason"] = json!(row.get::<_, Option<String>>(14)?);
            item["durationUs"] = json!(row.get::<_, Option<u64>>(15)?);
        }
        page.push(item);
    }
    Ok(page)
}

impl Audit {
    pub fn open(config: AuditConfig) -> Result<Self> {
        let (writer, notice) = match config {
            AuditConfig::Off { .. } => (None, None),
            AuditConfig::Required(JournalConfig { database, notice }) => {
                ensure!(!notice.trim().is_empty(), "required audit needs an employee notice");
                let journal = Journal::initialize(&database)?;
                (Some(Arc::new(Mutex::new(journal))), Some(notice))
            }
        };
        Ok(Self { writer, notice, failed: CancellationToken::new() })
    }

    /// The only successful receipt in required mode is a committed transaction.
    /// A request with no matching outcome represents interrupted or uncertain work.
    pub async fn commit(&self, event: &Event) -> Result<()> {
        let event = event.clone();
        self.write(move |tx| event.append(tx)).await
    }

    async fn write(
        &self,
        append: impl FnOnce(&rusqlite::Transaction) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        let Some(writer) = &self.writer else {
            return Ok(());
        };
        let write = async {
            let mut journal = writer.clone().lock_owned().await;
            ensure!(!self.failed.is_cancelled(), "audit store unavailable");
            let failed = self.failed.clone();
            tokio::task::spawn_blocking(move || {
                // The blocking writer outlives a disconnected HTTP caller. Latch
                // failures here, before another request can acquire the writer.
                let guard = failed.drop_guard();
                let commit = || -> Result<()> {
                    journal.check_file()?;
                    let tx = journal.conn.transaction()?;
                    append(&tx)?;
                    tx.commit()?;
                    // Recheck after lock waits and sync, before giving permission to forward.
                    journal.check_file()
                };
                commit().inspect_err(|error| {
                    // Don't log the SQL error string. It may contain database values.
                    let code =
                        error.downcast_ref::<rusqlite::Error>().and_then(|e| e.sqlite_error_code());
                    tracing::error!(
                        sqlite = ?code,
                        "Gateway audit commit failed. Remote workspace blocked until restart."
                    );
                })?;
                guard.disarm();
                Ok::<_, anyhow::Error>(())
            })
            .await?
        };
        timeout(Duration::from_secs(5), write).await.inspect_err(|_| {
            self.failed.cancel();
            tracing::error!("Gateway audit timed out. Remote workspace blocked until restart.");
        })?
    }
}

#[cfg(test)]
pub(super) fn test_volume() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    crate::db::ensure_private_dir(dir.path()).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    fn required(database: &Path) -> Result<Audit> {
        Audit::open(AuditConfig::Required(JournalConfig {
            database: database.to_owned(),
            notice: "IT".into(),
        }))
    }

    fn request() -> Event {
        Event {
            id: Uuid::new_v4(),
            owner: Owner::local(),
            revision: Uuid::new_v4(),
            workstation: "pc".into(),
            operation: "/api/targets".into(),
            bytes: 0,
            status: None,
            results: None,
            notice_sha256: None,
        }
    }

    #[tokio::test]
    async fn cancelled_batch_does_not_inflate_the_end_record() {
        let dir = test_volume();
        let path = provision(dir.path()).unwrap();
        let audit = required(&path).unwrap();
        let event = Event { operation: crate::routes::TERMINAL.into(), ..request() };
        let id = event.id;
        let mut rec = Recording::begin(&audit, event).await.unwrap();
        rec.identify(&audit, "machine".into(), "session".into()).await.unwrap();
        rec.push(&audit, vec![Frame::Output("abc".into()), Frame::Input(7)]).await.unwrap();

        // Simulate a disconnect while the next batch is waiting for the writer.
        let lock = audit.writer.as_ref().unwrap().lock().await;
        let pending = rec.push(&audit, vec![Frame::Output("never committed".into())]);
        assert!(timeout(Duration::from_millis(20), pending).await.is_err());
        drop(lock);
        rec.finish(&audit, "server disconnected", 503).await.unwrap();

        assert_eq!(read_audit(&path, None, 10).unwrap().last().unwrap()["bytes"], 3);
        let overview = read_recording(&path, id, 0, true).unwrap().unwrap();
        assert_eq!(overview["frameCount"], 2);
        assert_eq!(overview["displayBytes"], 3);
    }

    #[tokio::test]
    async fn output_batches_preserve_frames_and_roll_back_together() {
        let dir = test_volume();
        let path = provision(dir.path()).unwrap();
        let audit = required(&path).unwrap();
        let event = Event { operation: crate::routes::TERMINAL.into(), ..request() };
        let id = event.id;
        let mut rec = Recording::begin(&audit, event).await.unwrap();
        rec.identify(&audit, "machine".into(), "session".into()).await.unwrap();
        let burst = || vec![Frame::Output("a".into()), Frame::Output("b".into())];
        rec.push(&audit, burst()).await.unwrap();

        // Fail the second insert. A partially written burst cannot get a receipt.
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TRIGGER fail_frame BEFORE INSERT ON gateway_frames
             WHEN NEW.seq=4 BEGIN SELECT RAISE(ABORT, 'full'); END;",
        )
        .unwrap();
        assert!(rec.push(&audit, burst()).await.is_err());
        assert!(audit.failed.is_cancelled());
        db.execute_batch("DROP TRIGGER fail_frame").unwrap();
        let page = read_recording(&path, id, 0, false).unwrap().unwrap();
        let totals = read_recording(&path, id, 0, true).unwrap().unwrap();
        assert_eq!(totals["frameCount"], 2);
        assert_eq!(totals["displayBytes"], 2);
        assert_eq!(page["lastSeq"], 2);
        assert_eq!(page["frames"][0]["data"], "YQ==");
        assert_eq!(page["frames"][1]["data"], "Yg==");
        assert!(page["reason"].is_null());
    }

    #[test]
    fn first_setup_produces_a_readable_archive_without_overwriting_existing_events() {
        let dir = test_volume();
        let path = provision(dir.path()).unwrap();
        assert!(read_audit(&path, None, 10).unwrap().is_empty());
        let mut journal = Journal::writable(&path).unwrap();
        let tx = journal.conn.transaction().unwrap();
        request().append(&tx).unwrap();
        tx.commit().unwrap();
        assert_eq!(provision(dir.path()).unwrap(), path);
        assert_eq!(read_audit(&path, None, 10).unwrap().len(), 1);
    }

    #[test]
    fn rejects_other_databases_without_mutating_them() {
        let temp = test_volume();
        let file = tempfile::NamedTempFile::new_in(temp.path()).unwrap();
        let path = file.path();
        let db = Connection::open(path).unwrap();
        db.execute_batch("CREATE TABLE users(id TEXT)").unwrap();
        let original = fs::read(path).unwrap();
        assert!(required(path).is_err());
        assert!(read_audit(path, None, 10).is_err());
        assert_eq!(fs::read(path).unwrap(), original);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn private_file_and_directory_are_required_even_after_startup() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = test_volume();
        let file = tempfile::NamedTempFile::new_in(temp.path()).unwrap();
        let path = file.path();
        let alias = temp.path().join("alias");
        symlink(path, &alias).unwrap();
        assert!(required(&alias).is_err());
        fs::hard_link(path, temp.path().join("copy")).unwrap();
        assert!(required(path).is_err());
        fs::remove_file(temp.path().join("copy")).unwrap();
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o770)).unwrap();
        assert!(required(path).is_err());
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o750)).unwrap();
        for mode in [0o400, 0o644, 0o660, 0o602] {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
            assert!(required(path).is_err());
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o640)).unwrap();
        let audit = required(path).unwrap();
        audit.commit(&request()).await.unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(audit.commit(&request()).await.is_err());
        assert!(read_audit(path, None, 10).is_err());
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(audit.commit(&request()).await.is_err());
        assert_eq!(read_audit(path, None, 10).unwrap().len(), 1);
        drop(audit);
        let audit = required(path).unwrap();
        fs::rename(path, temp.path().join("moved")).unwrap();
        tempfile::NamedTempFile::new_in(temp.path()).unwrap().persist(path).unwrap();
        assert!(audit.commit(&request()).await.is_err());
        assert!(audit.failed.is_cancelled());
    }

    #[tokio::test]
    async fn failed_write_blocks_access_even_when_request_is_cancelled() {
        let temp = test_volume();
        let file = tempfile::NamedTempFile::new_in(temp.path()).unwrap();
        let other = Connection::open(file.path()).unwrap();
        let audit = required(file.path()).unwrap();
        let event = request();
        other.execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON gateway_events BEGIN SELECT RAISE(ABORT, 'disk full'); END;
             BEGIN IMMEDIATE;",
        ).unwrap();
        // Dispatch the write, then drop the HTTP waiter while SQLite is blocked.
        let writer = audit.writer.as_ref().unwrap();
        let mut receipt = Box::pin(audit.commit(&event));
        assert!(futures_util::poll!(&mut receipt).is_pending());
        assert!(writer.try_lock().is_err());
        drop(receipt);
        other.execute_batch("COMMIT").unwrap();
        // Once the writer is available, even a new, healthy write must be denied.
        drop(timeout(Duration::from_secs(5), writer.lock()).await.unwrap());
        other.execute_batch("DROP TRIGGER fail").unwrap();
        assert!(audit.failed.is_cancelled());
        assert!(audit.commit(&event).await.is_err());
    }
}
