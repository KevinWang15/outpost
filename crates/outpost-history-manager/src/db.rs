//! Semantic database (`history.sqlite` / `history/<user_id>.sqlite`) inspection,
//! static `sqlite-vec` registration, WSL2 DrvFs auto-discovery & WAL safety guard,
//! fast single-pass in-RAM aggregation (scales cleanly to 10+ GB DBs), accurate
//! exclusive-GC preview, transactional deletion, FTS5 + `vec0` GC, and `VACUUM`.

use crate::model::{
    DatabaseOverview, DbMachineSummary, DbSourceInfo, GcReport, MessageSnippet,
};
use anyhow::{anyhow, bail, Context, Result};
use outpost_protocol::history::HistoryCheckpoint;
use rusqlite::ffi::sqlite3_auto_extension;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Once;
use unicode_normalization::UnicodeNormalization;

const EMBEDDING_DIM: u64 = 384;
/// Raw float32 vector size (`384 * 4 = 1536` bytes) + modest `vec0` & `embedding_windows` overhead.
const VECTOR_BYTES_RAW: u64 = EMBEDDING_DIM * 4;
const VECTOR_BYTES_ESTIMATED: u64 = VECTOR_BYTES_RAW + 64;
/// Average FTS5 trigram + chunk row overhead per chunk (without reading multi-GB text blobs).
const CHUNK_OVERHEAD_ESTIMATED: u64 = 1400;

static REGISTER_SQLITE_VEC: Once = Once::new();

pub fn register_sqlite_vec_once() {
    REGISTER_SQLITE_VEC.call_once(|| {
        // SAFETY: `sqlite_vec::sqlite3_vec_init` is statically linked into this binary.
        unsafe {
            type AutoExt = unsafe extern "C" fn(
                *mut rusqlite::ffi::sqlite3,
                *mut *mut std::ffi::c_char,
                *const rusqlite::ffi::sqlite3_api_routines,
            ) -> std::ffi::c_int;
            let func: AutoExt = std::mem::transmute(sqlite_vec::sqlite3_vec_init as *const ());
            sqlite3_auto_extension(Some(func));
        }
    });
}

/// Returns `true` when running inside Windows Subsystem for Linux (WSL).
pub fn is_wsl() -> bool {
    if std::env::var_os("WSL_DISTRO_NAME").is_some() || std::env::var_os("WSL_INTEROP").is_some() {
        return true;
    }
    fs::read_to_string("/proc/version")
        .map(|v| {
            let lower = v.to_ascii_lowercase();
            lower.contains("microsoft") || lower.contains("wsl")
        })
        .unwrap_or(false)
}

/// Returns `true` if `path` resides on a Windows DrvFs mount inside WSL (e.g. `/mnt/c/...`).
pub fn is_wsl_drvfs_path(path: &Path) -> bool {
    if !is_wsl() {
        return false;
    }
    let s = path.to_string_lossy();
    let bytes = s.as_bytes();
    bytes.len() >= 7
        && &bytes[..5] == b"/mnt/"
        && bytes[5].is_ascii_alphabetic()
        && bytes[6] == b'/'
}

/// Returns `Some(wal_bytes)` when `path` is on WSL DrvFs AND has an active WAL (`-wal` > 0 or `-shm` present).
/// Writing to a live Windows SQLite WAL database over WSL 9p risks WAL/SHM corruption.
pub fn active_drvfs_wal_bytes(path: &Path) -> Option<u64> {
    if !is_wsl_drvfs_path(path) {
        return None;
    }
    let (_, wal, shm) = sqlite_file_sizes(path);
    if wal > 0 || shm > 0 {
        Some(wal)
    } else {
        None
    }
}

/// File sizes for `<path>`, `<path>-wal`, and `<path>-shm`.
pub fn sqlite_file_sizes(path: &Path) -> (u64, u64, u64) {
    let main = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let mut wal_os = path.as_os_str().to_os_string();
    wal_os.push("-wal");
    let wal = fs::metadata(PathBuf::from(wal_os))
        .map(|m| m.len())
        .unwrap_or(0);
    let mut shm_os = path.as_os_str().to_os_string();
    shm_os.push("-shm");
    let shm = fs::metadata(PathBuf::from(shm_os))
        .map(|m| m.len())
        .unwrap_or(0);
    (main, wal, shm)
}

/// Discover all candidate Outpost history SQLite databases under `data_dir`
/// (and on WSL, also under `/mnt/c/Users/*/.outpost/`).
pub fn discover_history_dbs(data_dir: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let mut push_dir = |dir: &Path| {
        let local = dir.join("history.sqlite");
        if local.is_file() && !candidates.contains(&local) {
            candidates.push(local);
        }
        let hosted_dir = dir.join("history");
        if let Ok(rd) = fs::read_dir(&hosted_dir) {
            let mut hosted: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file() && p.extension().and_then(|s| s.to_str()) == Some("sqlite")
                })
                .collect();
            hosted.sort();
            for p in hosted {
                if !candidates.contains(&p) {
                    candidates.push(p);
                }
            }
        }
    };

    push_dir(data_dir);

    if is_wsl()
        && let Ok(rd) = fs::read_dir("/mnt/c/Users")
    {
        let mut user_dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        user_dirs.sort();
        for user_dir in user_dirs {
            let outpost_dir = user_dir.join(".outpost");
            if outpost_dir.is_dir() {
                push_dir(&outpost_dir);
            }
        }
    }

    candidates
}

fn sqlite_uri_immutable(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let encoded = raw.replace('%', "%25").replace('?', "%3F").replace('#', "%23");
    format!("file:{encoded}?mode=ro&immutable=1")
}

/// Open a SQLite DB read-only. On WSL DrvFs with an active Windows WAL, automatically opens with
/// `immutable=1` so we never touch `-shm` or contend with Windows file locks.
/// Returns `(Connection, used_immutable_snapshot)`.
pub fn open_readonly(path: &Path) -> Result<(Connection, bool)> {
    register_sqlite_vec_once();
    let prefer_immutable = active_drvfs_wal_bytes(path).is_some();
    if prefer_immutable {
        let conn = Connection::open_with_flags(
            sqlite_uri_immutable(path),
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("Failed to open {} (immutable read-only)", path.display()))?;
        let _ = conn.execute_batch("PRAGMA query_only = ON; PRAGMA cache_size = -65536;");
        return Ok((conn, true));
    }

    match Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(conn) => {
            conn.execute_batch(
                "PRAGMA query_only = ON;
                 PRAGMA busy_timeout = 5000;
                 PRAGMA cache_size = -65536;",
            )?;
            Ok((conn, false))
        }
        Err(_) if is_wsl_drvfs_path(path) => {
            let conn = Connection::open_with_flags(
                sqlite_uri_immutable(path),
                OpenFlags::SQLITE_OPEN_READ_ONLY
                    | OpenFlags::SQLITE_OPEN_URI
                    | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .with_context(|| format!("Failed to open {} (immutable fallback)", path.display()))?;
            let _ = conn.execute_batch("PRAGMA query_only = ON; PRAGMA cache_size = -65536;");
            Ok((conn, true))
        }
        Err(err) => Err(err)
            .with_context(|| format!("Failed to open history database {}", path.display())),
    }
}

/// Open a SQLite DB read-write, guarding against cross-OS WAL corruption on WSL DrvFs.
pub fn open_readwrite(path: &Path) -> Result<Connection> {
    register_sqlite_vec_once();
    if let Some(wal_bytes) = active_drvfs_wal_bytes(path) {
        let wal_mb = wal_bytes as f64 / (1024.0 * 1024.0);
        bail!(
            "Refusing to modify {} over WSL DrvFs while its Windows WAL is active ({wal_mb:.1} MiB in -wal/-shm). \
             Writing from WSL while Windows Outpost has this WAL open can corrupt the database. \
             Quit Outpost on Windows first (so SQLite checkpoints and closes -wal/-shm), then retry.",
            path.display()
        );
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("Failed to open history database {} for writing", path.display()))?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 15000;
         PRAGMA cache_size = -65536;",
    )?;
    Ok(conn)
}

#[derive(Debug, Clone)]
pub struct WslTarget {
    pub machine_id: String,
    pub name: String,
    pub distro: String,
    pub user: String,
}

/// Parse `"wsl:root@Ubuntu"` or `"wsl:Ubuntu"` into `(user, distro)`.
pub fn parse_wsl_host(host: &str) -> Option<(String, String)> {
    let rest = host.strip_prefix("wsl:")?;
    if rest.is_empty() {
        return None;
    }
    if let Some((user, distro)) = rest.split_once('@') {
        if !distro.is_empty() {
            let u = if user.is_empty() { "root" } else { user };
            return Some((u.to_owned(), distro.to_owned()));
        }
        return None;
    }
    Some(("root".to_owned(), rest.to_owned()))
}

/// Discover enrolled WSL targets from `outpost.sqlite` and/or `history.sqlite`'s machine list.
/// Used on Windows so `outpost-history-manager.exe` can scan & delete WSL transcripts via
/// `\\wsl.localhost\<distro>\...` while writing `history.sqlite` natively on Windows NTFS!
pub fn discover_wsl_targets(db_dir: &Path, db_machines: &[DbMachineSummary]) -> Vec<WslTarget> {
    let mut by_id: BTreeMap<String, WslTarget> = BTreeMap::new();

    let outpost_db = db_dir.join("outpost.sqlite");
    if outpost_db.is_file()
        && let Ok((conn, _)) = open_readonly(&outpost_db)
        && let Ok(mut stmt) =
            conn.prepare("SELECT id, name, target_json FROM targets WHERE kind = 'wsl'")
        && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
    {
        for (id, name, raw) in rows.flatten() {
            if let Ok(v) = serde_json::from_str::<Value>(&raw)
                && let Some(distro) = v.get("distro").and_then(Value::as_str)
                && !distro.is_empty()
            {
                let user = v
                    .get("user")
                    .and_then(Value::as_str)
                    .filter(|u| !u.is_empty())
                    .unwrap_or("root")
                    .to_owned();
                by_id.insert(
                    id.clone(),
                    WslTarget {
                        machine_id: id,
                        name,
                        distro: distro.to_owned(),
                        user,
                    },
                );
            }
        }
    }

    for m in db_machines {
        if by_id.contains_key(&m.id) {
            continue;
        }
        if let Some((user, distro)) = parse_wsl_host(&m.host) {
            by_id.insert(
                m.id.clone(),
                WslTarget {
                    machine_id: m.id.clone(),
                    name: m.name.clone(),
                    distro,
                    user,
                },
            );
        }
    }

    by_id.into_values().collect()
}

/// Detect the local machine ID from `outpost.sqlite` in `db_dir` (checking WSL targets when in WSL).
pub fn detect_local_machine_id_from_outpost_db(db_dir: &Path) -> Option<String> {
    let outpost_db = db_dir.join("outpost.sqlite");
    if !outpost_db.is_file() {
        return None;
    }
    let (conn, _) = open_readonly(&outpost_db).ok()?;

    if is_wsl() {
        let distro = std::env::var("WSL_DISTRO_NAME").ok();
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .ok();
        if let Ok(mut stmt) = conn.prepare("SELECT id, target_json FROM targets WHERE kind = 'wsl'")
            && let Ok(rows) = stmt.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })
        {
            let mut fallback: Option<String> = None;
            for (id, raw) in rows.flatten() {
                if fallback.is_none() {
                    fallback = Some(id.clone());
                }
                if let Ok(v) = serde_json::from_str::<Value>(&raw) {
                    let t_distro = v.get("distro").and_then(Value::as_str);
                    let t_user = v.get("user").and_then(Value::as_str);
                    let distro_ok = distro
                        .as_deref()
                        .is_none_or(|d| t_distro.is_some_and(|td| td.eq_ignore_ascii_case(d)));
                    let user_ok = match (user.as_deref(), t_user) {
                        (Some(u), Some(tu)) if !tu.is_empty() => u == tu,
                        _ => true,
                    };
                    if distro_ok && user_ok {
                        return Some(id);
                    }
                }
            }
            if fallback.is_some() {
                return fallback;
            }
        }
    }

    if let Ok(Some(id)) = conn
        .query_row(
            "SELECT local_node_id FROM workspace_meta WHERE local_node_id IS NOT NULL LIMIT 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
        && !id.is_empty()
    {
        return Some(id);
    }
    conn.query_row(
        "SELECT id FROM targets WHERE kind = 'local' LIMIT 1",
        [],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
}

pub struct DbInspection {
    pub overview: DatabaseOverview,
    pub sources: Vec<DbSourceInfo>,
    pub warnings: Vec<String>,
}

/// Inspect a `history.sqlite` database in read-only mode using fast single-pass compact-table
/// scans aggregated in RAM (never reads multi-GB `documents.text` / `chunks.text` blobs).
pub fn inspect_database(
    db_path: &Path,
    candidates: Vec<String>,
    preferred_machine_id: Option<&str>,
    detected_local_machine_id: Option<&str>,
) -> DbInspection {
    match inspect_database_inner(
        db_path,
        &candidates,
        preferred_machine_id,
        detected_local_machine_id,
    ) {
        Ok(res) => res,
        Err(err) => {
            let (db_file_bytes, wal_file_bytes, shm_file_bytes) = sqlite_file_sizes(db_path);
            DbInspection {
                overview: DatabaseOverview {
                    available: false,
                    path: Some(db_path.to_string_lossy().into_owned()),
                    discovered_candidates: candidates,
                    schema_version: None,
                    embedding_model: None,
                    db_file_bytes,
                    wal_file_bytes,
                    shm_file_bytes,
                    total_file_bytes: db_file_bytes + wal_file_bytes + shm_file_bytes,
                    page_size: 0,
                    page_count: 0,
                    freelist_pages: 0,
                    freelist_bytes: 0,
                    total_sources: 0,
                    total_messages: 0,
                    truncated_messages: 0,
                    total_documents: 0,
                    orphan_documents: 0,
                    total_chunks: 0,
                    orphan_chunks: 0,
                    total_embedding_windows: 0,
                    total_embeddings: 0,
                    searchable_chunks: 0,
                    embedded_chunks: 0,
                    pending_chunks: 0,
                    document_text_bytes: 0,
                    chunk_text_bytes: 0,
                    vector_raw_bytes: 0,
                    machines: Vec::new(),
                    selected_machine_id: preferred_machine_id.map(str::to_owned),
                    detected_local_machine_id: detected_local_machine_id.map(str::to_owned),
                    error: Some(err.to_string()),
                },
                sources: Vec::new(),
                warnings: Vec::new(),
            }
        }
    }
}

pub fn empty_overview(
    candidates: Vec<String>,
    detected_local_machine_id: Option<&str>,
) -> DatabaseOverview {
    DatabaseOverview {
        available: false,
        path: None,
        discovered_candidates: candidates,
        schema_version: None,
        embedding_model: None,
        db_file_bytes: 0,
        wal_file_bytes: 0,
        shm_file_bytes: 0,
        total_file_bytes: 0,
        page_size: 0,
        page_count: 0,
        freelist_pages: 0,
        freelist_bytes: 0,
        total_sources: 0,
        total_messages: 0,
        truncated_messages: 0,
        total_documents: 0,
        orphan_documents: 0,
        total_chunks: 0,
        orphan_chunks: 0,
        total_embedding_windows: 0,
        total_embeddings: 0,
        searchable_chunks: 0,
        embedded_chunks: 0,
        pending_chunks: 0,
        document_text_bytes: 0,
        chunk_text_bytes: 0,
        vector_raw_bytes: 0,
        machines: Vec::new(),
        selected_machine_id: None,
        detected_local_machine_id: detected_local_machine_id.map(str::to_owned),
        error: None,
    }
}

fn wsl_expected_host_prefix() -> Option<String> {
    if !is_wsl() {
        return None;
    }
    let distro = std::env::var("WSL_DISTRO_NAME").ok()?;
    let user = std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .ok();
    Some(match user {
        Some(u) if !u.is_empty() => format!("wsl:{u}@{distro}"),
        _ => format!("wsl:{distro}"),
    })
}

fn inspect_database_inner(
    db_path: &Path,
    candidates: &[String],
    preferred_machine_id: Option<&str>,
    detected_local_machine_id: Option<&str>,
) -> Result<DbInspection> {
    let (conn, used_immutable) = open_readonly(db_path)?;
    let (db_file_bytes, wal_file_bytes, shm_file_bytes) = sqlite_file_sizes(db_path);
    let mut warnings = Vec::new();

    if used_immutable {
        let wal_mb = wal_file_bytes as f64 / (1024.0 * 1024.0);
        warnings.push(format!(
            "Opened Windows DrvFs database in safe immutable read-only snapshot mode (active Windows WAL: {wal_mb:.1} MiB). \
             You can browse & inspect freely; quit Outpost on Windows before deleting from history.sqlite or running VACUUM."
        ));
    }

    let has_sources: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='sources')",
        [],
        |r| r.get(0),
    )?;
    if !has_sources {
        return Err(anyhow!(
            "{} is not an Outpost history database (missing `sources` table).",
            db_path.display()
        ));
    }

    let page_size: u64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
    let page_count: u64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
    let freelist_pages: u64 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
    let freelist_bytes = freelist_pages.saturating_mul(page_size);

    let schema_version: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'schema'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let embedding_model: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'embedding_model'",
            [],
            |r| r.get(0),
        )
        .optional()?;

    let has_windows: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='embedding_windows')",
        [],
        |r| r.get(0),
    )?;

    // 1. Read all `sources` (typically a few hundred to a few thousand rows).
    let wsl_host = wsl_expected_host_prefix();
    let mut sources: Vec<DbSourceInfo> = Vec::new();
    let mut source_idx: HashMap<String, usize> = HashMap::new();
    let mut machines_map: BTreeMap<String, DbMachineSummary> = BTreeMap::new();

    {
        let mut stmt = conn.prepare(
            "SELECT id, machine, machine_id, session_id, tool, native_id, title, cwd,
                    source, checkpoint, outpost_session, forked_from, parent_id, first_at
             FROM sources",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let source_key: String = r.get(0)?;
            let machine_raw: String = r.get(1)?;
            let machine_id: String = r.get(2)?;
            let session_id: String = r.get(3)?;
            let tool: String = r.get(4)?;
            let native_id: String = r.get(5)?;
            let title: String = r.get(6)?;
            let cwd: String = r.get(7)?;
            let source_raw: String = r.get(8)?;
            let checkpoint_raw: Option<String> = r.get(9)?;
            let outpost_session: Option<String> = r.get(10)?;
            let forked_from: Option<String> = r.get(11)?;
            let parent_id: Option<String> = r.get(12)?;
            let first_at: Option<String> = r.get(13)?;

            let machine_val: Value = serde_json::from_str(&machine_raw).unwrap_or(Value::Null);
            let machine_name = machine_val
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or(&machine_id)
                .to_owned();
            let machine_host = machine_val
                .get("host")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();

            let src_val: Value = serde_json::from_str(&source_raw).unwrap_or(Value::Null);
            let home = src_val
                .get("home")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let path = src_val
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();

            let cp: Option<HistoryCheckpoint> = checkpoint_raw
                .as_deref()
                .and_then(|raw| serde_json::from_str(raw).ok());

            let is_local = detected_local_machine_id
                .is_some_and(|local_id| local_id == machine_id)
                || match wsl_host.as_deref() {
                    Some(wh) => machine_host.eq_ignore_ascii_case(wh),
                    None => machine_host == "localhost",
                };

            let mentry = machines_map
                .entry(machine_id.clone())
                .or_insert_with(|| DbMachineSummary {
                    id: machine_id.clone(),
                    name: machine_name.clone(),
                    host: machine_host.clone(),
                    is_local,
                    sources: 0,
                    messages: 0,
                    searchable_chunks: 0,
                    embedded_chunks: 0,
                    pending_chunks: 0,
                });
            mentry.sources += 1;

            let idx = sources.len();
            source_idx.insert(source_key.clone(), idx);
            sources.push(DbSourceInfo {
                source_key,
                machine_id,
                machine_name,
                machine_host,
                session_id,
                tool,
                native_id,
                home,
                path,
                title,
                cwd,
                outpost_session,
                forked_from,
                parent_id,
                first_at,
                checkpoint_offset: cp.as_ref().map(|c| c.offset),
                checkpoint_size: cp.as_ref().map(|c| c.size),
                checkpoint_source_size: cp.as_ref().map(|c| c.source_size),
                checkpoint_modified: cp.map(|c| c.modified),
                ..Default::default()
            });
        }
    }

    // 2. Single-pass read of `messages` (compact integer/short-string columns only — zero blob reads).
    //    Build per-source counts, doc -> set of source indices, and doc estimated char size.
    let mut total_messages: u64 = 0;
    let mut truncated_messages: u64 = 0;
    let mut doc_to_sources: HashMap<i64, Vec<usize>> = HashMap::new();
    let mut doc_chars: HashMap<i64, u64> = HashMap::new();

    {
        let mut stmt = conn.prepare(
            "SELECT source_id, document_id, truncated, source_chars, timestamp FROM messages",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let sid: String = r.get(0)?;
            let doc_id: i64 = r.get(1)?;
            let trunc: i64 = r.get(2)?;
            let chars: i64 = r.get(3)?;
            let ts: Option<String> = r.get(4)?;

            total_messages += 1;
            if trunc != 0 {
                truncated_messages += 1;
            }
            let Some(&sidx) = source_idx.get(&sid) else {
                continue;
            };
            let s = &mut sources[sidx];
            s.message_count += 1;
            if trunc != 0 {
                s.truncated_messages += 1;
            }
            if let Some(t) = ts
                && s.last_at.as_deref().is_none_or(|cur| t.as_str() > cur)
            {
                s.last_at = Some(t);
            }
            if let Some(m) = machines_map.get_mut(&s.machine_id) {
                m.messages += 1;
            }

            let entry = doc_to_sources.entry(doc_id).or_default();
            if !entry.contains(&sidx) {
                entry.push(sidx);
            }
            let capped_chars = (chars.max(0) as u64).min(1_048_576);
            doc_chars
                .entry(doc_id)
                .and_modify(|v| *v = (*v).max(capped_chars))
                .or_insert(capped_chars);
        }
    }

    // Roll up per-source document counts & exclusive document text byte estimates (2 bytes/char: text + normalized).
    let mut document_text_bytes: u64 = 0;
    for (&doc_id, sidxs) in &doc_to_sources {
        let est_bytes = doc_chars.get(&doc_id).copied().unwrap_or(0).saturating_mul(2);
        document_text_bytes = document_text_bytes.saturating_add(est_bytes);
        let exclusive = sidxs.len() == 1;
        for &sidx in sidxs {
            let s = &mut sources[sidx];
            s.document_count += 1;
            s.text_bytes = s.text_bytes.saturating_add(est_bytes);
            if exclusive {
                s.exclusive_documents += 1;
                s.estimated_db_bytes = s.estimated_db_bytes.saturating_add(est_bytes);
            }
        }
    }

    // 3. Single-pass read of `machine_chunks` (compact WITHOUT ROWID table).
    let mut machine_chunk_state: HashMap<(String, i64), bool> = HashMap::new();
    let mut distinct_searchable: HashSet<i64> = HashSet::new();
    let mut distinct_embedded: HashSet<i64> = HashSet::new();
    let mut distinct_pending: HashSet<i64> = HashSet::new();
    {
        let mut stmt = conn.prepare("SELECT machine_id, chunk_id, embedded FROM machine_chunks")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let mid: String = r.get(0)?;
            let cid: i64 = r.get(1)?;
            let emb: bool = r.get::<_, i64>(2)? != 0;
            distinct_searchable.insert(cid);
            if emb {
                distinct_embedded.insert(cid);
            } else {
                distinct_pending.insert(cid);
            }
            if let Some(m) = machines_map.get_mut(&mid) {
                m.searchable_chunks += 1;
                if emb {
                    m.embedded_chunks += 1;
                } else {
                    m.pending_chunks += 1;
                }
            }
            machine_chunk_state.insert((mid, cid), emb);
        }
    }

    // 4. Single-pass read of `embedding_windows` (compact integer table).
    let mut chunk_vec_counts: HashMap<i64, u64> = HashMap::new();
    let mut total_embedding_windows: u64 = 0;
    if has_windows {
        let mut stmt = conn.prepare("SELECT chunk_id FROM embedding_windows")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let cid: i64 = r.get(0)?;
            total_embedding_windows += 1;
            *chunk_vec_counts.entry(cid).or_insert(0) += 1;
        }
    }

    // 5. Single-pass read of `document_chunks` (compact integer pairs) -> chunk -> source indices.
    let mut chunk_to_sources: HashMap<i64, Vec<usize>> = HashMap::new();
    let mut referenced_chunks: HashSet<i64> = HashSet::new();
    {
        let mut stmt = conn.prepare("SELECT document_id, chunk_id FROM document_chunks")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let doc_id: i64 = r.get(0)?;
            let chunk_id: i64 = r.get(1)?;
            referenced_chunks.insert(chunk_id);
            if let Some(sidxs) = doc_to_sources.get(&doc_id) {
                let entry = chunk_to_sources.entry(chunk_id).or_default();
                for &sidx in sidxs {
                    if !entry.contains(&sidx) {
                        entry.push(sidx);
                    }
                }
            }
        }
    }

    for (&chunk_id, sidxs) in &chunk_to_sources {
        let vecs = if has_windows {
            chunk_vec_counts.get(&chunk_id).copied().unwrap_or(0)
        } else {
            u64::from(distinct_embedded.contains(&chunk_id))
        };
        let exclusive = sidxs.len() == 1;
        for &sidx in sidxs {
            let mid = sources[sidx].machine_id.clone();
            let s = &mut sources[sidx];
            s.total_chunks += 1;
            if let Some(&emb) = machine_chunk_state.get(&(mid, chunk_id)) {
                s.searchable_chunks += 1;
                if emb {
                    s.embedded_chunks += 1;
                } else {
                    s.pending_chunks += 1;
                }
            }
            s.embedding_vectors = s.embedding_vectors.saturating_add(vecs);
            s.vector_bytes = s
                .vector_bytes
                .saturating_add(vecs.saturating_mul(VECTOR_BYTES_RAW));
            if exclusive {
                let excl_bytes = CHUNK_OVERHEAD_ESTIMATED
                    .saturating_add(vecs.saturating_mul(VECTOR_BYTES_ESTIMATED));
                s.estimated_db_bytes = s.estimated_db_bytes.saturating_add(excl_bytes);
            }
        }
    }

    // Fast index-only counts for total documents & total chunks (for orphan calculation).
    let total_documents: u64 =
        conn.query_row("SELECT COUNT(*) FROM documents", [], |r| r.get(0))?;
    let total_chunks: u64 = conn.query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))?;
    let orphan_documents = total_documents.saturating_sub(doc_to_sources.len() as u64);
    let orphan_chunks = total_chunks.saturating_sub(referenced_chunks.len() as u64);

    let total_embeddings = if has_windows {
        total_embedding_windows
    } else {
        conn.query_row("SELECT COUNT(*) FROM embeddings", [], |r| r.get(0))
            .unwrap_or(distinct_embedded.len() as u64)
    };
    let vector_raw_bytes = total_embeddings.saturating_mul(VECTOR_BYTES_RAW);
    let chunk_text_bytes = total_chunks.saturating_mul(CHUNK_OVERHEAD_ESTIMATED);

    let machines: Vec<DbMachineSummary> = machines_map.into_values().collect();
    let effective_local_id = detected_local_machine_id
        .map(str::to_owned)
        .or_else(|| {
            if let Some(ref wh) = wsl_host {
                machines
                    .iter()
                    .find(|m| m.host.eq_ignore_ascii_case(wh))
                    .map(|m| m.id.clone())
            } else {
                None
            }
        })
        .or_else(|| {
            if is_wsl() {
                machines
                    .iter()
                    .find(|m| m.host.starts_with("wsl:"))
                    .map(|m| m.id.clone())
            } else {
                machines
                    .iter()
                    .find(|m| m.host == "localhost")
                    .map(|m| m.id.clone())
            }
        })
        .or_else(|| {
            if machines.len() == 1 {
                Some(machines[0].id.clone())
            } else {
                None
            }
        });
    let selected_machine_id = if cfg!(windows) {
        // On Windows, `outpost-history-manager.exe` can scan BOTH local Windows AND enrolled WSL
        // distros simultaneously via `\\wsl.localhost\<distro>`, so default to All when WSL exists.
        preferred_machine_id.map(str::to_owned).or_else(|| {
            let has_wsl = machines.iter().any(|m| m.host.starts_with("wsl:"));
            if has_wsl {
                None
            } else {
                effective_local_id.clone()
            }
        })
    } else {
        preferred_machine_id
            .map(str::to_owned)
            .or_else(|| effective_local_id.clone())
    };

    let total_sources = sources.len() as u64;

    Ok(DbInspection {
        overview: DatabaseOverview {
            available: true,
            path: Some(db_path.to_string_lossy().into_owned()),
            discovered_candidates: candidates.to_vec(),
            schema_version,
            embedding_model,
            db_file_bytes,
            wal_file_bytes,
            shm_file_bytes,
            total_file_bytes: db_file_bytes + wal_file_bytes + shm_file_bytes,
            page_size,
            page_count,
            freelist_pages,
            freelist_bytes,
            total_sources,
            total_messages,
            truncated_messages,
            total_documents,
            orphan_documents,
            total_chunks,
            orphan_chunks,
            total_embedding_windows,
            total_embeddings,
            searchable_chunks: distinct_searchable.len() as u64,
            embedded_chunks: distinct_embedded.len() as u64,
            pending_chunks: distinct_pending.len() as u64,
            document_text_bytes,
            chunk_text_bytes,
            vector_raw_bytes,
            machines,
            selected_machine_id,
            detected_local_machine_id: effective_local_id,
            error: None,
        },
        sources,
        warnings,
    })
}

/// Preview first non-tool messages for a source stored in `history.sqlite`.
pub fn preview_db_source(
    db_path: &Path,
    source_key: &str,
    max_snippets: usize,
) -> Result<(u64, Vec<MessageSnippet>)> {
    let (conn, _) = open_readonly(db_path)?;
    let total: u64 = conn.query_row(
        "SELECT COUNT(*) FROM messages WHERE source_id = ?1",
        [source_key],
        |r| r.get(0),
    )?;
    let mut stmt = conn.prepare(
        "SELECT m.role, m.kind, m.timestamp, substr(d.text, 1, 420), length(d.text)
         FROM messages m
         JOIN documents d ON d.id = m.document_id
         WHERE m.source_id = ?1 AND m.role <> 'tool'
         ORDER BY m.position ASC
         LIMIT ?2",
    )?;
    let mut snippets = Vec::new();
    let mut rows = stmt.query(params![source_key, max_snippets as i64])?;
    while let Some(r) = rows.next()? {
        let role: String = r.get(0)?;
        let kind: String = r.get(1)?;
        let timestamp: Option<String> = r.get(2)?;
        let raw: String = r.get(3)?;
        let full_len: i64 = r.get(4)?;
        let clipped: String = raw.trim().chars().take(400).collect();
        snippets.push(MessageSnippet {
            role,
            kind,
            timestamp,
            text: clipped,
            truncated: full_len > 400,
        });
    }
    if snippets.is_empty() && total > 0 {
        let mut fallback = conn.prepare(
            "SELECT m.role, m.kind, m.timestamp, substr(d.text, 1, 420), length(d.text)
             FROM messages m
             JOIN documents d ON d.id = m.document_id
             WHERE m.source_id = ?1
             ORDER BY m.position ASC
             LIMIT ?2",
        )?;
        let mut rows = fallback.query(params![source_key, max_snippets as i64])?;
        while let Some(r) = rows.next()? {
            let role: String = r.get(0)?;
            let kind: String = r.get(1)?;
            let timestamp: Option<String> = r.get(2)?;
            let raw: String = r.get(3)?;
            let full_len: i64 = r.get(4)?;
            let clipped: String = raw.trim().chars().take(400).collect();
            snippets.push(MessageSnippet {
                role,
                kind,
                timestamp,
                text: clipped,
                truncated: full_len > 400,
            });
        }
    }
    Ok((total, snippets))
}

#[derive(Debug, Default)]
pub struct DbDeletePreviewStats {
    pub sources: usize,
    pub messages: u64,
    pub exclusive_documents: u64,
    pub shared_documents_preserved: u64,
    pub exclusive_chunks: u64,
    pub shared_chunks_preserved: u64,
    pub exclusive_vectors: u64,
    pub estimated_reclaim_bytes: u64,
}

/// Fast set-level impact calculation for deleting `source_keys` from `history.sqlite`
/// (uses `messages.source_chars` + integer indexes; never scans multi-GB text blobs).
pub fn preview_db_deletion(
    db_path: &Path,
    source_keys: &[String],
) -> Result<DbDeletePreviewStats> {
    if source_keys.is_empty() {
        return Ok(DbDeletePreviewStats::default());
    }
    let (conn, _) = open_readonly(db_path)?;
    let unique: HashSet<&str> = source_keys.iter().map(String::as_str).collect();
    let json_keys = serde_json::to_string(&unique.iter().copied().collect::<Vec<_>>())?;

    let sources: usize = conn.query_row(
        "SELECT COUNT(*) FROM sources WHERE id IN (SELECT value FROM json_each(?1))",
        [&json_keys],
        |r| r.get::<_, i64>(0),
    )? as usize;

    let messages: u64 = conn.query_row(
        "SELECT COUNT(*) FROM messages WHERE source_id IN (SELECT value FROM json_each(?1))",
        [&json_keys],
        |r| r.get(0),
    )?;

    let (exclusive_documents, shared_documents_preserved, excl_doc_chars): (u64, u64, u64) = conn
        .query_row(
            "WITH target_sources AS (SELECT value AS id FROM json_each(?1)),
                  touched_docs AS (
                      SELECT document_id, MAX(MIN(source_chars, 1048576)) AS chars
                      FROM messages
                      WHERE source_id IN (SELECT id FROM target_sources)
                      GROUP BY document_id
                  ),
                  surviving_docs AS (
                      SELECT DISTINCT document_id FROM messages
                      WHERE document_id IN (SELECT document_id FROM touched_docs)
                        AND source_id NOT IN (SELECT id FROM target_sources)
                  )
             SELECT SUM(CASE WHEN sd.document_id IS NULL THEN 1 ELSE 0 END),
                    SUM(CASE WHEN sd.document_id IS NOT NULL THEN 1 ELSE 0 END),
                    COALESCE(SUM(CASE WHEN sd.document_id IS NULL THEN td.chars ELSE 0 END), 0)
             FROM touched_docs td
             LEFT JOIN surviving_docs sd ON sd.document_id = td.document_id",
            [&json_keys],
            |r| {
                Ok((
                    r.get::<_, Option<u64>>(0)?.unwrap_or(0),
                    r.get::<_, Option<u64>>(1)?.unwrap_or(0),
                    r.get::<_, Option<u64>>(2)?.unwrap_or(0),
                ))
            },
        )?;

    let has_windows: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='embedding_windows')",
        [],
        |r| r.get(0),
    )?;

    let chunk_sql = if has_windows {
        "WITH target_sources AS (SELECT value AS id FROM json_each(?1)),
              touched_docs AS (
                  SELECT DISTINCT document_id FROM messages WHERE source_id IN (SELECT id FROM target_sources)
              ),
              deleted_docs AS (
                  SELECT document_id FROM touched_docs
                  WHERE document_id NOT IN (
                      SELECT DISTINCT document_id FROM messages
                      WHERE document_id IN (SELECT document_id FROM touched_docs)
                        AND source_id NOT IN (SELECT id FROM target_sources)
                  )
              ),
              touched_chunks AS (
                  SELECT DISTINCT chunk_id FROM document_chunks WHERE document_id IN (SELECT document_id FROM touched_docs)
              ),
              surviving_chunks AS (
                  SELECT DISTINCT dc.chunk_id
                  FROM document_chunks dc
                  WHERE dc.chunk_id IN (SELECT chunk_id FROM touched_chunks)
                    AND dc.document_id NOT IN (SELECT document_id FROM deleted_docs)
                    AND EXISTS (SELECT 1 FROM messages m WHERE m.document_id = dc.document_id AND m.source_id NOT IN (SELECT id FROM target_sources))
              ),
              chunk_vecs AS (
                  SELECT chunk_id, COUNT(*) AS vec_cnt FROM embedding_windows
                  WHERE chunk_id IN (SELECT chunk_id FROM touched_chunks)
                  GROUP BY chunk_id
              )
         SELECT SUM(CASE WHEN sc.chunk_id IS NULL THEN 1 ELSE 0 END),
                SUM(CASE WHEN sc.chunk_id IS NOT NULL THEN 1 ELSE 0 END),
                COALESCE(SUM(CASE WHEN sc.chunk_id IS NULL THEN COALESCE(cv.vec_cnt, 0) ELSE 0 END), 0)
         FROM touched_chunks tc
         LEFT JOIN surviving_chunks sc ON sc.chunk_id = tc.chunk_id
         LEFT JOIN chunk_vecs cv ON cv.chunk_id = tc.chunk_id"
    } else {
        "WITH target_sources AS (SELECT value AS id FROM json_each(?1)),
              touched_docs AS (
                  SELECT DISTINCT document_id FROM messages WHERE source_id IN (SELECT id FROM target_sources)
              ),
              deleted_docs AS (
                  SELECT document_id FROM touched_docs
                  WHERE document_id NOT IN (
                      SELECT DISTINCT document_id FROM messages
                      WHERE document_id IN (SELECT document_id FROM touched_docs)
                        AND source_id NOT IN (SELECT id FROM target_sources)
                  )
              ),
              touched_chunks AS (
                  SELECT DISTINCT chunk_id FROM document_chunks WHERE document_id IN (SELECT document_id FROM touched_docs)
              ),
              surviving_chunks AS (
                  SELECT DISTINCT dc.chunk_id
                  FROM document_chunks dc
                  WHERE dc.chunk_id IN (SELECT chunk_id FROM touched_chunks)
                    AND dc.document_id NOT IN (SELECT document_id FROM deleted_docs)
                    AND EXISTS (SELECT 1 FROM messages m WHERE m.document_id = dc.document_id AND m.source_id NOT IN (SELECT id FROM target_sources))
              )
         SELECT SUM(CASE WHEN sc.chunk_id IS NULL THEN 1 ELSE 0 END),
                SUM(CASE WHEN sc.chunk_id IS NOT NULL THEN 1 ELSE 0 END),
                0
         FROM touched_chunks tc
         LEFT JOIN surviving_chunks sc ON sc.chunk_id = tc.chunk_id"
    };

    let (exclusive_chunks, shared_chunks_preserved, exclusive_vectors): (u64, u64, u64) =
        conn.query_row(chunk_sql, [&json_keys], |r| {
            Ok((
                r.get::<_, Option<u64>>(0)?.unwrap_or(0),
                r.get::<_, Option<u64>>(1)?.unwrap_or(0),
                r.get::<_, Option<u64>>(2)?.unwrap_or(0),
            ))
        })?;

    let estimated_reclaim_bytes = excl_doc_chars
        .saturating_mul(2)
        .saturating_add(exclusive_chunks.saturating_mul(CHUNK_OVERHEAD_ESTIMATED))
        .saturating_add(exclusive_vectors.saturating_mul(VECTOR_BYTES_ESTIMATED));

    Ok(DbDeletePreviewStats {
        sources,
        messages,
        exclusive_documents,
        shared_documents_preserved,
        exclusive_chunks,
        shared_chunks_preserved,
        exclusive_vectors,
        estimated_reclaim_bytes,
    })
}

#[derive(Debug, Default)]
pub struct DbDeleteOutcome {
    pub sources_deleted: usize,
    pub messages_deleted: u64,
    pub documents_deleted: u64,
    pub chunks_deleted: u64,
    pub vectors_deleted: u64,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub vacuumed: bool,
    pub warnings: Vec<String>,
}

/// Atomically delete `source_keys` from `history.sqlite`, garbage-collect all unreferenced
/// `documents`, `document_chunks`, `chunks`, `chunks_fts` entries, `embedding_windows`, and
/// `vec0` `embeddings`, and optionally run `VACUUM` + WAL truncate checkpoint.
pub fn delete_sources_and_gc(
    db_path: &Path,
    source_keys: &[String],
    vacuum: bool,
) -> Result<DbDeleteOutcome> {
    let (b_main, b_wal, b_shm) = sqlite_file_sizes(db_path);
    let bytes_before = b_main + b_wal + b_shm;

    let mut conn = open_readwrite(db_path)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

    let mut sources_deleted = 0usize;
    let mut messages_deleted = 0u64;

    if !source_keys.is_empty() {
        tx.execute_batch(
            "DROP TABLE IF EXISTS temp._hm_del_sources;
             CREATE TEMP TABLE _hm_del_sources (id TEXT PRIMARY KEY);",
        )?;
        {
            let mut ins = tx.prepare("INSERT OR IGNORE INTO _hm_del_sources(id) VALUES (?1)")?;
            for key in source_keys {
                ins.execute([key])?;
            }
        }

        messages_deleted = tx.query_row(
            "SELECT COUNT(*) FROM messages WHERE source_id IN (SELECT id FROM _hm_del_sources)",
            [],
            |r| r.get(0),
        )?;

        tx.execute(
            "UPDATE sources
             SET parent_id = NULL, fork_identity = NULL, fork_position = NULL
             WHERE parent_id IN (SELECT id FROM _hm_del_sources)
               AND id NOT IN (SELECT id FROM _hm_del_sources)",
            [],
        )?;

        sources_deleted = tx.execute(
            "DELETE FROM sources WHERE id IN (SELECT id FROM _hm_del_sources)",
            [],
        )?;

        tx.execute("DROP TABLE temp._hm_del_sources", [])?;
    }

    tx.execute("DELETE FROM machine_chunks WHERE refs <= 0", [])?;

    let (documents_deleted, chunks_deleted, vectors_deleted) = gc_orphans_in_tx(&tx)?;
    tx.commit()?;

    let mut warnings = Vec::new();
    let vacuumed = if vacuum {
        match run_vacuum(&conn) {
            Ok(()) => true,
            Err(err) => {
                let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
                warnings.push(format!(
                    "Deleted records & garbage-collected orphans successfully, but SQLite VACUUM was skipped ({err}). Freed pages are now reusable in SQLite's freelist; run 'GC & Vacuum DB' when Outpost is idle/closed to shrink the file on disk."
                ));
                false
            }
        }
    } else {
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        false
    };

    drop(conn);
    let (a_main, a_wal, a_shm) = sqlite_file_sizes(db_path);
    let bytes_after = a_main + a_wal + a_shm;

    Ok(DbDeleteOutcome {
        sources_deleted,
        messages_deleted,
        documents_deleted,
        chunks_deleted,
        vectors_deleted,
        bytes_before,
        bytes_after,
        vacuumed,
        warnings,
    })
}

/// Garbage-collect any already-orphaned `documents`, `chunks`, `chunks_fts`, `embedding_windows`,
/// and `vec0` `embeddings`, then `VACUUM`.
pub fn gc_and_vacuum(db_path: &Path) -> Result<GcReport> {
    let (b_main, b_wal, b_shm) = sqlite_file_sizes(db_path);
    let db_bytes_before = b_main + b_wal + b_shm;

    let mut conn = open_readwrite(db_path)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute("DELETE FROM machine_chunks WHERE refs <= 0", [])?;
    let (orphan_documents_deleted, orphan_chunks_deleted, orphan_vectors_deleted) =
        gc_orphans_in_tx(&tx)?;
    tx.commit()?;

    let mut warnings = Vec::new();
    let db_vacuumed = match run_vacuum(&conn) {
        Ok(()) => true,
        Err(err) => {
            warnings.push(format!(
                "Orphan cleanup succeeded, but VACUUM could not acquire an exclusive lock ({err})."
            ));
            false
        }
    };

    drop(conn);
    let (a_main, a_wal, a_shm) = sqlite_file_sizes(db_path);
    let db_bytes_after = a_main + a_wal + a_shm;

    Ok(GcReport {
        orphan_documents_deleted,
        orphan_chunks_deleted,
        orphan_vectors_deleted,
        db_bytes_before,
        db_bytes_after,
        db_vacuumed,
        warnings,
    })
}

fn gc_orphans_in_tx(tx: &rusqlite::Transaction<'_>) -> Result<(u64, u64, u64)> {
    tx.execute_batch(
        "DROP TABLE IF EXISTS temp._hm_orphan_docs;
         CREATE TEMP TABLE _hm_orphan_docs AS
         SELECT d.id FROM documents d
         WHERE NOT EXISTS (SELECT 1 FROM messages m WHERE m.document_id = d.id);",
    )?;
    let docs_deleted =
        tx.query_row("SELECT COUNT(*) FROM _hm_orphan_docs", [], |r| r.get::<_, u64>(0))?;
    if docs_deleted > 0 {
        tx.execute(
            "DELETE FROM document_chunks WHERE document_id IN (SELECT id FROM _hm_orphan_docs)",
            [],
        )?;
        tx.execute(
            "DELETE FROM documents WHERE id IN (SELECT id FROM _hm_orphan_docs)",
            [],
        )?;
    }
    tx.execute("DROP TABLE temp._hm_orphan_docs", [])?;

    tx.execute_batch(
        "DROP TABLE IF EXISTS temp._hm_orphan_chunks;
         CREATE TEMP TABLE _hm_orphan_chunks AS
         SELECT c.id, c.normalized FROM chunks c
         WHERE NOT EXISTS (SELECT 1 FROM document_chunks dc WHERE dc.chunk_id = c.id);",
    )?;
    let chunks_deleted =
        tx.query_row("SELECT COUNT(*) FROM _hm_orphan_chunks", [], |r| r.get::<_, u64>(0))?;

    let has_windows: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='embedding_windows')",
        [],
        |r| r.get(0),
    )?;

    let mut vectors_deleted = 0u64;
    if chunks_deleted > 0 {
        if has_windows {
            vectors_deleted = tx.execute(
                "DELETE FROM embeddings
                 WHERE chunk_id IN (
                     SELECT w.id FROM embedding_windows w
                     WHERE w.chunk_id IN (SELECT id FROM _hm_orphan_chunks)
                 )",
                [],
            )? as u64;
            tx.execute(
                "DELETE FROM embedding_windows WHERE chunk_id IN (SELECT id FROM _hm_orphan_chunks)",
                [],
            )?;
        } else {
            vectors_deleted = tx.execute(
                "DELETE FROM embeddings WHERE chunk_id IN (SELECT id FROM _hm_orphan_chunks)",
                [],
            )? as u64;
        }
        tx.execute(
            "DELETE FROM machine_chunks WHERE chunk_id IN (SELECT id FROM _hm_orphan_chunks)",
            [],
        )?;
        tx.execute(
            "INSERT INTO chunks_fts(chunks_fts, rowid, normalized)
             SELECT 'delete', id, normalized FROM _hm_orphan_chunks",
            [],
        )?;
        tx.execute(
            "DELETE FROM chunks WHERE id IN (SELECT id FROM _hm_orphan_chunks)",
            [],
        )?;
    }
    tx.execute("DROP TABLE temp._hm_orphan_chunks", [])?;

    if has_windows {
        let extra_vecs = tx
            .execute(
                "DELETE FROM embeddings WHERE chunk_id NOT IN (SELECT id FROM embedding_windows)",
                [],
            )
            .unwrap_or(0) as u64;
        vectors_deleted = vectors_deleted.saturating_add(extra_vecs);
    }

    Ok((docs_deleted, chunks_deleted, vectors_deleted))
}

fn run_vacuum(conn: &Connection) -> Result<()> {
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    conn.execute_batch("VACUUM;")?;
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
    Ok(())
}

/// Normalize text identically to Outpost's `history/store.rs` (NFKC + lowercase).
fn normalize_text(text: &str) -> String {
    text.nfkc().collect::<String>().to_lowercase()
}

/// Split query string into search terms, keeping `"quoted phrases"` intact.
fn parse_search_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in query.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                if !in_quotes && !cur.trim().is_empty() {
                    terms.push(normalize_text(cur.trim()));
                    cur.clear();
                }
            }
            c if c.is_whitespace() && !in_quotes => {
                if !cur.trim().is_empty() {
                    terms.push(normalize_text(cur.trim()));
                    cur.clear();
                }
            }
            other => cur.push(other),
        }
    }
    if !cur.trim().is_empty() {
        terms.push(normalize_text(cur.trim()));
    }
    terms.sort();
    terms.dedup();
    terms
}

#[derive(Debug, Clone)]
pub struct DbContentHit {
    pub source_key: String,
    pub hit_count: u64,
    pub user_hit_count: u64,
    pub match_reasons: Vec<String>,
    pub snippet: Option<String>,
}

/// Full-text search across all indexed conversations in `history.sqlite` using `chunks_fts`
/// (FTS5 trigram) + source metadata (`title`, `cwd`, `path`, `native_id`), with optional
/// Outpost session timeline & fork lineage expansion.
///
/// `role_filter`: `"conversation"` (`user` + `assistant`, default), `"user"`, or `"all"` (incl. `tool`).
pub fn search_sources_content(
    db_path: &Path,
    query: &str,
    role_filter: &str,
    include_lineage: bool,
    whole_word: bool,
) -> Result<Vec<DbContentHit>> {
    let terms = parse_search_terms(query);
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let (conn, _) = open_readonly(db_path)?;

    let role_clause = match role_filter {
        "user" => "m.role = 'user'",
        "all" => "1 = 1",
        _ => "m.role IN ('user', 'assistant')",
    };

    // For each term, find matching `(source_id -> (msg_hits, user_hits, sample_doc_id))`.
    type TermHitMap = HashMap<String, (u64, u64, Option<i64>)>;
    let mut term_maps: Vec<TermHitMap> = Vec::with_capacity(terms.len());

    for term in &terms {
        let mut map: TermHitMap = HashMap::new();
        let char_len = term.chars().count();
        let use_word_boundary = whole_word && is_ascii_word_term(term);

        if char_len >= 3 {
            // Use FTS5 trigram index on `chunks_fts` (anchor up to 36 chars so CJK overlap always holds).
            let anchor: String = term.chars().take(36).collect();
            let fts_match = format!("\"{}\"", anchor.replace('"', "\"\""));
            let verify_full = anchor != *term;

            let (doc_join, extra_cond, extra_bind) = if use_word_boundary {
                (
                    "JOIN documents d ON d.id = h.document_id",
                    "AND (' ' || d.normalized || ' ') GLOB ?2",
                    Some(format!("*[^a-z0-9]{term}[^a-z0-9]*")),
                )
            } else if verify_full {
                (
                    "JOIN documents d ON d.id = h.document_id",
                    "AND instr(d.normalized, ?2) > 0",
                    Some(term.clone()),
                )
            } else {
                ("", "", None)
            };

            let sql = format!(
                "WITH hits AS (
                     SELECT DISTINCT dc.document_id
                     FROM chunks_fts
                     JOIN document_chunks dc ON dc.chunk_id = chunks_fts.rowid
                     WHERE chunks_fts MATCH ?1
                 )
                 SELECT m.source_id,
                        COUNT(*) AS msg_cnt,
                        SUM(CASE WHEN m.role = 'user' THEN 1 ELSE 0 END) AS user_cnt,
                        MIN(CASE WHEN m.role = 'user' THEN m.document_id END) AS user_doc,
                        MIN(m.document_id) AS any_doc
                 FROM hits h
                 {doc_join}
                 JOIN messages m ON m.document_id = h.document_id
                 WHERE {role_clause} {extra_cond}
                 GROUP BY m.source_id"
            );

            let mut stmt = conn.prepare(&sql)?;
            let mut rows = if let Some(ref b2) = extra_bind {
                stmt.query(params![fts_match, b2])?
            } else {
                stmt.query(params![fts_match])?
            };
            while let Some(r) = rows.next()? {
                let sid: String = r.get(0)?;
                let cnt: u64 = r.get(1)?;
                let ucnt: u64 = r.get(2)?;
                let doc: Option<i64> = r.get::<_, Option<i64>>(3)?.or(r.get::<_, Option<i64>>(4)?);
                map.insert(sid, (cnt, ucnt, doc));
            }
        } else {
            // Short 1–2 char term: match against `sources` metadata.
            let mut stmt = conn.prepare(
                "SELECT id FROM sources
                 WHERE lower(title) LIKE ?1 OR lower(cwd) LIKE ?1 OR lower(source) LIKE ?1",
            )?;
            let like = format!("%{term}%");
            let mut rows = stmt.query([&like])?;
            while let Some(r) = rows.next()? {
                map.insert(r.get::<_, String>(0)?, (0, 0, None));
            }
        }

        // Also include metadata matches (title/cwd/path/native_id) with word boundary when enabled.
        {
            let mut stmt = conn.prepare(
                "SELECT id, title, cwd, native_id, source FROM sources
                 WHERE instr(lower(title), ?1) > 0
                    OR instr(lower(cwd), ?1) > 0
                    OR instr(lower(native_id), ?1) > 0
                    OR instr(lower(source), ?1) > 0",
            )?;
            let mut rows = stmt.query([term])?;
            while let Some(r) = rows.next()? {
                let sid: String = r.get(0)?;
                if use_word_boundary {
                    let hay = format!(
                        "{} {} {} {}",
                        r.get::<_, String>(1).unwrap_or_default(),
                        r.get::<_, String>(2).unwrap_or_default(),
                        r.get::<_, String>(3).unwrap_or_default(),
                        r.get::<_, String>(4).unwrap_or_default(),
                    )
                    .to_lowercase();
                    if find_match_byte(&hay, term, true).is_none() {
                        continue;
                    }
                }
                map.entry(sid).or_insert((0, 0, None));
            }
        }

        term_maps.push(map);
    }

    // Intersect matched sources across all terms (AND at conversation level).
    let mut matched: HashMap<String, (u64, u64, Option<i64>, Vec<String>)> = HashMap::new();
    if let Some((first, rest)) = term_maps.split_first() {
        for (sid, &(cnt, ucnt, doc)) in first {
            if rest.iter().all(|m| m.contains_key(sid)) {
                let mut total_cnt = cnt;
                let mut total_ucnt = ucnt;
                let mut sample_doc = doc;
                for m in rest {
                    let (c, u, d) = m[sid];
                    total_cnt = if total_cnt > 0 && c > 0 {
                        total_cnt.min(c)
                    } else {
                        total_cnt.max(c)
                    };
                    total_ucnt = if total_ucnt > 0 && u > 0 {
                        total_ucnt.min(u)
                    } else {
                        total_ucnt.max(u)
                    };
                    if sample_doc.is_none() {
                        sample_doc = d;
                    }
                }
                let mut reasons = Vec::new();
                if total_cnt > 0 {
                    reasons.push("content".to_owned());
                } else {
                    reasons.push("metadata".to_owned());
                }
                matched.insert(sid.clone(), (total_cnt, total_ucnt, sample_doc, reasons));
            }
        }
    }

    // Optional lineage expansion: include sibling conversations in the same Outpost session or fork tree.
    if include_lineage && !matched.is_empty() {
        let mut all_sources: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
        let mut by_outpost: HashMap<String, Vec<String>> = HashMap::new();
        let mut children_by_parent: HashMap<String, Vec<String>> = HashMap::new();
        {
            let mut stmt = conn.prepare("SELECT id, outpost_session, parent_id FROM sources")?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let id: String = r.get(0)?;
                let os: Option<String> = r.get(1)?;
                let pid: Option<String> = r.get(2)?;
                if let Some(ref o) = os {
                    by_outpost.entry(o.clone()).or_default().push(id.clone());
                }
                if let Some(ref p) = pid {
                    children_by_parent
                        .entry(p.clone())
                        .or_default()
                        .push(id.clone());
                }
                all_sources.insert(id, (os, pid));
            }
        }

        let seed_keys: Vec<String> = matched.keys().cloned().collect();
        let mut queue: Vec<String> = seed_keys;
        let mut visited: HashSet<String> = matched.keys().cloned().collect();
        while let Some(cur) = queue.pop() {
            if let Some((os, pid)) = all_sources.get(&cur) {
                if let Some(o) = os
                    && let Some(sibs) = by_outpost.get(o)
                {
                    for sib in sibs {
                        if visited.insert(sib.clone()) {
                            matched
                                .entry(sib.clone())
                                .or_insert((0, 0, None, vec!["same_outpost_session".to_owned()]));
                            queue.push(sib.clone());
                        }
                    }
                }
                if let Some(p) = pid
                    && visited.insert(p.clone())
                {
                    matched
                        .entry(p.clone())
                        .or_insert((0, 0, None, vec!["fork_lineage".to_owned()]));
                    queue.push(p.clone());
                }
            }
            if let Some(kids) = children_by_parent.get(&cur) {
                for k in kids {
                    if visited.insert(k.clone()) {
                        matched
                            .entry(k.clone())
                            .or_insert((0, 0, None, vec!["fork_lineage".to_owned()]));
                        queue.push(k.clone());
                    }
                }
            }
        }
    }

    // Build snippet around the first query term for matched sources.
    let first_word_boundary = whole_word && is_ascii_word_term(&terms[0]);
    let mut out: Vec<DbContentHit> = matched
        .into_iter()
        .map(|(source_key, (hit_count, user_hit_count, doc_id, match_reasons))| {
            let snippet = doc_id
                .and_then(|did| extract_match_snippet(&conn, did, &terms[0], first_word_boundary));
            DbContentHit {
                source_key,
                hit_count,
                user_hit_count,
                match_reasons,
                snippet,
            }
        })
        .collect();

    out.sort_by(|a, b| {
        b.user_hit_count
            .cmp(&a.user_hit_count)
            .then_with(|| b.hit_count.cmp(&a.hit_count))
            .then_with(|| a.source_key.cmp(&b.source_key))
    });
    Ok(out)
}

fn is_ascii_word_term(term: &str) -> bool {
    !term.is_empty()
        && term.is_ascii()
        && term.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn find_match_byte(hay_lower: &str, needle_lower: &str, whole_word: bool) -> Option<usize> {
    if !whole_word || !is_ascii_word_term(needle_lower) {
        return hay_lower.find(needle_lower);
    }
    let bytes = hay_lower.as_bytes();
    let nlen = needle_lower.len();
    let mut pos = 0usize;
    while let Some(rel) = hay_lower[pos..].find(needle_lower) {
        let start = pos + rel;
        let end = start + nlen;
        let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return Some(start);
        }
        pos = start + 1;
    }
    None
}

fn extract_match_snippet(
    conn: &Connection,
    doc_id: i64,
    needle_lower: &str,
    whole_word: bool,
) -> Option<String> {
    let text: String = conn
        .query_row("SELECT text FROM documents WHERE id = ?1", [doc_id], |r| {
            r.get(0)
        })
        .ok()?;
    let lower = text.to_lowercase();
    let byte_pos = find_match_byte(&lower, needle_lower, whole_word).unwrap_or(0);
    let char_pos = text[..byte_pos.min(text.len())].chars().count();
    let start_char = char_pos.saturating_sub(60);
    let snippet: String = text.chars().skip(start_char).take(180).collect();
    let cleaned = snippet.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(if start_char > 0 {
        format!("…{cleaned}")
    } else {
        cleaned
    })
}

/// Preview matching messages inside `history.sqlite` for a specific source & search query.
pub fn preview_db_source_matches(
    db_path: &Path,
    source_key: &str,
    query: &str,
    role_filter: &str,
    whole_word: bool,
    max_snippets: usize,
) -> Result<(u64, Vec<MessageSnippet>)> {
    let terms = parse_search_terms(query);
    if terms.is_empty() {
        return preview_db_source(db_path, source_key, max_snippets);
    }
    let (conn, _) = open_readonly(db_path)?;
    let role_clause = match role_filter {
        "user" => "m.role = 'user'",
        "all" => "1 = 1",
        _ => "m.role IN ('user', 'assistant')",
    };
    let use_word_boundary = whole_word && is_ascii_word_term(&terms[0]);
    let anchor: String = terms[0].chars().take(36).collect();
    if anchor.chars().count() >= 3 {
        let fts_match = format!("\"{}\"", anchor.replace('"', "\"\""));
        let extra = if use_word_boundary {
            "AND (' ' || d.normalized || ' ') GLOB ?4"
        } else {
            ""
        };
        let q = format!(
            "WITH hits AS (
                 SELECT DISTINCT dc.document_id
                 FROM chunks_fts
                 JOIN document_chunks dc ON dc.chunk_id = chunks_fts.rowid
                 WHERE chunks_fts MATCH ?1
             )
             SELECT m.role, m.kind, m.timestamp, d.text
             FROM messages m
             JOIN hits h ON h.document_id = m.document_id
             JOIN documents d ON d.id = m.document_id
             WHERE m.source_id = ?2 AND {role_clause} {extra}
             ORDER BY (m.role = 'user') DESC, m.position ASC
             LIMIT ?3"
        );
        let mut stmt = conn.prepare(&q)?;
        let mut snippets = Vec::new();
        let glob_pat = format!("*[^a-z0-9]{}[^a-z0-9]*", terms[0]);
        let mut rows = if use_word_boundary {
            stmt.query(params![fts_match, source_key, max_snippets as i64, glob_pat])?
        } else {
            stmt.query(params![fts_match, source_key, max_snippets as i64])?
        };
        while let Some(r) = rows.next()? {
            let role: String = r.get(0)?;
            let kind: String = r.get(1)?;
            let timestamp: Option<String> = r.get(2)?;
            let text: String = r.get(3)?;
            let clipped = center_around(&text, &terms[0], use_word_boundary, 360);
            snippets.push(MessageSnippet {
                role,
                kind,
                timestamp,
                text: clipped.0,
                truncated: clipped.1,
            });
        }
        return Ok((snippets.len() as u64, snippets));
    }
    preview_db_source(db_path, source_key, max_snippets)
}

fn center_around(text: &str, needle_lower: &str, whole_word: bool, max_chars: usize) -> (String, bool) {
    let total_chars = text.chars().count();
    if total_chars <= max_chars {
        return (text.trim().to_owned(), false);
    }
    let lower = text.to_lowercase();
    let char_pos = find_match_byte(&lower, needle_lower, whole_word)
        .map(|b| text[..b.min(text.len())].chars().count())
        .unwrap_or(0);
    let start = char_pos.saturating_sub(max_chars / 3);
    let slice: String = text.chars().skip(start).take(max_chars).collect();
    let out = if start > 0 {
        format!("…{}", slice.trim())
    } else {
        slice.trim().to_owned()
    };
    (out, true)
}
