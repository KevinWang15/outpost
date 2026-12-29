//! Native LLM history filesystem discovery matching Outpost's exact harness adapters,
//! including Windows-side discovery of WSL2 distros via `\\wsl.localhost\<distro>\...`.

use crate::db::{open_readonly, WslTarget};
use crate::model::{FallbackFile, HistoryItem, IndexStatus, MessageSnippet, StorageKind, StoreRoot};
use outpost_machine::harnesses::{all_harnesses, get_harness, Harness, HistoryMessageRole};
use outpost_machine::stores::{
    confined, decode_json_object, file_mtime_ns, timestamp_from_system_time, timestamp_from_value,
    Scan, ScanCache, MAX_LINE_BYTES,
};
use outpost_protocol::harness::HarnessId;
use outpost_protocol::session::SessionConfig;
use rayon::prelude::*;
use regex::Regex;
use rusqlite::{params, Connection, OpenFlags};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct MachineSessionMeta {
    pub id: String,
    pub name: String,
    pub tool: HarnessId,
    pub root_dir: String,
    pub storage: BTreeMap<String, String>,
    pub launch_env: BTreeMap<String, String>,
    pub conversations: Vec<(HarnessId, String)>,
}

#[derive(Debug, Default)]
pub struct MachineStateInfo {
    pub target_id: Option<String>,
    pub sessions: Vec<MachineSessionMeta>,
}

pub fn sha256_hex(input: &[u8]) -> String {
    let digest = Sha256::digest(input);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Computes Outpost's machine-side `HistorySource.id`: `sha256("{tool}\0{home}\0{path}")`.
pub fn machine_source_id(tool: &str, home: &str, path: &str) -> String {
    sha256_hex(format!("{tool}\0{home}\0{path}").as_bytes())
}

/// Computes Outpost's server-side `sources.id` primary key: `sha256("{machine_id}\0{source_id}")`.
pub fn server_source_key(machine_id: &str, source_id: &str) -> String {
    sha256_hex(format!("{machine_id}\0{source_id}").as_bytes())
}

/// Strip Windows extended-length UNC prefix (`\\?\UNC\server\share` -> `\\server\share`)
/// for readable paths that still work cleanly with Windows file APIs.
pub fn clean_windows_extended_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        s.into_owned()
    }
}

/// Join a POSIX path under a Linux base directory (always using `/`).
pub fn linux_join(base: &str, rel: &str) -> String {
    let b = base.trim_end_matches('/');
    let r = rel.trim_start_matches('/');
    if b.is_empty() {
        format!("/{r}")
    } else if r.is_empty() {
        b.to_owned()
    } else {
        format!("{b}/{r}")
    }
}

/// Resolve a Linux env/storage path relative to `linux_user_home` and optional `cwd`.
fn resolve_linux_home(
    user_home: &str,
    storage_key: &str,
    storage_directory: &str,
    env: &BTreeMap<String, String>,
    cwd: Option<&str>,
) -> String {
    let raw = env.get(storage_key).filter(|s| !s.is_empty());
    let expanded = match raw {
        Some(p) if p == "~" => user_home.to_owned(),
        Some(p) if let Some(rest) = p.strip_prefix("~/") => linux_join(user_home, rest),
        Some(p) if p.starts_with('/') => p.clone(),
        Some(p) => {
            let base = cwd.filter(|c| c.starts_with('/')).unwrap_or(user_home);
            linux_join(base, p)
        }
        None => linux_join(user_home, storage_directory),
    };
    normalize_posix(&expanded)
}

fn normalize_posix(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    if parts.is_empty() {
        "/".to_owned()
    } else {
        format!("/{}", parts.join("/"))
    }
}

/// Convert a Linux absolute path `/root/.codex` to a Windows UNC path `\\wsl.localhost\Ubuntu\root\.codex`.
pub fn linux_path_to_unc(unc_root: &Path, linux_path: &str) -> PathBuf {
    let mut out = unc_root.to_path_buf();
    for seg in linux_path.split('/').filter(|s| !s.is_empty()) {
        out.push(seg);
    }
    out
}

/// Convert a discovered OS path under `fs_home` back to its canonical path under `canonical_home`.
fn remap_discovered_path(
    canonical_home: &str,
    fs_home_canon: &Path,
    discovered_path: &Path,
) -> String {
    if let Ok(rel) = discovered_path.strip_prefix(fs_home_canon) {
        let mut out = canonical_home.trim_end_matches('/').to_owned();
        for comp in rel.components() {
            if let Component::Normal(seg) = comp {
                out.push('/');
                out.push_str(&seg.to_string_lossy());
            }
        }
        return out;
    }
    // Fallback if canonicalization returned a different prefix casing/format.
    let norm_fs_home = clean_windows_extended_path(fs_home_canon).replace('\\', "/");
    let norm_disc = clean_windows_extended_path(discovered_path).replace('\\', "/");
    if let Some(rest) = norm_disc
        .to_ascii_lowercase()
        .strip_prefix(&norm_fs_home.to_ascii_lowercase())
    {
        let tail = &norm_disc[norm_disc.len() - rest.len()..];
        return format!("{}{}", canonical_home.trim_end_matches('/'), tail);
    }
    norm_disc
}

/// Read-only inspection of `machine.sqlite` (never creates or modifies the file).
/// Uses `immutable=1` when `use_immutable` is true (e.g. reading WSL's `machine.sqlite` over UNC).
pub fn read_machine_state(state_dir: &Path, use_immutable: bool) -> MachineStateInfo {
    let db_path = state_dir.join("machine.sqlite");
    if !db_path.is_file() {
        return MachineStateInfo::default();
    }
    let conn = if use_immutable {
        let raw = db_path.to_string_lossy();
        let enc = raw.replace('%', "%25").replace('?', "%3F").replace('#', "%23");
        let uri = format!("file:{enc}?mode=ro&immutable=1");
        match Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            Ok(c) => c,
            Err(_) => return MachineStateInfo::default(),
        }
    } else {
        match open_readonly(&db_path) {
            Ok((c, _)) => c,
            Err(_) => return MachineStateInfo::default(),
        }
    };

    let target_id: Option<String> = conn
        .query_row("SELECT target_id FROM installation WHERE id = 1", [], |r| {
            r.get(0)
        })
        .ok()
        .flatten();

    let mut convs_by_session: HashMap<String, Vec<(HarnessId, String)>> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare("SELECT session_id, tool, native_id FROM conversations")
        && let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
    {
        for (sid, tool_str, native_id) in rows.flatten() {
            if let Some(tool) = HarnessId::from_str_id(&tool_str) {
                convs_by_session
                    .entry(sid)
                    .or_default()
                    .push((tool, native_id));
            }
        }
    }

    let mut sessions = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT id, name, tool, root_dir, storage_json, config_json, active_conversation FROM sessions",
    ) && let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<String>>(6)?,
        ))
    }) {
        for (id, name, tool_str, root_dir, storage_json, config_json, active_conv) in rows.flatten()
        {
            let Some(tool) = HarnessId::from_str_id(&tool_str) else {
                continue;
            };
            let storage: BTreeMap<String, String> =
                serde_json::from_str(&storage_json).unwrap_or_default();
            let launch_env: BTreeMap<String, String> =
                serde_json::from_str::<SessionConfig>(&config_json)
                    .map(|c| c.launch.env)
                    .unwrap_or_default();
            let mut conversations = convs_by_session.remove(&id).unwrap_or_default();
            if let Some(active) = active_conv
                && !conversations.iter().any(|(t, c)| *t == tool && c == &active)
            {
                conversations.push((tool, active));
            }
            sessions.push(MachineSessionMeta {
                id,
                name,
                tool,
                root_dir,
                storage,
                launch_env,
                conversations,
            });
        }
    }

    MachineStateInfo {
        target_id,
        sessions,
    }
}

/// Discover every local `(harness, home)` store root using Outpost's exact resolution logic.
pub fn discover_local_roots(
    machine_state: &MachineStateInfo,
    env: &BTreeMap<String, String>,
    machine_id: Option<String>,
    machine_label: Option<String>,
) -> Vec<(StoreRoot, &'static dyn Harness)> {
    let mut found: BTreeMap<String, (StoreRoot, &'static dyn Harness)> = BTreeMap::new();

    for adapter in all_harnesses() {
        let home = adapter.home(env, None);
        let key = format!("{}\0{home}", adapter.id().as_str());
        let storage_kind = if adapter.id() == HarnessId::Opencode {
            StorageKind::OpencodeSession
        } else {
            StorageKind::File
        };
        let exists = Path::new(&home).exists();
        found.insert(
            key,
            (
                StoreRoot {
                    tool: adapter.id().as_str().to_owned(),
                    tool_label: adapter.definition().label.clone(),
                    home: home.clone(),
                    fs_home: home,
                    machine_id: machine_id.clone(),
                    machine_label: machine_label.clone(),
                    exists,
                    from_machine_db: false,
                    storage_kind,
                },
                adapter,
            ),
        );
    }

    for session in &machine_state.sessions {
        for adapter in all_harnesses() {
            let mut merged = env.clone();
            for (k, v) in &session.launch_env {
                merged.insert(k.clone(), v.clone());
            }
            if adapter.id() == session.tool {
                for (k, v) in &session.storage {
                    merged.insert(k.clone(), v.clone());
                }
            }
            let home = adapter.home(&merged, Some(Path::new(&session.root_dir)));
            let key = format!("{}\0{home}", adapter.id().as_str());
            found.entry(key).or_insert_with(|| {
                let storage_kind = if adapter.id() == HarnessId::Opencode {
                    StorageKind::OpencodeSession
                } else {
                    StorageKind::File
                };
                let exists = Path::new(&home).exists();
                (
                    StoreRoot {
                        tool: adapter.id().as_str().to_owned(),
                        tool_label: adapter.definition().label.clone(),
                        home: home.clone(),
                        fs_home: home,
                        machine_id: machine_id.clone(),
                        machine_label: machine_label.clone(),
                        exists,
                        from_machine_db: true,
                        storage_kind,
                    },
                    adapter,
                )
            });
        }
    }

    found.into_values().collect()
}

/// Resolve Windows UNC root for a WSL distro (`\\wsl.localhost\<distro>` or `\\wsl$\<distro>`).
pub fn resolve_wsl_unc_root(distro: &str) -> Option<PathBuf> {
    for prefix in [
        format!(r"\\wsl.localhost\{distro}"),
        format!(r"\\wsl$\{distro}"),
    ] {
        let p = PathBuf::from(&prefix);
        if p.exists() {
            return Some(p);
        }
    }
    None
}

/// Discover all harness store roots inside a WSL distro reachable at `unc_root` (Windows host mode).
pub fn discover_wsl_roots(
    wsl: &WslTarget,
    unc_root: &Path,
) -> (Vec<(StoreRoot, &'static dyn Harness)>, MachineStateInfo) {
    let linux_user_home = if wsl.user == "root" {
        "/root".to_owned()
    } else {
        format!("/home/{}", wsl.user)
    };
    let wsl_state_unc = linux_path_to_unc(unc_root, &linux_join(&linux_user_home, ".outpost"));
    let machine_state = read_machine_state(&wsl_state_unc, true);
    let label = format!("WSL: {}", wsl.distro);

    let mut base_env = BTreeMap::new();
    base_env.insert("HOME".to_owned(), linux_user_home.clone());

    let mut found: BTreeMap<String, (StoreRoot, &'static dyn Harness)> = BTreeMap::new();

    for adapter in all_harnesses() {
        let def = adapter.definition();
        let linux_home = resolve_linux_home(
            &linux_user_home,
            &def.storage_key,
            &def.storage_directory,
            &base_env,
            None,
        );
        let unc_home = linux_path_to_unc(unc_root, &linux_home);
        let fs_home = unc_home.to_string_lossy().into_owned();
        let exists = unc_home.exists();
        let storage_kind = if adapter.id() == HarnessId::Opencode {
            StorageKind::OpencodeSession
        } else {
            StorageKind::File
        };
        let key = format!("{}\0{linux_home}", adapter.id().as_str());
        found.insert(
            key,
            (
                StoreRoot {
                    tool: adapter.id().as_str().to_owned(),
                    tool_label: def.label.clone(),
                    home: linux_home,
                    fs_home,
                    machine_id: Some(wsl.machine_id.clone()),
                    machine_label: Some(label.clone()),
                    exists,
                    from_machine_db: false,
                    storage_kind,
                },
                adapter,
            ),
        );
    }

    for session in &machine_state.sessions {
        for adapter in all_harnesses() {
            let def = adapter.definition();
            let mut merged = base_env.clone();
            for (k, v) in &session.launch_env {
                merged.insert(k.clone(), v.clone());
            }
            if adapter.id() == session.tool {
                for (k, v) in &session.storage {
                    merged.insert(k.clone(), v.clone());
                }
            }
            let linux_home = resolve_linux_home(
                &linux_user_home,
                &def.storage_key,
                &def.storage_directory,
                &merged,
                Some(&session.root_dir),
            );
            let key = format!("{}\0{linux_home}", adapter.id().as_str());
            found.entry(key).or_insert_with(|| {
                let unc_home = linux_path_to_unc(unc_root, &linux_home);
                let fs_home = unc_home.to_string_lossy().into_owned();
                let exists = unc_home.exists();
                let storage_kind = if adapter.id() == HarnessId::Opencode {
                    StorageKind::OpencodeSession
                } else {
                    StorageKind::File
                };
                (
                    StoreRoot {
                        tool: adapter.id().as_str().to_owned(),
                        tool_label: def.label.clone(),
                        home: linux_home,
                        fs_home,
                        machine_id: Some(wsl.machine_id.clone()),
                        machine_label: Some(label.clone()),
                        exists,
                        from_machine_db: true,
                        storage_kind,
                    },
                    adapter,
                )
            });
        }
    }

    (found.into_values().collect(), machine_state)
}

/// Build lookup `(tool, home, native_id) -> (session_id, session_name)` from `machine.sqlite`.
pub fn managed_owner_index_local(
    machine_state: &MachineStateInfo,
    env: &BTreeMap<String, String>,
) -> HashMap<(HarnessId, String, String), (String, String)> {
    let mut map = HashMap::new();
    for session in &machine_state.sessions {
        for (tool, native_id) in &session.conversations {
            let adapter = get_harness(*tool);
            let mut merged = env.clone();
            for (k, v) in &session.launch_env {
                merged.insert(k.clone(), v.clone());
            }
            if *tool == session.tool {
                for (k, v) in &session.storage {
                    merged.insert(k.clone(), v.clone());
                }
            }
            let home = adapter.home(&merged, Some(Path::new(&session.root_dir)));
            map.insert(
                (*tool, home, native_id.clone()),
                (session.id.clone(), session.name.clone()),
            );
        }
    }
    map
}

pub fn managed_owner_index_wsl(
    machine_state: &MachineStateInfo,
    user: &str,
) -> HashMap<(HarnessId, String, String), (String, String)> {
    let linux_user_home = if user == "root" {
        "/root".to_owned()
    } else {
        format!("/home/{user}")
    };
    let mut base_env = BTreeMap::new();
    base_env.insert("HOME".to_owned(), linux_user_home.clone());
    let mut map = HashMap::new();
    for session in &machine_state.sessions {
        for (tool, native_id) in &session.conversations {
            let def = get_harness(*tool).definition();
            let mut merged = base_env.clone();
            for (k, v) in &session.launch_env {
                merged.insert(k.clone(), v.clone());
            }
            if *tool == session.tool {
                for (k, v) in &session.storage {
                    merged.insert(k.clone(), v.clone());
                }
            }
            let linux_home = resolve_linux_home(
                &linux_user_home,
                &def.storage_key,
                &def.storage_directory,
                &merged,
                Some(&session.root_dir),
            );
            map.insert(
                (*tool, linux_home, native_id.clone()),
                (session.id.clone(), session.name.clone()),
            );
        }
    }
    map
}

fn deepseek_gen_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^session(?:\.v([0-9]+))?\.jsonl(?:\.zstd)?$").unwrap())
}

/// Detect fallback/sibling transcripts that Outpost would immediately index if only `path` were removed.
pub fn detect_fallback_files(
    tool: HarnessId,
    fs_home: &Path,
    fs_home_canon: &Path,
    canonical_home: &str,
    path: &Path,
    is_remapped: bool,
) -> Vec<FallbackFile> {
    let mut out = Vec::new();
    let make_entry = |sibling: &Path, bytes: u64, reason: String| -> FallbackFile {
        let clean_fs = clean_windows_extended_path(sibling);
        let display_path = if is_remapped {
            remap_discovered_path(canonical_home, fs_home_canon, sibling)
        } else {
            clean_fs.clone()
        };
        FallbackFile {
            path: display_path,
            fs_path: is_remapped.then_some(clean_fs),
            bytes,
            reason,
        }
    };

    match tool {
        HarnessId::Antigravity => {
            let Some(parent) = path.parent() else {
                return out;
            };
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                return out;
            };
            let other = match fname {
                "transcript_full.jsonl" => "transcript.jsonl",
                "transcript.jsonl" => "transcript_full.jsonl",
                _ => return out,
            };
            let sibling = parent.join(other);
            if confined(fs_home, &sibling).is_ok()
                && let Ok(meta) = fs::symlink_metadata(&sibling)
                && meta.file_type().is_file()
            {
                out.push(make_entry(
                    &sibling,
                    meta.len(),
                    format!("Antigravity fallback transcript ({other})"),
                ));
            }
        }
        HarnessId::Deepseek => {
            let Some(parent) = path.parent() else {
                return out;
            };
            let re = deepseek_gen_regex();
            let Ok(rd) = fs::read_dir(parent) else {
                return out;
            };
            for entry in rd.flatten() {
                let candidate = entry.path();
                if candidate == path {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().into_owned();
                if !re.is_match(&name) {
                    continue;
                }
                if confined(fs_home, &candidate).is_ok()
                    && let Ok(meta) = fs::symlink_metadata(&candidate)
                    && meta.file_type().is_file()
                {
                    out.push(make_entry(
                        &candidate,
                        meta.len(),
                        format!("DeepSeek older generation ({name})"),
                    ));
                }
            }
            out.sort_by(|a, b| a.path.cmp(&b.path));
        }
        _ => {}
    }
    out
}

/// Scan all OpenCode sessions from `opencode.db` in a single read-only SQL query.
fn scan_opencode_root(
    adapter: &'static dyn Harness,
    root: &StoreRoot,
    owners: &HashMap<(HarnessId, String, String), (String, String)>,
) -> Vec<HistoryItem> {
    let db_path = Path::new(&root.fs_home);
    let Ok(meta) = fs::symlink_metadata(db_path) else {
        return Vec::new();
    };
    if !meta.file_type().is_file() {
        return Vec::new();
    }
    let is_remapped = root.fs_home != root.home;
    let conn = if is_remapped {
        // Accessing WSL's opencode.db across \\wsl.localhost: use immutable read-only to avoid WAL lock contention.
        let raw = db_path.to_string_lossy();
        let enc = raw.replace('%', "%25").replace('?', "%3F").replace('#', "%23");
        let uri = format!("file:{enc}?mode=ro&immutable=1");
        match Connection::open_with_flags(
            uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            Ok(c) => c,
            Err(_) => return Vec::new(),
        }
    } else {
        match Connection::open_with_flags(
            db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        ) {
            Ok(c) => {
                let _ = c.busy_timeout(Duration::from_millis(200));
                c
            }
            Err(_) => return Vec::new(),
        }
    };

    let sql = "SELECT s.id, s.directory, s.title,
                      max(s.time_updated, coalesce((SELECT max(m.time_updated) FROM message m WHERE m.session_id = s.id), 0)) as updated_ms,
                      (SELECT count(*) FROM message m WHERE m.session_id = s.id) as msg_count,
                      coalesce((SELECT sum(length(m.data)) FROM message m WHERE m.session_id = s.id), 0)
                        + coalesce((SELECT sum(length(p.data)) FROM part p WHERE p.session_id = s.id), 0) as est_bytes
               FROM session s";
    let Ok(mut stmt) = conn.prepare(sql) else {
        return Vec::new();
    };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1).unwrap_or_default(),
            r.get::<_, String>(2).unwrap_or_default(),
            r.get::<_, i64>(3).unwrap_or(0),
            r.get::<_, u64>(4).unwrap_or(0),
            r.get::<_, u64>(5).unwrap_or(0),
        ))
    }) else {
        return Vec::new();
    };

    let id_prefix = match root.machine_id.as_deref() {
        Some(mid) if is_remapped => format!("disk:{mid}:"),
        _ => "disk:".to_owned(),
    };

    let mut out = Vec::new();
    for (sid, dir, title, updated_ms, _msg_count, est_bytes) in rows.flatten() {
        if !adapter.valid_id(&sid) {
            continue;
        }
        let vpath = if is_remapped {
            linux_join(&root.home, &sid)
        } else {
            Path::new(&root.home).join(&sid).to_string_lossy().into_owned()
        };
        let fs_vpath = db_path.join(&sid).to_string_lossy().into_owned();
        let src_id = machine_source_id(adapter.id().as_str(), &root.home, &vpath);
        let modified_raw = (i128::from(updated_ms) * 1_000_000).to_string();
        let modified_at = timestamp_from_value(Some(&serde_json::json!(updated_ms)));
        let managed = owners.get(&(HarnessId::Opencode, root.home.clone(), sid.clone()));
        let display_title = managed
            .map(|(_, name)| name.clone())
            .or_else(|| (!title.trim().is_empty()).then_some(title))
            .unwrap_or_else(|| sid.clone());
        out.push(HistoryItem {
            id: format!("{id_prefix}{src_id}"),
            tool: adapter.id().as_str().to_owned(),
            tool_label: root.tool_label.clone(),
            home: root.home.clone(),
            path: vpath,
            fs_home: root.fs_home.clone(),
            fs_path: fs_vpath,
            machine_id: root.machine_id.clone(),
            machine_label: root.machine_label.clone(),
            wsl_bridge: None,
            storage_kind: StorageKind::OpencodeSession,
            exists_on_disk: true,
            disk_bytes: est_bytes,
            fallback_bytes: 0,
            fallback_files: Vec::new(),
            total_disk_bytes: est_bytes,
            modified_raw: Some(modified_raw),
            modified_at,
            native_id: Some(sid),
            title: Some(display_title),
            cwd: (!dir.is_empty()).then_some(dir),
            managed_session_id: managed.map(|(id, _)| id.clone()),
            managed_session_name: managed.map(|(_, name)| name.clone()),
            index_status: IndexStatus::NoDatabase,
            db: None,
            extra_db_source_keys: Vec::new(),
        });
    }
    out
}

/// Fast, parallel scan of all native LLM history files across a set of discovered store roots.
/// When `known_db_source_keys` already contains a remapped (UNC) file, skips remote metadata peeks
/// since `history.sqlite` already supplies `native_id`, `title`, and `cwd`.
pub fn scan_roots(
    roots: &[(StoreRoot, &'static dyn Harness)],
    owners: &HashMap<(HarnessId, String, String), (String, String)>,
    known_db_source_keys: &HashSet<String>,
) -> Vec<HistoryItem> {
    let scan = Scan::new(60, 256 * 1024 * 1024);
    let cache = ScanCache::default();

    let mut items: Vec<HistoryItem> = roots
        .par_iter()
        .flat_map(|(root, adapter)| {
            if !root.exists {
                return Vec::new();
            }
            if adapter.id() == HarnessId::Opencode {
                return scan_opencode_root(*adapter, root, owners);
            }
            let fs_home_path = Path::new(&root.fs_home);
            let fs_home_canon = fs::canonicalize(fs_home_path)
                .unwrap_or_else(|_| fs_home_path.to_path_buf());
            let is_remapped = root.fs_home != root.home;
            let paths = adapter.history_paths(fs_home_path);

            let id_prefix = match root.machine_id.as_deref() {
                Some(mid) if is_remapped => format!("disk:{mid}:"),
                _ => "disk:".to_owned(),
            };

            paths
                .into_par_iter()
                .filter_map(|path| {
                    let meta = fs::symlink_metadata(&path).ok()?;
                    if !meta.file_type().is_file() {
                        return None;
                    }
                    let disk_bytes = meta.len();
                    let modified_raw = file_mtime_ns(&meta);
                    let modified_at = meta.modified().ok().and_then(timestamp_from_system_time);
                    let clean_fs_path = clean_windows_extended_path(&path);
                    let canonical_path = if is_remapped {
                        remap_discovered_path(&root.home, &fs_home_canon, &path)
                    } else {
                        clean_fs_path.clone()
                    };
                    let src_id =
                        machine_source_id(adapter.id().as_str(), &root.home, &canonical_path);

                    let fallback_files = detect_fallback_files(
                        adapter.id(),
                        fs_home_path,
                        &fs_home_canon,
                        &root.home,
                        &path,
                        is_remapped,
                    );
                    let fallback_bytes: u64 = fallback_files.iter().map(|f| f.bytes).sum();

                    let already_in_db = root
                        .machine_id
                        .as_deref()
                        .is_some_and(|mid| known_db_source_keys.contains(&server_source_key(mid, &src_id)));

                    // Avoid Plan-9 file reads over \\wsl.localhost when history.sqlite already has metadata.
                    let conv = if is_remapped && already_in_db {
                        None
                    } else {
                        adapter.history_session(&path, &fs_home_canon, &scan, &cache).ok()
                    };
                    let native_id = conv.as_ref().map(|c| c.id.clone()).filter(|s| !s.is_empty());
                    let cwd = conv
                        .as_ref()
                        .map(|c| c.root.clone())
                        .filter(|s| !s.is_empty());
                    let managed = native_id
                        .as_ref()
                        .and_then(|nid| owners.get(&(adapter.id(), root.home.clone(), nid.clone())));
                    let title = managed
                        .map(|(_, name)| name.clone())
                        .or_else(|| native_id.clone());

                    Some(HistoryItem {
                        id: format!("{id_prefix}{src_id}"),
                        tool: adapter.id().as_str().to_owned(),
                        tool_label: root.tool_label.clone(),
                        home: root.home.clone(),
                        path: canonical_path,
                        fs_home: root.fs_home.clone(),
                        fs_path: clean_fs_path,
                        machine_id: root.machine_id.clone(),
                        machine_label: root.machine_label.clone(),
                        wsl_bridge: None,
                        storage_kind: StorageKind::File,
                        exists_on_disk: true,
                        disk_bytes,
                        fallback_bytes,
                        fallback_files,
                        total_disk_bytes: disk_bytes.saturating_add(fallback_bytes),
                        modified_raw: Some(modified_raw),
                        modified_at,
                        native_id,
                        title,
                        cwd,
                        managed_session_id: managed.map(|(id, _)| id.clone()),
                        managed_session_name: managed.map(|(_, name)| name.clone()),
                        index_status: IndexStatus::NoDatabase,
                        db: None,
                        extra_db_source_keys: Vec::new(),
                    })
                })
                .collect::<Vec<_>>()
        })
        .collect();

    items.sort_by(|a, b| a.path.cmp(&b.path));
    items
}

/// Read bounded message snippets directly from a native transcript on disk (when not in `history.sqlite`).
pub fn preview_disk_transcript(
    tool_str: &str,
    fs_home: &str,
    fs_path: &str,
    max_snippets: usize,
) -> Vec<MessageSnippet> {
    let Some(tool_id) = HarnessId::from_str_id(tool_str) else {
        return Vec::new();
    };
    let adapter = get_harness(tool_id);
    let path_buf = PathBuf::from(fs_path);

    if tool_id == HarnessId::Opencode {
        return preview_opencode_session(Path::new(fs_home), &path_buf, max_snippets);
    }
    if confined(Path::new(fs_home), &path_buf).is_err() {
        return Vec::new();
    }

    let raw_bytes: Vec<u8> = if tool_id == HarnessId::Deepseek {
        match adapter.history_bytes(&path_buf) {
            Ok(Some(hb)) => hb.data,
            _ => return Vec::new(),
        }
    } else {
        let Ok(file) = File::open(&path_buf) else {
            return Vec::new();
        };
        let mut reader = BufReader::with_capacity(64 * 1024, file.take(2 * 1024 * 1024));
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        buf
    };

    let mut snippets = Vec::new();
    let mut cursor = std::io::Cursor::new(raw_bytes);
    let mut line = Vec::new();
    let mut lines_read = 0usize;
    while snippets.len() < max_snippets && lines_read < 500 {
        line.clear();
        let Ok(n) = cursor
            .by_ref()
            .take(MAX_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)
        else {
            break;
        };
        if n == 0 {
            break;
        }
        lines_read += 1;
        if line.ends_with(b"\n") {
            line.pop();
        }
        let Some(rec) = decode_json_object(&line) else {
            continue;
        };
        for msg in adapter.history_messages(&rec, "") {
            let trimmed = msg.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if msg.role == HistoryMessageRole::Tool && !snippets.is_empty() {
                continue;
            }
            let role = match msg.role {
                HistoryMessageRole::User => "user",
                HistoryMessageRole::Assistant => "assistant",
                HistoryMessageRole::Tool => "tool",
            };
            let clipped: String = trimmed.chars().take(400).collect();
            let truncated = trimmed.chars().count() > 400;
            snippets.push(MessageSnippet {
                role: role.to_owned(),
                kind: format!("{:?}", msg.kind).to_lowercase(),
                timestamp: msg.timestamp,
                text: clipped,
                truncated,
            });
            if snippets.len() >= max_snippets {
                break;
            }
        }
    }
    snippets
}

fn preview_opencode_session(
    db_path: &Path,
    virtual_path: &Path,
    max_snippets: usize,
) -> Vec<MessageSnippet> {
    let Some(session_id) = virtual_path.file_name().and_then(|s| s.to_str()) else {
        return Vec::new();
    };
    let Ok((conn, _)) = open_readonly(db_path) else {
        return Vec::new();
    };
    let Ok(mut mstmt) = conn.prepare(
        "SELECT id, time_created, data FROM message WHERE session_id = ?1 ORDER BY time_created, id LIMIT 20",
    ) else {
        return Vec::new();
    };
    let Ok(mut pstmt) = conn.prepare(
        "SELECT data FROM part WHERE message_id = ?1 AND session_id = ?2 ORDER BY id",
    ) else {
        return Vec::new();
    };
    let Ok(rows) = mstmt.query_map([session_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1).unwrap_or(0),
            r.get::<_, Vec<u8>>(2).unwrap_or_default(),
        ))
    }) else {
        return Vec::new();
    };
    let mut snippets = Vec::new();
    for (msg_id, created_ms, data) in rows.flatten() {
        let Ok(info) = serde_json::from_slice::<Value>(&data) else {
            continue;
        };
        let role = info["role"].as_str().unwrap_or("unknown");
        if role != "user" && role != "assistant" {
            continue;
        }
        let mut text = String::new();
        if let Ok(prows) = pstmt.query_map(params![msg_id, session_id], |r| r.get::<_, Vec<u8>>(0))
        {
            for pbytes in prows.flatten() {
                if let Ok(part) = serde_json::from_slice::<Value>(&pbytes)
                    && part["type"].as_str() == Some("text")
                    && part["synthetic"] != true
                    && part["ignored"] != true
                    && let Some(t) = part["text"].as_str()
                {
                    text.push_str(t);
                }
            }
        }
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let clipped: String = trimmed.chars().take(400).collect();
        snippets.push(MessageSnippet {
            role: role.to_owned(),
            kind: "message".to_owned(),
            timestamp: timestamp_from_value(Some(&serde_json::json!(created_ms))),
            text: clipped,
            truncated: trimmed.chars().count() > 400,
        });
        if snippets.len() >= max_snippets {
            break;
        }
    }
    snippets
}
