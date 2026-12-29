//! Shared data structures for filesystem scanning, semantic DB inspection,
//! tree aggregation, and safe deletion.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// How an indexed transcript entry is stored on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageKind {
    /// Regular file on disk (Claude, Codex, Kimi, DeepSeek, Antigravity, Pi, omp).
    File,
    /// Virtual session row inside an OpenCode SQLite database (`<db_path>/<session_id>`).
    OpencodeSession,
    /// Present only in `history.sqlite`; transcript file no longer exists on disk (or belongs to another machine).
    DbOnly,
}

/// Indexing status of a path relative to the semantic database (`history.sqlite`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexStatus {
    /// File is in `history.sqlite`, checkpoint matches current file, and all searchable chunks are embedded.
    Indexed,
    /// File is in `history.sqlite`, has some embeddings, but still has pending chunks or incomplete checkpoint.
    Partial,
    /// File is in `history.sqlite` (FTS text indexed), but 0 semantic chunks are embedded yet.
    TextOnly,
    /// File is in `history.sqlite`, but disk file size/mtime changed since last indexed checkpoint.
    Stale,
    /// File exists on disk and matches a harness indexing pattern, but is NOT in `history.sqlite`.
    NotIndexed,
    /// Entry exists in `history.sqlite`, but the corresponding file is missing from disk.
    DbOrphan,
    /// Entry exists in `history.sqlite` for a different enrolled machine (not this host's local filesystem).
    RemoteMachine,
    /// No `history.sqlite` loaded; status unknown.
    NoDatabase,
}

/// A fallback or sibling transcript file that must also be deleted so Outpost
/// does not immediately re-index it on the next sweep.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FallbackFile {
    /// Canonical display path (Linux path for WSL items).
    pub path: String,
    /// Actual OS filesystem path used to delete this file (UNC path on Windows for WSL items).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fs_path: Option<String>,
    pub bytes: u64,
    pub reason: String,
}

/// A discovered harness store root on disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreRoot {
    pub tool: String,
    pub tool_label: String,
    /// Canonical store home (Linux path for WSL items, Windows path for Windows items).
    pub home: String,
    /// Actual OS filesystem path to walk/confine (UNC path on Windows when scanning a WSL distro).
    pub fs_home: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_label: Option<String>,
    pub exists: bool,
    pub from_machine_db: bool,
    pub storage_kind: StorageKind,
}

/// Semantic DB metrics for a single `sources` row in `history.sqlite`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbSourceInfo {
    /// Primary key in `history.sqlite:sources.id` (`sha256(machine_id \0 machine_source_id)`).
    pub source_key: String,
    pub machine_id: String,
    pub machine_name: String,
    pub machine_host: String,
    pub session_id: String,
    pub tool: String,
    pub native_id: String,
    pub home: String,
    pub path: String,
    pub title: String,
    pub cwd: String,
    pub outpost_session: Option<String>,
    pub forked_from: Option<String>,
    pub parent_id: Option<String>,
    pub first_at: Option<String>,
    pub last_at: Option<String>,
    pub checkpoint_offset: Option<u64>,
    pub checkpoint_size: Option<u64>,
    pub checkpoint_source_size: Option<u64>,
    pub checkpoint_modified: Option<String>,
    pub message_count: u64,
    pub truncated_messages: u64,
    pub document_count: u64,
    /// Documents referenced ONLY by this source (would be GC'd on delete).
    pub exclusive_documents: u64,
    pub total_chunks: u64,
    /// Searchable semantic chunks (excludes middle chunks of tool results).
    pub searchable_chunks: u64,
    pub embedded_chunks: u64,
    pub pending_chunks: u64,
    pub embedding_vectors: u64,
    /// Estimated text + normalized bytes across this source's documents.
    pub text_bytes: u64,
    /// Estimated `vec0` raw float32 bytes (`embedding_vectors * 384 * 4`).
    pub vector_bytes: u64,
    /// Estimated bytes exclusively attributable to this source (reclaimable on delete + VACUUM).
    pub estimated_db_bytes: u64,
}

/// Optional WSL bridge reference used when Windows delegates disk scan/delete/preview
/// to `wsl.exe -d <distro> -u <user> -- <helper_path> wsl-bridge ...` (e.g. when `/root`
/// is unreadable via `\\wsl.localhost` because WSL's default user is non-root).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WslBridgeRef {
    pub distro: String,
    pub user: String,
    pub helper_path: String,
}

/// A single managed history item (file on disk, OpenCode session, or DB-only orphan).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryItem {
    /// Stable unique ID for UI selection & API calls (`disk:<source_id>` or `db:<source_key>`).
    pub id: String,
    pub tool: String,
    pub tool_label: String,
    /// Canonical store home matching `history.sqlite` (Linux path for WSL targets).
    pub home: String,
    /// Canonical transcript path matching `history.sqlite` (Linux path for WSL targets).
    pub path: String,
    /// Actual OS store home for file operations (`\\wsl.localhost\...` on Windows for WSL targets).
    pub fs_home: String,
    /// Actual OS file path for reading/deleting (`\\wsl.localhost\...` on Windows for WSL targets).
    pub fs_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wsl_bridge: Option<WslBridgeRef>,
    pub storage_kind: StorageKind,
    pub exists_on_disk: bool,
    /// Primary transcript bytes on disk (or estimated OpenCode DB session payload bytes).
    pub disk_bytes: u64,
    /// Total bytes of fallback/sibling transcripts that will also be deleted.
    pub fallback_bytes: u64,
    pub fallback_files: Vec<FallbackFile>,
    /// `disk_bytes + fallback_bytes`
    pub total_disk_bytes: u64,
    /// Raw mtime nanoseconds string matching Outpost's checkpoint format (for staleness check).
    pub modified_raw: Option<String>,
    /// ISO-8601 UTC timestamp of file modification or latest activity.
    pub modified_at: Option<String>,
    pub native_id: Option<String>,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub managed_session_id: Option<String>,
    pub managed_session_name: Option<String>,
    pub index_status: IndexStatus,
    /// All matching DB source entries (usually 0 or 1; could be >1 if multiple machines share a DB).
    pub db: Option<DbSourceInfo>,
    pub extra_db_source_keys: Vec<String>,
}

/// Aggregated counters rolled up for any directory node (or global summary).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeStats {
    pub item_count: u64,
    pub disk_bytes: u64,
    pub fallback_bytes: u64,
    pub total_disk_bytes: u64,
    pub indexed_count: u64,
    pub partial_count: u64,
    pub text_only_count: u64,
    pub stale_count: u64,
    pub not_indexed_count: u64,
    pub db_orphan_count: u64,
    pub remote_count: u64,
    pub db_messages: u64,
    pub db_truncated_messages: u64,
    pub db_documents: u64,
    pub db_chunks: u64,
    pub db_searchable_chunks: u64,
    pub db_embedded_chunks: u64,
    pub db_pending_chunks: u64,
    pub db_vectors: u64,
    pub db_estimated_bytes: u64,
    pub latest_modified_at: Option<String>,
}

impl TreeStats {
    pub fn add_item(&mut self, item: &HistoryItem) {
        self.item_count += 1;
        self.disk_bytes = self.disk_bytes.saturating_add(item.disk_bytes);
        self.fallback_bytes = self.fallback_bytes.saturating_add(item.fallback_bytes);
        self.total_disk_bytes = self.total_disk_bytes.saturating_add(item.total_disk_bytes);
        match item.index_status {
            IndexStatus::Indexed => self.indexed_count += 1,
            IndexStatus::Partial => self.partial_count += 1,
            IndexStatus::TextOnly => self.text_only_count += 1,
            IndexStatus::Stale => self.stale_count += 1,
            IndexStatus::NotIndexed | IndexStatus::NoDatabase => self.not_indexed_count += 1,
            IndexStatus::DbOrphan => self.db_orphan_count += 1,
            IndexStatus::RemoteMachine => self.remote_count += 1,
        }
        if let Some(ref db) = item.db {
            self.db_messages = self.db_messages.saturating_add(db.message_count);
            self.db_truncated_messages = self
                .db_truncated_messages
                .saturating_add(db.truncated_messages);
            self.db_documents = self.db_documents.saturating_add(db.document_count);
            self.db_chunks = self.db_chunks.saturating_add(db.total_chunks);
            self.db_searchable_chunks = self
                .db_searchable_chunks
                .saturating_add(db.searchable_chunks);
            self.db_embedded_chunks = self.db_embedded_chunks.saturating_add(db.embedded_chunks);
            self.db_pending_chunks = self.db_pending_chunks.saturating_add(db.pending_chunks);
            self.db_vectors = self.db_vectors.saturating_add(db.embedding_vectors);
            self.db_estimated_bytes = self
                .db_estimated_bytes
                .saturating_add(db.estimated_db_bytes);
        }
        let ts = item
            .modified_at
            .as_deref()
            .or_else(|| item.db.as_ref().and_then(|d| d.last_at.as_deref()));
        if let Some(t) = ts
            && self.latest_modified_at.as_deref().is_none_or(|cur| t > cur)
        {
            self.latest_modified_at = Some(t.to_owned());
        }
    }

    pub fn merge(&mut self, other: &TreeStats) {
        self.item_count += other.item_count;
        self.disk_bytes = self.disk_bytes.saturating_add(other.disk_bytes);
        self.fallback_bytes = self.fallback_bytes.saturating_add(other.fallback_bytes);
        self.total_disk_bytes = self.total_disk_bytes.saturating_add(other.total_disk_bytes);
        self.indexed_count += other.indexed_count;
        self.partial_count += other.partial_count;
        self.text_only_count += other.text_only_count;
        self.stale_count += other.stale_count;
        self.not_indexed_count += other.not_indexed_count;
        self.db_orphan_count += other.db_orphan_count;
        self.remote_count += other.remote_count;
        self.db_messages = self.db_messages.saturating_add(other.db_messages);
        self.db_truncated_messages = self
            .db_truncated_messages
            .saturating_add(other.db_truncated_messages);
        self.db_documents = self.db_documents.saturating_add(other.db_documents);
        self.db_chunks = self.db_chunks.saturating_add(other.db_chunks);
        self.db_searchable_chunks = self
            .db_searchable_chunks
            .saturating_add(other.db_searchable_chunks);
        self.db_embedded_chunks = self
            .db_embedded_chunks
            .saturating_add(other.db_embedded_chunks);
        self.db_pending_chunks = self.db_pending_chunks.saturating_add(other.db_pending_chunks);
        self.db_vectors = self.db_vectors.saturating_add(other.db_vectors);
        self.db_estimated_bytes = self
            .db_estimated_bytes
            .saturating_add(other.db_estimated_bytes);
        if let Some(ref t) = other.latest_modified_at
            && self
                .latest_modified_at
                .as_deref()
                .is_none_or(|cur| t.as_str() > cur)
        {
            self.latest_modified_at = Some(t.clone());
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TreeNodeKind {
    Directory,
    File,
}

/// Hierarchical filesystem tree node sent to the UI.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TreeNode {
    /// Unique path key for this node (`dir:<abs_path>` or `item.id`).
    pub id: String,
    pub name: String,
    pub path: String,
    pub kind: TreeNodeKind,
    /// Harness tool ID if all items under this node share one tool.
    pub tool: Option<String>,
    pub tool_label: Option<String>,
    pub stats: TreeStats,
    /// Present for leaf nodes (`kind == File`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<HistoryItem>,
    /// Present for directory nodes (`kind == Directory`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<TreeNode>,
}

/// Per-machine summary inside `history.sqlite`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbMachineSummary {
    pub id: String,
    pub name: String,
    pub host: String,
    pub is_local: bool,
    pub sources: u64,
    pub messages: u64,
    pub searchable_chunks: u64,
    pub embedded_chunks: u64,
    pub pending_chunks: u64,
}

/// Global semantic database overview.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseOverview {
    pub available: bool,
    pub path: Option<String>,
    pub discovered_candidates: Vec<String>,
    pub schema_version: Option<String>,
    pub embedding_model: Option<String>,
    pub db_file_bytes: u64,
    pub wal_file_bytes: u64,
    pub shm_file_bytes: u64,
    pub total_file_bytes: u64,
    pub page_size: u64,
    pub page_count: u64,
    pub freelist_pages: u64,
    pub freelist_bytes: u64,
    pub total_sources: u64,
    pub total_messages: u64,
    pub truncated_messages: u64,
    pub total_documents: u64,
    pub orphan_documents: u64,
    pub total_chunks: u64,
    pub orphan_chunks: u64,
    pub total_embedding_windows: u64,
    pub total_embeddings: u64,
    pub searchable_chunks: u64,
    pub embedded_chunks: u64,
    pub pending_chunks: u64,
    pub document_text_bytes: u64,
    pub chunk_text_bytes: u64,
    pub vector_raw_bytes: u64,
    pub machines: Vec<DbMachineSummary>,
    pub selected_machine_id: Option<String>,
    pub detected_local_machine_id: Option<String>,
    pub error: Option<String>,
}

/// Complete snapshot returned by `GET /api/scan`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanReport {
    pub scanned_at: String,
    pub scan_duration_ms: u64,
    pub data_dir: String,
    pub state_dir: String,
    pub roots: Vec<StoreRoot>,
    pub database: DatabaseOverview,
    pub summary: TreeStats,
    pub by_tool: BTreeMap<String, TreeStats>,
    /// Filesystem-first tree of all indexed paths currently on disk.
    pub filesystem_tree: Vec<TreeNode>,
    /// Tree of DB-only entries (orphans whose disk file is gone, plus remote machine sources).
    pub db_only_tree: Vec<TreeNode>,
    /// Flat lookup count for quick UI reference.
    pub total_items: usize,
    pub warnings: Vec<String>,
}

/// Preview of a single session's messages (to help decide if it is important).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageSnippet {
    pub role: String,
    pub kind: String,
    pub timestamp: Option<String>,
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ItemPreview {
    pub item_id: String,
    pub source: String,
    pub total_messages: Option<u64>,
    pub snippets: Vec<MessageSnippet>,
    pub note: Option<String>,
}

/// Request payload for dry-run preview & actual deletion.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteRequest {
    pub item_ids: Vec<String>,
    #[serde(default = "default_true")]
    pub delete_filesystem: bool,
    #[serde(default = "default_true")]
    pub delete_database: bool,
    #[serde(default = "default_true")]
    pub vacuum_db: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteFileEntry {
    pub path: String,
    pub bytes: u64,
    pub is_fallback: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeletePreview {
    pub item_count: usize,
    pub files_to_delete: Vec<DeleteFileEntry>,
    pub total_disk_bytes: u64,
    pub opencode_sessions: Vec<(String, String)>,
    pub db_sources_to_delete: usize,
    pub db_messages_to_delete: u64,
    pub db_exclusive_documents: u64,
    pub db_shared_documents_preserved: u64,
    pub db_exclusive_chunks: u64,
    pub db_shared_chunks_preserved: u64,
    pub db_exclusive_vectors: u64,
    pub db_estimated_reclaim_bytes: u64,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteReport {
    pub deleted_files: usize,
    pub deleted_fallback_files: usize,
    pub pruned_empty_dirs: usize,
    pub disk_bytes_freed: u64,
    pub opencode_sessions_deleted: usize,
    pub db_sources_deleted: usize,
    pub db_messages_deleted: u64,
    pub db_documents_deleted: u64,
    pub db_chunks_deleted: u64,
    pub db_vectors_deleted: u64,
    pub db_bytes_before: u64,
    pub db_bytes_after: u64,
    pub db_vacuumed: bool,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GcReport {
    pub orphan_documents_deleted: u64,
    pub orphan_chunks_deleted: u64,
    pub orphan_vectors_deleted: u64,
    pub db_bytes_before: u64,
    pub db_bytes_after: u64,
    pub db_vacuumed: bool,
    pub warnings: Vec<String>,
}

/// Full-text content search hit mapped back to a scanned item ID.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchItemHit {
    pub item_id: String,
    pub source_key: Option<String>,
    pub hit_count: u64,
    pub user_hit_count: u64,
    pub match_reasons: Vec<String>,
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentSearchResponse {
    pub query: String,
    pub role: String,
    pub include_lineage: bool,
    pub duration_ms: u64,
    pub db_searched: bool,
    pub total_matched_items: usize,
    pub hits: Vec<SearchItemHit>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedItem {
    pub item_id: String,
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RelatedResponse {
    pub anchor_item_id: String,
    pub outpost_session: Option<String>,
    pub cwd: Option<String>,
    pub lineage_and_session: Vec<RelatedItem>,
    pub same_cwd: Vec<RelatedItem>,
}
