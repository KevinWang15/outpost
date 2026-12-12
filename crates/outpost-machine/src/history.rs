//! Parallel, bounded, read-only native conversation history reader.
//!
//! Runs multi-core discovery and parsing on Rayon inside `spawn_blocking` so live
//! terminal/chat I/O frames on Tokio workers never experience stalls.

use crate::db::StoredSession;
use crate::error::{MachineError, MachineResult};
use crate::harnesses::{
    all_harnesses, Harness, HistoryMessageKind, HistoryMessageRole,
};
use crate::sessions::find_conversation_owner;
use crate::state::sha256_hex;
use crate::stores::{
    confined, decode_json_object, file_mtime_ns, Scan, ScanCache, SearchLimit, MAX_LINE_BYTES,
};
use outpost_protocol::harness::HarnessId;
use outpost_protocol::history::{
    history_message_page, HistoryBatch, HistoryBatchFile, HistoryCatalog, HistoryCheckpoint,
    HistoryMessage as WireHistoryMessage, HistoryMessagePage, HistoryRole, HistorySource,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use uuid::Uuid;

const MAX_INDEXED_TEXT_CHARS: usize = 1024 * 1024;
const MAX_BATCH_BYTES: usize = 8 * 1024 * 1024;
const MAX_DESCRIBE_CACHE: usize = 10_000;

#[derive(Clone)]
struct DescribedEntry {
    size: u64,
    modified: String,
    source: HistorySource,
    format: String,
}

fn describe_cache() -> &'static Mutex<HashMap<String, DescribedEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<String, DescribedEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Bounded Rayon pool for history scanning so high-core servers (48–128 CPUs) don't spawn
/// dozens of idle worker threads or thrash on futex contention inside `outpost-terminal node`.
fn history_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(2, 8);
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("outpost-hist-{i}"))
            .build()
            .expect("build bounded history rayon pool")
    })
}

/// Harnesses whose `history_session()` metadata depends solely on `path` itself (no sibling files).
fn is_self_contained_source(id: HarnessId, path: &Path) -> bool {
    match id {
        HarnessId::Codex | HarnessId::Pi | HarnessId::Omp => true,
        HarnessId::Claude => !path.components().any(|c| c.as_os_str() == "subagents"),
        _ => false,
    }
}

/// Every `(adapter, home)` native store pointed to by the default environment or any session.
fn roots(sessions: &[StoredSession]) -> HashMap<String, (&'static dyn Harness, String)> {
    let mut found: HashMap<String, (&'static dyn Harness, String)> = HashMap::new();
    let base: BTreeMap<String, String> = std::env::vars().collect();
    for adapter in all_harnesses() {
        let home = adapter.home(&base, None);
        let key = format!("{}\0{home}", adapter.id().as_str());
        found.insert(key, (adapter, home));
    }
    for session in sessions {
        for adapter in all_harnesses() {
            let mut env = base.clone();
            for (k, v) in &session.config.launch.env {
                env.insert(k.clone(), v.clone());
            }
            if adapter.id() == session.tool {
                for (k, v) in &session.storage {
                    env.insert(k.clone(), v.clone());
                }
            }
            let home = adapter.home(&env, Some(Path::new(&session.root_dir)));
            let key = format!("{}\0{home}", adapter.id().as_str());
            found.insert(key, (adapter, home));
        }
    }
    found
}

enum SourceReader {
    Memory {
        data: Vec<u8>,
        source_size: u64,
        modified: String,
        incomplete: bool,
    },
    Disk {
        file: File,
        size: u64,
        modified: String,
    },
}

impl SourceReader {
    fn open(adapter: &dyn Harness, path: &Path) -> MachineResult<Self> {
        if let Some(decoded) = adapter.history_bytes(path)? {
            return Ok(Self::Memory {
                data: decoded.data,
                source_size: decoded.source_size,
                modified: decoded.modified,
                incomplete: decoded.incomplete,
            });
        }
        let meta = fs::metadata(path)?;
        let size = meta.len();
        let modified = file_mtime_ns(&meta);
        let file = File::open(path)?;
        Ok(Self::Disk { file, size, modified })
    }

    fn size(&self) -> u64 {
        match self {
            Self::Memory { data, .. } => data.len() as u64,
            Self::Disk { size, .. } => *size,
        }
    }

    fn source_size(&self) -> u64 {
        match self {
            Self::Memory { source_size, .. } => *source_size,
            Self::Disk { size, .. } => *size,
        }
    }

    fn modified(&self) -> &str {
        match self {
            Self::Memory { modified, .. } | Self::Disk { modified, .. } => modified,
        }
    }

    fn incomplete(&self) -> bool {
        match self {
            Self::Memory { incomplete, .. } => *incomplete,
            Self::Disk { .. } => false,
        }
    }

    /// Read only up to the catalogued end, even while the harness is appending.
    fn records(&mut self, offset: u64) -> MachineResult<Box<dyn BufRead + '_>> {
        match self {
            Self::Memory { data, .. } => Ok(Box::new(&data[offset as usize..])),
            Self::Disk { file, size, .. } => {
                file.seek(SeekFrom::Start(offset))?;
                Ok(Box::new(BufReader::with_capacity(128 * 1024, file.take(*size - offset))))
            }
        }
    }

    /// A record may emit several messages. Each position is a byte inside that record.
    fn record_start(&mut self, position: u64) -> MachineResult<u64> {
        if position >= self.size() {
            return Err(MachineError::conflict("The native history changed. Refresh the history index."));
        }
        let mut end = position;
        while end > 0 && position - end <= MAX_LINE_BYTES as u64 {
            let start = end.saturating_sub(4096);
            let bytes = self.read_at(start, (end - start) as usize);
            if let Some(index) = bytes.iter().rposition(|&b| b == b'\n') {
                return Ok(start + index as u64 + 1);
            }
            end = start;
        }
        if end == 0 {
            Ok(0)
        } else {
            Err(MachineError::bad_request("This native history record exceeds the read limit"))
        }
    }

    fn read_at(&mut self, position: u64, length: usize) -> Vec<u8> {
        let total = self.size();
        if position >= total || length == 0 {
            return Vec::new();
        }
        let to_read = (length as u64).min(total - position) as usize;
        match self {
            Self::Memory { data, .. } => {
                let start = position as usize;
                let end = (start + to_read).min(data.len());
                data[start..end].to_vec()
            }
            Self::Disk { file, .. } => {
                if file.seek(SeekFrom::Start(position)).is_err() {
                    return Vec::new();
                }
                let mut buf = vec![0u8; to_read];
                let mut filled = 0;
                while filled < to_read {
                    match file.read(&mut buf[filled..]) {
                        Ok(0) => break,
                        Ok(n) => filled += n,
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                buf.truncate(filled);
                buf
            }
        }
    }
}

enum DescribeError {
    Limit,
    Other(MachineError),
}

fn describe(
    adapter: &dyn Harness,
    home: &str,
    path: &Path,
    scan: &Scan,
    cache: &ScanCache,
) -> Result<(HistorySource, String), DescribeError> {
    let home_path = Path::new(home);
    confined(home_path, path).map_err(DescribeError::Other)?;
    let path_str = path.to_string_lossy().into_owned();
    let cacheable = is_self_contained_source(adapter.id(), path);
    let cache_key = if cacheable {
        format!("{}\0{home}\0{path_str}", adapter.id().as_str())
    } else {
        String::new()
    };

    if cacheable {
        let cached = describe_cache()
            .lock()
            .ok()
            .and_then(|g| g.get(&cache_key).cloned());
        if let Some(entry) = cached {
            if let Ok(meta) = fs::symlink_metadata(path)
                && meta.file_type().is_file()
                && meta.len() == entry.size
                && file_mtime_ns(&meta) == entry.modified
            {
                return Ok((entry.source, entry.format));
            }
            if let Ok(mut g) = describe_cache().lock() {
                g.remove(&cache_key);
            }
        }
    }

    if scan.check().is_err() {
        return Err(DescribeError::Limit);
    }
    let conversation = adapter
        .history_session(path, home_path, scan, cache)
        .map_err(|e| {
            if e.status == 408 && e.message.contains("scan limit") {
                DescribeError::Limit
            } else {
                DescribeError::Other(e)
            }
        })?;
    let meta = fs::metadata(path).map_err(|e| DescribeError::Other(e.into()))?;
    let size = meta.len();
    let modified = file_mtime_ns(&meta);
    let source = HistorySource {
        id: sha256_hex(format!("{}\0{home}\0{path_str}", adapter.id().as_str()).as_bytes()),
        tool: adapter.id(),
        native_id: conversation.id.clone(),
        home: home.to_owned(),
        path: path_str,
        title: conversation.id,
        cwd: conversation.root,
        forked_from: conversation.forked_from,
        managed_session_id: None,
        size,
        modified: modified.clone(),
    };

    if cacheable
        && let Ok(mut g) = describe_cache().lock()
    {
        if g.len() >= MAX_DESCRIBE_CACHE {
            g.clear();
        }
        g.insert(
            cache_key,
            DescribedEntry {
                size,
                modified,
                source: source.clone(),
                format: conversation.format.clone(),
            },
        );
    }
    Ok((source, conversation.format))
}

fn attribute_managed(sessions: &[StoredSession], source: &mut HistorySource) {
    if let Some(owner) =
        find_conversation_owner(sessions, source.tool, &source.home, &source.native_id, None)
    {
        source.title = owner.name.clone();
        source.managed_session_id = Some(owner.id.clone());
    }
}

/// Paginated, parallel catalog of every native history source across all harnesses and stores.
pub fn catalog(
    sessions: &[StoredSession],
    after: Option<&str>,
    limit: usize,
) -> MachineResult<HistoryCatalog> {
    if let Some(cursor) = after
        && cursor.len() > 8192
    {
        return Err(MachineError::bad_request("Invalid history catalog cursor"));
    }
    if !(1..=200).contains(&limit) {
        return Err(MachineError::bad_request("Invalid history catalog limit"));
    }

    let root_list: Vec<(&'static dyn Harness, String)> =
        roots(sessions).into_values().collect();

    // Parallel filesystem walk across all (adapter, home) roots on our bounded pool.
    let mut candidates: Vec<(String, &'static dyn Harness, String, PathBuf)> = history_pool().install(
        || {
            root_list
                .par_iter()
                .flat_map_iter(|(adapter, home)| {
                    let paths = adapter.history_paths(Path::new(home));
                    paths.into_iter().filter_map(move |path| {
                        let key = format!(
                            "{}\0{home}\0{}",
                            adapter.id().as_str(),
                            path.to_string_lossy()
                        );
                        if after.is_none_or(|cur| key.as_str() > cur) {
                            Some((key, *adapter, home.clone(), path))
                        } else {
                            None
                        }
                    })
                })
                .collect()
        },
    );

    candidates.sort_by(|a, b| a.0.cmp(&b.0));

    let total_candidates = candidates.len();
    let page_len = limit.min(total_candidates);
    let page = &candidates[..page_len];

    let scan = Scan::new(15, 32 * 1024 * 1024);
    let cache = ScanCache::default();

    type DescribedResult = Result<(HistorySource, String), DescribeError>;
    // Describe the page in parallel via our bounded Rayon pool while preserving sorted order.
    let described: Vec<(String, DescribedResult)> = history_pool().install(|| {
        page.par_iter()
            .map(|(key, adapter, home, path)| {
                (key.clone(), describe(*adapter, home, path, &scan, &cache))
            })
            .collect()
    });

    let mut sources = Vec::with_capacity(page_len);
    let mut warnings = Vec::new();
    let mut seen_warnings = HashSet::new();
    let mut last: Option<String> = None;
    let mut hit_limit = false;

    for (key, result) in described {
        match result {
            Ok((mut source, _format)) => {
                attribute_managed(sessions, &mut source);
                sources.push(source);
                last = Some(key);
            }
            Err(DescribeError::Limit) => {
                hit_limit = true;
                let msg = "History metadata scan reached its limit; the next refresh continues this page.".to_owned();
                if seen_warnings.insert(msg.clone()) {
                    warnings.push(msg);
                }
                break;
            }
            Err(DescribeError::Other(_)) => {
                let msg = "An unreadable or invalid native history source was skipped.".to_owned();
                if seen_warnings.insert(msg.clone()) {
                    warnings.push(msg);
                }
                last = Some(key);
            }
        }
    }
    warnings.truncate(10);

    let next = if last.is_some() && (total_candidates > limit || hit_limit) {
        last
    } else {
        None
    };

    Ok(HistoryCatalog { sources, next, warnings })
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryBatchItemRequest {
    pub source: HistorySourceRef,
    pub checkpoint: Option<HistoryCheckpoint>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistorySourceRef {
    pub tool: HarnessId,
    pub home: String,
    pub path: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryReadMessageRequest {
    pub source: HistorySourceRef,
    pub position: u64,
    #[serde(default)]
    pub offset: usize,
    #[serde(default = "default_page_limit")]
    pub limit: usize,
    pub content_hash: String,
}

fn default_page_limit() -> usize {
    8000
}

fn fingerprint(reader: &mut SourceReader, offset: u64) -> (String, u64, String, u64) {
    let prefix_size = offset.min(4096);
    let tail_size = offset.min(256);
    let prefix = sha256_hex(&reader.read_at(0, prefix_size as usize));
    let tail = sha256_hex(&reader.read_at(offset - tail_size, tail_size as usize));
    (prefix, prefix_size, tail, tail_size)
}

fn wire_role(role: HistoryMessageRole) -> HistoryRole {
    match role {
        HistoryMessageRole::User => HistoryRole::User,
        HistoryMessageRole::Assistant => HistoryRole::Assistant,
        HistoryMessageRole::Tool => HistoryRole::Tool,
    }
}

fn wire_kind(kind: HistoryMessageKind) -> &'static str {
    match kind {
        HistoryMessageKind::Message => "message",
        HistoryMessageKind::ToolResult => "tool_result",
        HistoryMessageKind::Summary => "summary",
    }
}

/// Incrementally read complete JSONL records for up to 100 sources from their checkpoints.
pub fn read_batch(
    sessions: &[StoredSession],
    items: &[HistoryBatchItemRequest],
) -> MachineResult<HistoryBatch> {
    if items.len() > 100 {
        return Err(MachineError::bad_request(
            "Provide at most 100 history sources",
        ));
    }

    let allowed = roots(sessions);
    let scan = Scan::new(15, 32 * 1024 * 1024);
    let cache = ScanCache::default();
    let mut files = Vec::new();
    let mut warnings = Vec::new();
    let mut seen_warnings = HashSet::new();
    let mut total_bytes: usize = 0;
    let deadline = Instant::now() + Duration::from_secs(12);

    let mut push_warning = |msg: String| {
        if seen_warnings.insert(msg.clone()) && warnings.len() < 10 {
            warnings.push(msg);
        }
    };

    for item in items {
        if total_bytes >= MAX_BATCH_BYTES || Instant::now() >= deadline {
            break;
        }
        let root_key = format!("{}\0{}", item.source.tool.as_str(), item.source.home);
        let Some(&(adapter, ref home)) = allowed.get(&root_key) else {
            push_warning("History source is outside the configured stores".into());
            continue;
        };
        let path = Path::new(&item.source.path);
        let (mut source, format) = match describe(adapter, home, path, &scan, &cache) {
            Ok(pair) => pair,
            Err(DescribeError::Limit) => {
                push_warning(
                    "History reading reached its metadata limit; refresh again to continue.".into(),
                );
                break;
            }
            Err(DescribeError::Other(err)) => {
                push_warning(err.message.chars().take(200).collect());
                continue;
            }
        };
        attribute_managed(sessions, &mut source);

        let mut reader = match SourceReader::open(adapter, path) {
            Ok(r) => r,
            Err(err) => {
                push_warning(err.message.chars().take(200).collect());
                continue;
            }
        };

        let size = reader.size();
        source.size = size;
        source.modified = reader.modified().to_owned();

        let previous = item.checkpoint.as_ref();
        let mut offset = previous.map(|c| c.offset).unwrap_or(0);
        let mut reset = previous.is_none() || offset > size;
        if let Some(prev) = previous
            && !reset
        {
            let (prefix, _, tail, _) = fingerprint(&mut reader, offset);
            reset = prefix != prev.prefix || tail != prev.tail;
            if size == prev.size && reader.modified() != prev.modified && !reader.incomplete() {
                reset = true;
            }
        }
        if reset {
            offset = 0;
        }
        let generation = match previous {
            Some(prev) if !reset => prev.generation.clone(),
            _ => Uuid::new_v4().simple().to_string(),
        };

        let mut last_identity = if reset {
            None
        } else {
            previous.and_then(|p| p.identity.clone())
        };
        let mut messages = Vec::new();
        let mut records = reader.records(offset)?;
        let mut line = Vec::new();
        'records: while offset < size && total_bytes < MAX_BATCH_BYTES && Instant::now() < deadline {
            line.clear();
            let n = records.by_ref().take(MAX_LINE_BYTES as u64 + 1).read_until(b'\n', &mut line)?;
            if !line.ends_with(b"\n") {
                if n <= MAX_LINE_BYTES {
                    break; // An append will complete this record. Keep its start as the checkpoint.
                }
                // Do not checkpoint halfway through an oversized record still being written.
                let mut skipped = n;
                loop {
                    let buffer = records.fill_buf()?;
                    if buffer.is_empty() || Instant::now() >= deadline {
                        break 'records;
                    }
                    let newline = buffer.iter().position(|&b| b == b'\n');
                    let count = newline.map_or(buffer.len(), |i| i + 1);
                    records.consume(count);
                    skipped += count;
                    if newline.is_some() {
                        break;
                    }
                }
                push_warning("An oversized native history record was skipped.".into());
                total_bytes += skipped;
                offset += skipped as u64;
                continue;
            }
            let start = offset;
            offset += n as u64;
            total_bytes += n;
            line.pop();
            let Some(record) = decode_json_object(&line) else {
                continue;
            };
            for (part, msg) in adapter.history_messages(&record, &format).into_iter().enumerate() {
                if msg.text.trim().is_empty() {
                    continue;
                }
                let kind_str = wire_kind(msg.kind);
                let role = wire_role(msg.role);
                let role_str = match msg.role {
                    HistoryMessageRole::User => "user",
                    HistoryMessageRole::Assistant => "assistant",
                    HistoryMessageRole::Tool => "tool",
                };
                let identity = if let Some(ref native) = msg.identity {
                    format!("{}:{native}", adapter.id().as_str())
                } else {
                    let prev_id = last_identity.as_deref().unwrap_or("");
                    let raw = format!(
                        "{}\0{prev_id}\0{role_str}\0{kind_str}\0{}",
                        source.native_id, msg.text
                    );
                    sha256_hex(raw.as_bytes())[..40].to_owned()
                };
                last_identity = Some(identity.clone());

                let page = history_message_page(&msg.text, 0, MAX_INDEXED_TEXT_CHARS);
                if page.next_offset.is_some() {
                    push_warning(
                        "A very large message was indexed as a prefix; read_message can fetch the remainder while this machine is online."
                            .into(),
                    );
                }
                messages.push(WireHistoryMessage {
                    // Preserve byte offsets across incremental reads and distinguish e.g.
                    // a tool result and a user follow-up sharing one Claude record.
                    position: start + part as u64,
                    identity,
                    role,
                    kind: kind_str.to_owned(),
                    text: page.text,
                    timestamp: msg.timestamp,
                    turn_id: msg.turn_id,
                    truncated: page.next_offset.is_some(),
                    total_chars: page.total_chars as u64,
                    content_hash: sha256_hex(msg.text.as_bytes()),
                });
            }
        }

        drop(records);
        let (prefix, prefix_size, tail, tail_size) = fingerprint(&mut reader, offset);
        let source_size = reader.source_size();
        let modified = reader.modified().to_owned();
        files.push(HistoryBatchFile {
            source,
            checkpoint: HistoryCheckpoint {
                offset,
                size,
                source_size,
                modified,
                generation,
                prefix,
                prefix_size,
                tail,
                tail_size,
                identity: last_identity,
            },
            reset,
            messages,
            pending: offset < size,
        });
    }

    Ok(HistoryBatch { files, warnings })
}

/// Fetch a Unicode-codepoint page of a single indexed message directly from its native transcript.
pub fn read_message(
    sessions: &[StoredSession],
    req: &HistoryReadMessageRequest,
) -> MachineResult<HistoryMessagePage> {
    if !(1..=20_000).contains(&req.limit) {
        return Err(MachineError::bad_request("Invalid history message page"));
    }
    let allowed = roots(sessions);
    let root_key = format!("{}\0{}", req.source.tool.as_str(), req.source.home);
    let Some(&(adapter, ref home)) = allowed.get(&root_key) else {
        return Err(MachineError::bad_request(
            "History source is outside the configured stores",
        ));
    };
    let path = Path::new(&req.source.path);
    let (_source, format) = match describe(
        adapter,
        home,
        path,
        &Scan::new(5, 32 * 1024 * 1024),
        &ScanCache::default(),
    ) {
        Ok(pair) => pair,
        Err(DescribeError::Limit) => {
            return Err(MachineError::new(
                408,
                "History reading reached its metadata limit.",
            ));
        }
        Err(DescribeError::Other(err)) => return Err(err),
    };

    let mut reader = SourceReader::open(adapter, path)?;
    let start = reader.record_start(req.position)?;
    let mut line = Vec::new();
    reader.records(start)?.take(MAX_LINE_BYTES as u64 + 1).read_until(b'\n', &mut line)?;
    if line.pop() != Some(b'\n') {
        return Err(MachineError::bad_request(
            "This native history record exceeds the read limit",
        ));
    }
    if let Some(record) = decode_json_object(&line) {
        for entry in adapter.history_messages(&record, &format) {
            if sha256_hex(entry.text.as_bytes()) == req.content_hash {
                return Ok(history_message_page(&entry.text, req.offset, req.limit));
            }
        }
    }
    Err(MachineError::conflict(
        "The native message changed. Refresh the history index and search again.",
    ))
}

pub async fn catalog_async(
    sessions: Vec<StoredSession>,
    after: Option<String>,
    limit: usize,
) -> MachineResult<HistoryCatalog> {
    tokio::task::spawn_blocking(move || catalog(&sessions, after.as_deref(), limit))
        .await
        .map_err(|e| MachineError::internal(format!("history catalog join failed: {e}")))?
}

pub async fn read_batch_async(
    sessions: Vec<StoredSession>,
    items: Vec<HistoryBatchItemRequest>,
) -> MachineResult<HistoryBatch> {
    tokio::task::spawn_blocking(move || read_batch(&sessions, &items))
        .await
        .map_err(|e| MachineError::internal(format!("history read join failed: {e}")))?
}

pub async fn read_message_async(
    sessions: Vec<StoredSession>,
    req: HistoryReadMessageRequest,
) -> MachineResult<HistoryMessagePage> {
    tokio::task::spawn_blocking(move || read_message(&sessions, &req))
        .await
        .map_err(|e| MachineError::internal(format!("history message join failed: {e}")))?
}

#[allow(dead_code)]
fn _assert_search_limit(_: SearchLimit) {}
