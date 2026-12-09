//! Bounded, read-only, symlink-confined access to coding tools' native transcript stores.
//!
//! Used by all 7 harness adapters and the parallel `history` scanner. Nothing here writes.

use crate::error::{MachineError, MachineResult};
use regex::Regex;
use serde_json::{Map, Value};
use std::any::Any;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_SCAN_FILES: usize = 20_000;

/// Budget exceeded sentinel for history scans.
#[derive(Debug, Clone, Copy)]
pub struct SearchLimit;

/// Thread-safe per-request scan budget shared across parallel `rayon` workers.
pub struct Scan {
    deadline: Instant,
    bytes_left: AtomicI64,
    files: AtomicUsize,
}

impl Scan {
    pub fn new(seconds: u64, bytes: i64) -> Self {
        Self {
            deadline: Instant::now() + Duration::from_secs(seconds),
            bytes_left: AtomicI64::new(bytes),
            files: AtomicUsize::new(0),
        }
    }

    pub fn check(&self) -> Result<(), SearchLimit> {
        if Instant::now() >= self.deadline
            || self.bytes_left.load(Ordering::Relaxed) < 0
            || self.files.load(Ordering::Relaxed) > MAX_SCAN_FILES
        {
            return Err(SearchLimit);
        }
        Ok(())
    }

    /// Read a small JSON object document within budget, returning an empty map if missing or invalid.
    pub fn document(&self, path: &Path) -> Result<Map<String, Value>, SearchLimit> {
        self.check()?;
        self.files.fetch_add(1, Ordering::Relaxed);
        let Ok(meta) = fs::symlink_metadata(path) else {
            return Ok(Map::new());
        };
        if !meta.file_type().is_file() {
            return Ok(Map::new());
        }
        let Ok(raw) = fs::read(path) else {
            return Ok(Map::new());
        };
        self.bytes_left
            .fetch_sub(raw.len() as i64, Ordering::Relaxed);
        self.check()?;
        if raw.len() > MAX_LINE_BYTES {
            return Ok(Map::new());
        }
        Ok(decode_json_object(&raw).unwrap_or_default())
    }
}

/// Thread-safe per-scan scratch cache (e.g., Antigravity SQLite summaries per store home).
#[derive(Default)]
pub struct ScanCache {
    entries: Mutex<HashMap<String, Arc<dyn Any + Send + Sync>>>,
}

impl ScanCache {
    pub fn get_or_insert<T: Send + Sync + 'static>(
        &self,
        key: &str,
        init: impl FnOnce() -> T,
    ) -> Arc<T> {
        if let Ok(guard) = self.entries.lock()
            && let Some(existing) = guard.get(key)
            && let Ok(typed) = existing.clone().downcast::<T>()
        {
            return typed;
        }
        let created = Arc::new(init());
        if let Ok(mut guard) = self.entries.lock() {
            guard.insert(key.to_owned(), created.clone());
        }
        created
    }
}

/// Parse bytes as a JSON object (`Map<String, Value>`), returning `None` for arrays/primitives/invalid JSON.
pub fn decode_json_object(bytes: &[u8]) -> Option<Map<String, Value>> {
    match serde_json::from_slice::<Value>(bytes).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

pub fn decode_json_object_str(s: &str) -> Option<Map<String, Value>> {
    decode_json_object(s.as_bytes())
}

/// One decoded line from [`read_lines`].
pub struct JsonlLine {
    pub record: Option<Map<String, Value>>,
    pub line_bytes: usize,
    pub end_offset: u64,
}

/// Stream complete newline-terminated JSONL lines starting at `start_offset`.
/// Starts with a 16 KiB buffer (fast metadata peeks) and ramps up to 1 MiB for full scans.
/// Lines exceeding `MAX_LINE_BYTES` are skipped without buffering them in RAM.
pub fn visit_lines(
    path: &Path,
    start_offset: u64,
    mut on_line: impl FnMut(JsonlLine) -> bool,
) {
    let Ok(mut file) = File::open(path) else {
        return;
    };
    if start_offset > 0 && file.seek(SeekFrom::Start(start_offset)).is_err() {
        return;
    }
    let mut block_size = 16 * 1024;
    let mut block = vec![0u8; block_size];
    let mut pending: Vec<u8> = Vec::new();
    let mut pending_size = 0usize;
    let mut oversized = false;
    let mut offset = start_offset;

    loop {
        let Ok(read) = file.read(&mut block) else {
            return;
        };
        if read == 0 {
            return;
        }
        let mut from = 0usize;
        while from < read {
            let Some(rel_nl) = block[from..read].iter().position(|&b| b == b'\n') else {
                break;
            };
            let nl = from + rel_nl;
            let piece = &block[from..nl];
            let line_len = pending_size + piece.len() + 1;
            offset += line_len as u64;
            let record = if !oversized && pending_size + piece.len() <= MAX_LINE_BYTES {
                if pending.is_empty() {
                    decode_json_object(piece)
                } else {
                    pending.extend_from_slice(piece);
                    decode_json_object(&pending)
                }
            } else {
                None
            };
            pending.clear();
            pending_size = 0;
            oversized = false;
            from = nl + 1;
            if !on_line(JsonlLine { record, line_bytes: line_len, end_offset: offset }) {
                return;
            }
        }
        let rest = &block[from..read];
        pending_size += rest.len();
        if pending_size > MAX_LINE_BYTES {
            oversized = true;
            pending.clear();
        } else if !oversized {
            pending.extend_from_slice(rest);
        }
        if read == block.len() && block_size < 1024 * 1024 {
            block_size = (block_size * 4).min(1024 * 1024);
            block.resize(block_size, 0);
        }
    }
}

/// Stream complete JSON objects from `path` in reverse order (newest first), ending at `end_offset`.
pub fn visit_reverse_records(
    path: &Path,
    end_offset: u64,
    mut on_record: impl FnMut(Map<String, Value>, u64) -> bool,
) {
    let Ok(mut file) = File::open(path) else {
        return;
    };
    let mut block = vec![0u8; 64 * 1024];
    let mut position = end_offset;
    let mut torn = true;
    let mut line_end = end_offset;
    let mut pieces: Vec<Vec<u8>> = Vec::new();
    let mut size = 0usize;

    let collect = |piece: &[u8], pieces: &mut Vec<Vec<u8>>, size: &mut usize| {
        *size += piece.len();
        if *size > MAX_LINE_BYTES {
            pieces.clear();
        } else if !piece.is_empty() {
            pieces.push(piece.to_vec());
        }
    };
    let take = |pieces: &mut Vec<Vec<u8>>, size: &mut usize| -> Option<Map<String, Value>> {
        let out = if *size > 0 && *size <= MAX_LINE_BYTES {
            let mut combined = Vec::with_capacity(*size);
            for p in pieces.iter().rev() {
                combined.extend_from_slice(p);
            }
            decode_json_object(&combined)
        } else {
            None
        };
        pieces.clear();
        *size = 0;
        out
    };

    while position > 0 {
        let len = (block.len() as u64).min(position) as usize;
        position -= len as u64;
        if file.seek(SeekFrom::Start(position)).is_err()
            || file.read_exact(&mut block[..len]).is_err()
        {
            return;
        }
        let mut to = len;
        while to > 0 {
            let nl = block[..to].iter().rposition(|&b| b == b'\n');
            let Some(newline) = nl else {
                if !torn {
                    collect(&block[..to], &mut pieces, &mut size);
                }
                break;
            };
            if torn {
                torn = false;
            } else {
                collect(&block[newline + 1..to], &mut pieces, &mut size);
                if let Some(rec) = take(&mut pieces, &mut size)
                    && !on_record(rec, line_end)
                {
                    return;
                }
            }
            line_end = position + newline as u64 + 1;
            to = newline;
        }
    }
    if !torn
        && let Some(rec) = take(&mut pieces, &mut size)
    {
        let _ = on_record(rec, line_end);
    }
}

/// Convert JSON string/number (epoch sec or ms) or `SystemTime` into UTC ISO-8601.
pub fn timestamp_from_value(value: Option<&Value>) -> Option<String> {
    let val = value?;
    match val {
        Value::Number(n) => {
            let raw = n.as_f64()?;
            if !raw.is_finite() {
                return None;
            }
            let ms = if raw > 1e11 { raw as i64 } else { (raw * 1000.0) as i64 };
            jiff::Timestamp::from_millisecond(ms).ok().map(|t| t.to_string())
        }
        Value::String(s) if !s.is_empty() => parse_iso_timestamp(s),
        _ => None,
    }
}

pub fn parse_iso_timestamp(s: &str) -> Option<String> {
    let trimmed = s.trim();
    if let Ok(ts) = trimmed.parse::<jiff::Timestamp>() {
        return Some(ts.to_string());
    }
    if let Ok(dt) = trimmed.parse::<jiff::civil::DateTime>()
        && let Ok(ts) = jiff::tz::Offset::UTC.to_timestamp(dt)
    {
        return Some(ts.to_string());
    }
    None
}

pub fn timestamp_from_system_time(st: SystemTime) -> Option<String> {
    let dur = st.duration_since(UNIX_EPOCH).ok()?;
    jiff::Timestamp::from_millisecond(dur.as_millis() as i64)
        .ok()
        .map(|t| t.to_string())
}

pub fn file_mtime_ns(meta: &fs::Metadata) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let ns = i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec());
        ns.to_string()
    }
    #[cfg(not(unix))]
    {
        meta.modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos().to_string())
            .unwrap_or_else(|| "0".into())
    }
}

const METADATA_KEYS: &[&str] = &[
    "type",
    "role",
    "id",
    "uuid",
    "timestamp",
    "time",
    "mime_type",
    "mimeType",
    "image_url",
    "image",
    "source",
    "blob",
    "blobId",
    "signature",
    "encrypted_content",
    "sessionId",
    "session_id",
    "agentId",
    "toolCallId",
    "parent_tool_use_id",
    "call_id",
    "cwd",
    "workDir",
    "createdAt",
    "updatedAt",
];

const BINARY_TYPES: &[&str] = &[
    "image",
    "image_url",
    "input_image",
    "base64",
    "audio",
    "input_audio",
];

/// Extract human-readable conversation strings from a native JSON value, skipping base64/binary
/// blocks and protocol metadata keys.
pub fn extract_strings(value: &Value, out: &mut Vec<String>) {
    extract_strings_depth(value, 0, out);
}

fn extract_strings_depth(value: &Value, depth: usize, out: &mut Vec<String>) {
    if depth > 100 {
        return;
    }
    match value {
        Value::String(s) if !s.starts_with("data:") => {
            out.push(s.clone());
        }
        Value::Array(items) => {
            for item in items {
                extract_strings_depth(item, depth + 1, out);
            }
        }
        Value::Object(map) => {
            if let Some(t) = map.get("type").and_then(Value::as_str)
                && BINARY_TYPES.contains(&t)
            {
                return;
            }
            for (k, v) in map {
                if !METADATA_KEYS.contains(&k.as_str()) {
                    extract_strings_depth(v, depth + 1, out);
                }
            }
        }
        _ => {}
    }
}

pub fn join_extracted_strings(value: &Value) -> String {
    let mut parts = Vec::new();
    extract_strings(value, &mut parts);
    parts.join("\n")
}

/// Return the most recently modified path from `paths`, or `None`.
pub fn newest_path(paths: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    let mut best: Option<(PathBuf, SystemTime)> = None;
    for path in paths {
        if let Ok(meta) = fs::metadata(&path)
            && let Ok(mtime) = meta.modified()
            && best.as_ref().is_none_or(|(_, bm)| mtime > *bm)
        {
            best = Some((path, mtime));
        }
    }
    best.map(|(p, _)| p)
}

fn glob_part_regex(part: &str) -> Regex {
    let mut re = String::from("^");
    for ch in part.chars() {
        match ch {
            '*' => re.push_str(".*"),
            '?' => re.push('.'),
            '.' | '+' | '^' | '$' | '{' | '}' | '(' | ')' | '|' | '[' | ']' | '\\' => {
                re.push('\\');
                re.push(ch);
            }
            other => re.push(other),
        }
    }
    re.push('$');
    Regex::new(&re).expect("glob segment regex")
}

/// Walk `root` matching `/`-separated glob pattern (`*`, `?`, `**`), never following symlinks,
/// and confining every result inside `within`.
///
/// Canonicalizes `root` and `within` once up front; because `walk_glob` skips every symlink
/// (`!ft.is_symlink()`) and only traverses direct directory children (never `..`), every matched
/// path is guaranteed confined inside `base` without O(N) per-file `canonicalize()` syscalls.
pub fn glob_confined(root: &Path, pattern: &str, within: Option<&Path>) -> Vec<PathBuf> {
    let confine_root = within.unwrap_or(root);
    let Ok(base) = fs::canonicalize(confine_root) else {
        return Vec::new();
    };
    let Ok(root_real) = fs::canonicalize(root) else {
        return Vec::new();
    };
    if !(root_real == base || root_real.starts_with(&base)) {
        return Vec::new();
    }
    let parts: Vec<&str> = pattern.split('/').collect();
    let regexes: Vec<Option<Regex>> = parts
        .iter()
        .map(|&p| if p == "**" { None } else { Some(glob_part_regex(p)) })
        .collect();
    let mut raw_matches = Vec::new();
    walk_glob(root, &parts, &regexes, 0, &mut raw_matches);
    raw_matches
}

fn walk_glob(
    dir: &Path,
    parts: &[&str],
    regexes: &[Option<Regex>],
    idx: usize,
    out: &mut Vec<PathBuf>,
) {
    if idx >= parts.len() {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(String, PathBuf, fs::FileType)> = rd
        .filter_map(Result::ok)
        .filter_map(|e| {
            let ft = e.file_type().ok()?;
            let name = e.file_name().to_string_lossy().into_owned();
            Some((name, e.path(), ft))
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));

    if parts[idx] == "**" {
        walk_glob(dir, parts, regexes, idx + 1, out);
        for (_, path, ft) in entries {
            if ft.is_dir() && !ft.is_symlink() {
                walk_glob(&path, parts, regexes, idx, out);
            }
        }
        return;
    }
    let re = regexes[idx].as_ref().unwrap();
    for (name, path, ft) in entries {
        if ft.is_symlink() || !re.is_match(&name) {
            continue;
        }
        if idx + 1 == parts.len() {
            out.push(path);
        } else if ft.is_dir() {
            walk_glob(&path, parts, regexes, idx + 1, out);
        }
    }
}

/// Verify `path` is a regular file strictly inside `home` with zero symlinks on any path component.
pub fn confined(home: &Path, path: &Path) -> MachineResult<Vec<String>> {
    let rel = path
        .strip_prefix(home)
        .map_err(|_| MachineError::bad_request("History source is outside its store."))?;
    let mut parts = Vec::new();
    let mut current = home.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy().into_owned();
                current.push(seg);
                let meta = fs::symlink_metadata(&current).map_err(|_| {
                    MachineError::not_found("History source is no longer available.")
                })?;
                if meta.file_type().is_symlink() {
                    return Err(MachineError::bad_request(
                        "History symlinks are not followed.",
                    ));
                }
                parts.push(s);
            }
            _ => {
                return Err(MachineError::bad_request(
                    "History source is outside its store.",
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(MachineError::bad_request(
            "History source is outside its store.",
        ));
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|_| MachineError::not_found("History source is no longer available."))?;
    if !meta.file_type().is_file() {
        return Err(MachineError::not_found(
            "History source is no longer available.",
        ));
    }
    Ok(parts)
}

/// Incremental line-folding cache (used by Kimi `session_index.jsonl`).
struct FoldEntry {
    identity: String,
    end: u64,
    map: HashMap<String, String>,
}

fn fold_cache() -> &'static Mutex<HashMap<String, FoldEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, FoldEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn fold_string_map(
    key: &str,
    path: &Path,
    mut fold_fn: impl FnMut(&mut HashMap<String, String>, &Map<String, Value>),
) -> HashMap<String, String> {
    let Ok(meta) = fs::symlink_metadata(path) else {
        if let Ok(mut guard) = fold_cache().lock() {
            guard.remove(key);
        }
        return HashMap::new();
    };
    #[cfg(unix)]
    let identity = {
        use std::os::unix::fs::MetadataExt;
        format!("{}:{}", meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let identity = format!("{}:{}", meta.len(), file_mtime_ns(&meta));

    let mut guard = fold_cache().lock().unwrap_or_else(|e| e.into_inner());
    let entry = guard.entry(key.to_owned()).or_insert_with(|| FoldEntry {
        identity: identity.clone(),
        end: 0,
        map: HashMap::new(),
    });
    if entry.identity != identity || entry.end > meta.len() {
        entry.identity = identity;
        entry.end = 0;
        entry.map.clear();
    }
    let start = entry.end;
    if start < meta.len() {
        let mut last_end = start;
        visit_lines(path, start, |line| {
            if let Some(ref rec) = line.record {
                fold_fn(&mut entry.map, rec);
            }
            last_end = line.end_offset;
            true
        });
        entry.end = last_end;
    }
    let cloned = entry.map.clone();
    if guard.len() > 4096 {
        guard.clear();
    }
    cloned
}
