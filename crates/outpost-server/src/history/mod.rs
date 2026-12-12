//! Cross-machine Conversation History Hub (`HistoryHub`):
//! - Per-account rebuildable `history.sqlite` (Local) / `history/<user_id>.sqlite` (Hosted)
//!   with pooled concurrent WAL readers + static `sqlite-vec` + FTS5 trigram.
//! - Priority-preempted batched embeddings (`ort` q8 ONNX / `candle` on Intel macOS).
//! - Background polling (10s + 100ms backfill continuation, max 3 machines concurrently).
//! - All 5 history MCP tools: `search_history`, `read_context`, `read_message`, `get_session`, `refresh_index`.

pub mod embeddings;
pub mod store;

use crate::auth::{Deployment, Owner};
use crate::error::{ServerError, ServerResult};
use crate::history::embeddings::{
    is_download_restarted, normalize_http_endpoint, normalize_http_proxy, EmbedKind, EmbedPriority,
    Embedder, EmbedderSnapshot, EmbedderState, EmbeddingDownloadConfig, EmbeddingSourceMode,
    PriorityEmbedder, DEFAULT_EMBED_BATCH_SIZE, EMBEDDING_CONFIG_SETTING_KEY,
};
use crate::history::store::{Coverage, HistoryStore, NativeMessageSource};
use crate::machines::Machines;
use crate::sessions::{resolve_target, TargetContext};
use crate::signed::{now_iso, now_ms};
use axum::body::Body;
use dashmap::DashMap;
use futures_util::future::BoxFuture;
use outpost_protocol::history::{
    HistoryBatch, HistoryBatchFile, HistoryCatalog, HistoryMachine, HistoryMessagePage,
    HistorySearchInput, HistorySource,
};
use outpost_protocol::target::{DeploymentMode, Target};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{OnceCell, Semaphore};
use tokio_util::sync::CancellationToken;

pub fn is_history_tool(tool: &str) -> bool {
    matches!(
        tool,
        "search_history" | "read_context" | "read_message" | "get_session" | "refresh_index"
    )
}

pub trait HistoryReader: Send + Sync {
    fn catalog(
        &self,
        ctx: TargetContext,
        after: Option<String>,
    ) -> BoxFuture<'static, ServerResult<HistoryCatalog>>;

    fn read(
        &self,
        ctx: TargetContext,
        sources: Vec<Value>,
    ) -> BoxFuture<'static, ServerResult<HistoryBatch>>;

    fn message(
        &self,
        ctx: TargetContext,
        source: NativeMessageSource,
    ) -> BoxFuture<'static, ServerResult<HistoryMessagePage>>;
}

pub struct MachineHistoryReader;

impl HistoryReader for MachineHistoryReader {
    fn catalog(
        &self,
        ctx: TargetContext,
        after: Option<String>,
    ) -> BoxFuture<'static, ServerResult<HistoryCatalog>> {
        Box::pin(async move {
            ctx.machine
                .call(
                    "history.catalog",
                    json!({ "after": after }),
                    Duration::from_secs(20),
                    None,
                )
                .await
        })
    }

    fn read(
        &self,
        ctx: TargetContext,
        sources: Vec<Value>,
    ) -> BoxFuture<'static, ServerResult<HistoryBatch>> {
        Box::pin(async move {
            ctx.machine
                .call(
                    "history.read",
                    json!({ "sources": sources }),
                    Duration::from_secs(20),
                    None,
                )
                .await
        })
    }

    fn message(
        &self,
        ctx: TargetContext,
        source: NativeMessageSource,
    ) -> BoxFuture<'static, ServerResult<HistoryMessagePage>> {
        Box::pin(async move {
            ctx.machine
                .call(
                    "history.message",
                    json!({
                        "source": source.source,
                        "position": source.position,
                        "contentHash": source.content_hash,
                        "offset": source.offset,
                        "limit": source.limit,
                    }),
                    Duration::from_secs(20),
                    None,
                )
                .await
        })
    }
}

#[derive(Default)]
struct MachineSyncState {
    after: Option<String>,
    pending: HashMap<String, HistorySource>,
    refreshing: bool,
    checked_at: Option<String>,
    error: Option<String>,
    warnings: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SyncMode {
    /// Start or continue a sweep across every configured machine (periodic timer / initial watch).
    Full,
    /// Continuation pass (100ms): only advance machines that still have catalog pages or pending
    /// files, never restarting already-completed machines.
    Continue,
}

struct AccountHistory {
    owner: Mutex<Owner>,
    store: HistoryStore,
    machines: Mutex<Vec<HistoryMachine>>,
    states: Mutex<HashMap<String, MachineSyncState>>,
    syncing: AtomicBool,
    full_sync_requested: AtomicBool,
    embedding_running: AtomicBool,
    continuation_scheduled: AtomicBool,
    embedding_error: Mutex<Option<String>>,
    embedding_retry_at_ms: Mutex<i64>,
    embedding_chunks_per_sec: Mutex<Option<f64>>,
    closed: AtomicBool,
}

pub struct HistoryHubOptions {
    pub background: bool,
    pub embedder: Option<Arc<dyn Embedder>>,
    pub reader: Option<Arc<dyn HistoryReader>>,
}

impl Default for HistoryHubOptions {
    fn default() -> Self {
        Self { background: true, embedder: None, reader: None }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryMachineStatus {
    pub id: String,
    pub name: String,
    pub host: String,
    pub checked_at: Option<String>,
    pub error: Option<String>,
    pub warnings: Vec<String>,
    pub indexing: bool,
}

/// Conservative fallback embedding speed (chunks/sec) before the first batch completes.
const INITIAL_EMBED_RATE_FALLBACK_CPS: f64 = 12.0;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryStatus {
    pub mode: DeploymentMode,
    pub can_configure: bool,
    pub coverage: Coverage,
    pub embedding_running: bool,
    pub embedding_error: Option<String>,
    pub embedding_eta_seconds: Option<u64>,
    pub embedding: Option<EmbedderSnapshot>,
    pub machines: Vec<HistoryMachineStatus>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingConfigInput {
    pub source: EmbeddingSourceMode,
    #[serde(default)]
    pub custom_endpoint: Option<String>,
    #[serde(default)]
    pub proxy_url: Option<String>,
}

pub struct HistoryHub {
    deployment: Arc<Deployment>,
    machines: Arc<Machines>,
    multiplex_dir: Option<PathBuf>,
    reader: Arc<dyn HistoryReader>,
    embedder: Arc<dyn Embedder>,
    background: bool,
    accounts: DashMap<String, Arc<OnceCell<Arc<AccountHistory>>>>,
    cancel: CancellationToken,
}

impl HistoryHub {
    pub fn new(
        deployment: Arc<Deployment>,
        machines: Arc<Machines>,
        multiplex_dir: Option<PathBuf>,
        options: HistoryHubOptions,
    ) -> Arc<Self> {
        let embedder = options.embedder.unwrap_or_else(|| {
            let mut saved = deployment
                .db
                .get_setting_sync(EMBEDDING_CONFIG_SETTING_KEY)
                .ok()
                .flatten()
                .and_then(|raw| serde_json::from_str::<EmbeddingDownloadConfig>(&raw).ok())
                .unwrap_or_default();
            if deployment.mode() != DeploymentMode::Local {
                if saved.source == EmbeddingSourceMode::Custom {
                    saved.source = EmbeddingSourceMode::Auto;
                }
                saved.custom_endpoint = None;
                saved.proxy_url = None;
            }
            PriorityEmbedder::with_config(deployment.directory.clone(), None, saved)
        });
        let reader = options
            .reader
            .unwrap_or_else(|| Arc::new(MachineHistoryReader));
        Arc::new(Self {
            deployment,
            machines,
            multiplex_dir,
            reader,
            embedder,
            background: options.background,
            accounts: DashMap::new(),
            cancel: CancellationToken::new(),
        })
    }

    fn db_path(&self, user_id: &str) -> PathBuf {
        if self.deployment.mode() == DeploymentMode::Local {
            self.deployment.directory.join("history.sqlite")
        } else {
            self.deployment
                .directory
                .join("history")
                .join(format!("{user_id}.sqlite"))
        }
    }

    fn loaded_account(&self, user: &str) -> Option<Arc<AccountHistory>> {
        self.accounts.get(user)?.get().cloned()
    }

    fn loaded_accounts(&self) -> Vec<Arc<AccountHistory>> {
        self.accounts.iter().filter_map(|entry| entry.get().cloned()).collect()
    }

    async fn account(&self, owner: &Owner) -> ServerResult<Arc<AccountHistory>> {
        // Opening a large index can include a one-time queue upgrade. Concurrent
        // callers share one open without blocking terminal I/O or other accounts.
        let slot = self.accounts.entry(owner.user_id.clone()).or_default().clone();
        let acct = slot.get_or_try_init(|| async {
            let path = self.db_path(&owner.user_id);
            let secret = format!("{}:{}", self.deployment.secret, owner.user_id);
            let store = tokio::task::spawn_blocking(move || HistoryStore::open(&path, &secret))
                .await
                .map_err(|e| ServerError::internal(format!("History open task failed: {e}")))??;
            Ok::<_, ServerError>(Arc::new(AccountHistory {
                owner: Mutex::new(owner.clone()),
                store,
                machines: Mutex::new(Vec::new()),
                states: Mutex::new(HashMap::new()),
                syncing: AtomicBool::new(false),
                full_sync_requested: AtomicBool::new(false),
                embedding_running: AtomicBool::new(false),
                continuation_scheduled: AtomicBool::new(false),
                embedding_error: Mutex::new(None),
                embedding_retry_at_ms: Mutex::new(0),
                embedding_chunks_per_sec: Mutex::new(None),
                closed: AtomicBool::new(false),
            }))
        }).await?;
        *acct.owner.lock() = owner.clone();
        Ok(acct.clone())
    }

    pub fn start(self: &Arc<Self>) {
        if !self.background {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            // Warm background owners & pre-warm the shared embedding engine without blocking the sync loop.
            if let Ok(owners) = this.deployment.background_owners().await {
                for owner in &owners {
                    this.watch(owner);
                }
                let embedder = this.embedder.clone();
                tokio::spawn(async move {
                    let _ = embedder
                        .embed_batch(
                            EmbedKind::Query,
                            EmbedPriority::Background,
                            vec!["warmup".into()],
                        )
                        .await;
                });
            }

            let mut interval = tokio::time::interval(Duration::from_secs(10));
            interval.tick().await;
            loop {
                tokio::select! {
                    _ = this.cancel.cancelled() => return,
                    _ = interval.tick() => {
                        if let Ok(owners) = this.deployment.background_owners().await {
                            for owner in owners {
                                if this.loaded_account(&owner.user_id).is_none() {
                                    this.watch(&owner);
                                }
                            }
                        }
                        let keys: Vec<String> = this.accounts.iter().map(|e| e.key().clone()).collect();
                        for uid in keys {
                            let valid = this.deployment.account(&uid).is_some();
                            if !valid {
                                if let Some((_, slot)) = this.accounts.remove(&uid)
                                    && let Some(acct) = slot.get()
                                {
                                    acct.closed.store(true, Ordering::SeqCst);
                                }
                            } else if let Some(acct) = this.loaded_account(&uid) {
                                this.spawn_sync(acct, SyncMode::Full);
                            }
                        }
                    }
                }
            }
        });
    }

    pub fn watch(self: &Arc<Self>, owner: &Owner) {
        if self.cancel.is_cancelled() || !self.background {
            return;
        }
        // Ordinary requests (including search and status polls) must not start
        // a catalog sweep on every call. Active accounts already have a timer.
        if let Some(acct) = self.loaded_account(&owner.user_id) {
            *acct.owner.lock() = owner.clone();
            return;
        }
        let this = self.clone();
        let owner = owner.clone();
        tokio::spawn(async move {
            if let Ok(acct) = this.account(&owner).await {
                this.spawn_sync(acct, SyncMode::Full);
            }
        });
    }

    pub fn forget_target(&self, owner: &Owner, target_id: &str) {
        if let Some(acct) = self.loaded_account(&owner.user_id) {
            acct.states.lock().remove(target_id);
            acct.machines.lock().retain(|m| m.id != target_id);
        }
    }

    pub fn close(&self) {
        self.cancel.cancel();
        for acct in self.loaded_accounts() {
            acct.closed.store(true, Ordering::SeqCst);
        }
        self.accounts.clear();
        self.embedder.close();
    }

    async fn load_machines(&self, acct: &Arc<AccountHistory>) -> ServerResult<Vec<HistoryMachine>> {
        let owner = acct.owner.lock().clone();
        let targets = self.deployment.db.list_targets(owner.user_id.clone()).await?;
        let machines: Vec<HistoryMachine> = targets
            .iter()
            .map(|t| HistoryMachine {
                id: t.id().to_owned(),
                name: t.name().to_owned(),
                host: target_host_label(t),
            })
            .collect();
        let valid_ids: HashSet<&str> = machines.iter().map(|m| m.id.as_str()).collect();
        acct.states
            .lock()
            .retain(|id, _| valid_ids.contains(id.as_str()));
        *acct.machines.lock() = machines.clone();
        Ok(machines)
    }

    fn spawn_sync(self: &Arc<Self>, acct: Arc<AccountHistory>, mode: SyncMode) {
        if self.cancel.is_cancelled() || acct.closed.load(Ordering::Relaxed) {
            return;
        }
        if acct
            .syncing
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            if mode == SyncMode::Full {
                acct.full_sync_requested.store(true, Ordering::SeqCst);
            }
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            let res = this.run_sync(&acct, mode).await;
            if let Err(err) = res {
                tracing::warn!(error = %err.message, "history background sync failed");
            }
            acct.syncing.store(false, Ordering::SeqCst);

            let want_full = acct.full_sync_requested.swap(false, Ordering::SeqCst);
            let has_more = {
                let st = acct.states.lock();
                st.values()
                    .any(|s| s.error.is_none() && (s.after.is_some() || !s.pending.is_empty()))
            };
            let next_mode = if want_full {
                Some(SyncMode::Full)
            } else if has_more {
                Some(SyncMode::Continue)
            } else {
                None
            };
            if let Some(next_mode) = next_mode
                && !this.cancel.is_cancelled()
                && !acct.closed.load(Ordering::Relaxed)
                && acct
                    .continuation_scheduled
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                let this2 = this.clone();
                let acct2 = acct.clone();
                tokio::spawn(async move {
                    tokio::select! {
                        _ = this2.cancel.cancelled() => {}
                        _ = tokio::time::sleep(Duration::from_millis(100)) => {
                            acct2.continuation_scheduled.store(false, Ordering::SeqCst);
                            this2.spawn_sync(acct2, next_mode);
                        }
                    }
                });
            }
        });
    }

    async fn run_sync(
        self: &Arc<Self>,
        acct: &Arc<AccountHistory>,
        mode: SyncMode,
    ) -> ServerResult<()> {
        let machines = self.load_machines(acct).await?;
        let to_refresh: Vec<HistoryMachine> = match mode {
            SyncMode::Full => machines.clone(),
            SyncMode::Continue => {
                let states = acct.states.lock();
                machines
                    .iter()
                    .filter(|m| {
                        states.get(&m.id).is_some_and(|s| {
                            s.error.is_none() && (s.after.is_some() || !s.pending.is_empty())
                        })
                    })
                    .cloned()
                    .collect()
            }
        };
        let sem = Arc::new(Semaphore::new(3));
        let mut handles = Vec::new();
        for m in to_refresh {
            if self.cancel.is_cancelled() || acct.closed.load(Ordering::Relaxed) {
                break;
            }
            let permit = sem.clone().acquire_owned().await.ok();
            let this = self.clone();
            let acct_c = acct.clone();
            handles.push(tokio::spawn(async move {
                let _p = permit;
                this.refresh_machine(&acct_c, &m, mode).await;
            }));
        }
        for h in handles {
            let _ = h.await;
        }
        if !self.cancel.is_cancelled()
            && !acct.closed.load(Ordering::Relaxed)
            && !machines.is_empty()
        {
            self.pump_embeddings(acct.clone());
        }
        Ok(())
    }

    async fn refresh_machine(&self, acct: &Arc<AccountHistory>, machine: &HistoryMachine, mode: SyncMode) {
        let after = {
            let mut states = acct.states.lock();
            let st = states.entry(machine.id.clone()).or_default();
            if st.refreshing {
                return;
            }
            st.refreshing = true;
            st.after.clone()
        };

        let result: ServerResult<()> = async {
            let owner = acct.owner.lock().clone();
            let ctx = resolve_target(
                &self.deployment,
                &self.machines,
                self.multiplex_dir.clone(),
                &owner,
                &machine.id,
            )
            .await?;

            // After the last catalog page, drain the queued files directly.
            // Restarting discovery for every batch rescanned all transcript directories.
            if mode == SyncMode::Full || after.is_some() {
                let catalog = self.reader.catalog(ctx.clone(), after).await?;
                if self.cancel.is_cancelled() || acct.closed.load(Ordering::Relaxed) {
                    return Ok(());
                }
                let changed = acct.store.catalog_sources(machine.clone(), catalog.sources).await?;
                let mut states = acct.states.lock();
                let st = states.entry(machine.id.clone()).or_default();
                st.after = catalog.next;
                st.warnings = catalog.warnings;
                for s in changed {
                    st.pending.insert(s.id.clone(), s);
                }
            }
            let batch_pending: Vec<HistorySource> = {
                let mut states = acct.states.lock();
                let st = states.entry(machine.id.clone()).or_default();
                let mut list: Vec<HistorySource> = st.pending.values().cloned().collect();
                list.sort_by(|a, b| {
                    let am = a.modified.parse::<i128>().unwrap_or(0);
                    let bm = b.modified.parse::<i128>().unwrap_or(0);
                    bm.cmp(&am)
                });
                list.truncate(100);
                list
            };

            if !batch_pending.is_empty() {
                let sources_with_cp = acct
                    .store
                    .checkpoints(machine.id.clone(), batch_pending.clone())
                    .await?;
                let prev_offsets: HashMap<String, Option<u64>> = sources_with_cp
                    .iter()
                    .filter_map(|item| {
                        let id = item.get("source")?.get("id")?.as_str()?.to_owned();
                        let off = item
                            .get("checkpoint")
                            .and_then(|c| c.get("offset"))
                            .and_then(Value::as_u64);
                        Some((id, off))
                    })
                    .collect();
                let batch = self.reader.read(ctx, sources_with_cp).await?;
                if self.cancel.is_cancelled() || acct.closed.load(Ordering::Relaxed) {
                    return Ok(());
                }
                self.ingest_chunked(acct, machine, &batch).await?;
                let returned_ids: HashSet<&str> =
                    batch.files.iter().map(|f| f.source.id.as_str()).collect();
                let last_returned_pos = batch_pending
                    .iter()
                    .rposition(|s| returned_ids.contains(s.id.as_str()));
                let hit_metadata_limit = batch
                    .warnings
                    .iter()
                    .any(|w| w.contains("metadata limit"));

                let mut states = acct.states.lock();
                let st = states.entry(machine.id.clone()).or_default();
                for f in &batch.files {
                    // Remove completed files AND files that made zero forward progress (e.g., an
                    // incomplete trailing record lacking '\n') so continuation doesn't spin every
                    // 100ms; the next periodic sweep will pick them up once they grow.
                    let stalled = f.pending
                        && !f.reset
                        && prev_offsets.get(&f.source.id).copied().flatten()
                            == Some(f.checkpoint.offset);
                    if !f.pending || stalled {
                        st.pending.remove(&f.source.id);
                    }
                }
                // Drop sources that `read_batch` skipped (unreadable/deleted/outside store) so
                // they cannot pin `st.pending` non-empty forever.
                for (idx, src) in batch_pending.iter().enumerate() {
                    if !returned_ids.contains(src.id.as_str()) {
                        let skipped_before_tail = last_returned_pos.is_some_and(|last| idx < last);
                        if skipped_before_tail || (batch.files.is_empty() && !hit_metadata_limit) {
                            st.pending.remove(&src.id);
                        }
                    }
                }
                for w in batch.warnings {
                    if !st.warnings.contains(&w) && st.warnings.len() < 10 {
                        st.warnings.push(w);
                    }
                }
            }

            let mut states = acct.states.lock();
            let st = states.entry(machine.id.clone()).or_default();
            st.checked_at = Some(now_iso());
            st.error = None;
            Ok(())
        }
        .await;

        let mut states = acct.states.lock();
        let st = states.entry(machine.id.clone()).or_default();
        st.refreshing = false;
        if let Err(err) = result {
            st.error = Some(err.message.chars().take(400).collect());
        }
    }

    /// Bound each SQLite write transaction (<= 32 messages or 256 KiB) so interactive searches
    /// never wait long; advance checkpoint only on the final chunk of each file.
    async fn ingest_chunked(
        &self,
        acct: &Arc<AccountHistory>,
        machine: &HistoryMachine,
        batch: &HistoryBatch,
    ) -> ServerResult<()> {
        for file in &batch.files {
            if file.messages.is_empty() {
                acct.store
                    .ingest_batch(
                        machine.clone(),
                        HistoryBatch { files: vec![file.clone()], warnings: Vec::new() },
                        true,
                    )
                    .await?;
                continue;
            }
            let mut start = 0usize;
            let mut first = true;
            while start < file.messages.len() {
                let mut end = start;
                let mut bytes = 0usize;
                while end < file.messages.len() && end - start < 32 && bytes < 256 * 1024 {
                    bytes += file.messages[end].text.len();
                    end += 1;
                }
                let slice = HistoryBatchFile {
                    source: file.source.clone(),
                    checkpoint: file.checkpoint.clone(),
                    reset: first && file.reset,
                    messages: file.messages[start..end].to_vec(),
                    pending: file.pending,
                };
                let commit_cp = end == file.messages.len();
                acct.store
                    .ingest_batch(
                        machine.clone(),
                        HistoryBatch { files: vec![slice], warnings: Vec::new() },
                        commit_cp,
                    )
                    .await?;
                first = false;
                start = end;
            }
        }
        Ok(())
    }

    fn pump_embeddings(self: &Arc<Self>, acct: Arc<AccountHistory>) {
        if self.cancel.is_cancelled() || acct.closed.load(Ordering::Relaxed) {
            return;
        }
        if now_ms() < *acct.embedding_retry_at_ms.lock() {
            return;
        }
        if acct
            .embedding_running
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                if this.cancel.is_cancelled() || acct.closed.load(Ordering::Relaxed) {
                    break;
                }
                let ids: Vec<String> = acct.machines.lock().iter().map(|m| m.id.clone()).collect();
                let batch_started = std::time::Instant::now();
                match acct
                    .store
                    .embed_pending(&this.embedder, ids, DEFAULT_EMBED_BATCH_SIZE)
                    .await
                {
                    Ok(0) => break,
                    Ok(embedded) => {
                        let secs = batch_started.elapsed().as_secs_f64().max(0.01);
                        let sample_cps = (embedded as f64 / secs).clamp(0.1, 10_000.0);
                        {
                            let mut rate = acct.embedding_chunks_per_sec.lock();
                            *rate = Some(match *rate {
                                Some(prev) => prev * 0.75 + sample_cps * 0.25,
                                None => sample_cps,
                            });
                        }
                        *acct.embedding_error.lock() = None;
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    Err(err) => {
                        *acct.embedding_error.lock() =
                            Some(err.message.chars().take(300).collect());
                        *acct.embedding_retry_at_ms.lock() = now_ms() + 60_000;
                        break;
                    }
                }
            }
            acct.embedding_running.store(false, Ordering::SeqCst);
        });
    }

    fn machine_status_list(
        &self,
        acct: &AccountHistory,
        machines: &[HistoryMachine],
    ) -> Vec<HistoryMachineStatus> {
        let states = acct.states.lock();
        machines
            .iter()
            .map(|m| {
                let st = states.get(&m.id);
                let indexing = st.is_none_or(|s| {
                    s.checked_at.is_none() || s.after.is_some() || !s.pending.is_empty()
                });
                HistoryMachineStatus {
                    id: m.id.clone(),
                    name: m.name.clone(),
                    host: m.host.clone(),
                    checked_at: st.and_then(|s| s.checked_at.clone()),
                    error: st.and_then(|s| s.error.clone()),
                    warnings: st.map(|s| s.warnings.clone()).unwrap_or_default(),
                    indexing,
                }
            })
            .collect()
    }

    fn machine_status(&self, acct: &AccountHistory, machines: &[HistoryMachine]) -> Vec<Value> {
        self.machine_status_list(acct, machines)
            .into_iter()
            .map(|item| serde_json::to_value(item).unwrap_or(Value::Null))
            .collect()
    }

    fn current_embedding_error(&self, acct: &AccountHistory) -> Option<String> {
        self.embedder
            .snapshot()
            .and_then(|snap| snap.error)
            .or_else(|| acct.embedding_error.lock().clone())
    }

    fn spawn_warmup_and_pump(self: &Arc<Self>, acct: &Arc<AccountHistory>) {
        let need_warmup = self
            .embedder
            .snapshot()
            .is_some_and(|s| s.state != EmbedderState::Ready);
        if need_warmup {
            let embedder = self.embedder.clone();
            let this = self.clone();
            let acct_c = acct.clone();
            tokio::spawn(async move {
                match embedder
                    .embed_batch(
                        EmbedKind::Query,
                        EmbedPriority::Background,
                        vec!["warmup".into()],
                    )
                    .await
                {
                    Ok(_) => {
                        for a in this.loaded_accounts() {
                            *a.embedding_error.lock() = None;
                            *a.embedding_retry_at_ms.lock() = 0;
                            this.pump_embeddings(a);
                        }
                    }
                    Err(err) => {
                        if !is_download_restarted(&err) {
                            *acct_c.embedding_error.lock() =
                                Some(err.message.chars().take(300).collect());
                            *acct_c.embedding_retry_at_ms.lock() = now_ms() + 60_000;
                        }
                    }
                }
            });
        } else {
            self.pump_embeddings(acct.clone());
        }
    }

    /// Snapshot of history search coverage, embedding model health, and per-machine sync state.
    pub async fn status(self: &Arc<Self>, owner: &Owner) -> ServerResult<HistoryStatus> {
        self.watch(owner);
        let acct = self.account(owner).await?;
        let machines = self.load_machines(&acct).await?;
        let ids: Vec<String> = machines.iter().map(|m| m.id.clone()).collect();
        let coverage = acct.store.coverage(ids).await?;
        let embedding = self.embedder.snapshot();
        let embedding_error = embedding
            .as_ref()
            .and_then(|s| s.error.clone())
            .or_else(|| acct.embedding_error.lock().clone());
        let embedding_eta_seconds = if coverage.pending_chunks == 0 || embedding_error.is_some() {
            None
        } else {
            let cps = acct
                .embedding_chunks_per_sec
                .lock()
                .unwrap_or(INITIAL_EMBED_RATE_FALLBACK_CPS)
                .max(0.1);
            Some(((coverage.pending_chunks as f64) / cps).ceil() as u64)
        };
        let mode = self.deployment.mode();
        Ok(HistoryStatus {
            mode,
            can_configure: mode == DeploymentMode::Local,
            coverage,
            embedding_running: acct.embedding_running.load(Ordering::Relaxed),
            embedding_error,
            embedding_eta_seconds,
            embedding,
            machines: self.machine_status_list(&acct, &machines),
        })
    }

    /// Trigger a full machine sync and immediately retry embedding backfill.
    pub async fn refresh_status(self: &Arc<Self>, owner: &Owner) -> ServerResult<HistoryStatus> {
        let acct = self.account(owner).await?;
        *acct.embedding_retry_at_ms.lock() = 0;
        *acct.embedding_error.lock() = None;
        self.spawn_sync(acct.clone(), SyncMode::Full);
        self.spawn_warmup_and_pump(&acct);
        self.status(owner).await
    }

    /// Clear backoff and retry downloading/initializing the embedding model right away.
    pub async fn retry_embeddings(self: &Arc<Self>, owner: &Owner) -> ServerResult<HistoryStatus> {
        let acct = self.account(owner).await?;
        for account in self.loaded_accounts() {
            *account.embedding_retry_at_ms.lock() = 0;
            *account.embedding_error.lock() = None;
        }
        self.spawn_warmup_and_pump(&acct);
        self.status(owner).await
    }

    /// Update embedding model download source/proxy (subject to Local vs Hosted security rules)
    /// and trigger an immediate retry.
    pub async fn update_embedding_config(
        self: &Arc<Self>,
        owner: &Owner,
        input: EmbeddingConfigInput,
    ) -> ServerResult<HistoryStatus> {
        let is_local = self.deployment.mode() == DeploymentMode::Local;
        let raw_custom = input
            .custom_endpoint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let raw_proxy = input
            .proxy_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        if !is_local
            && (input.source == EmbeddingSourceMode::Custom
                || raw_custom.is_some()
                || raw_proxy.is_some())
        {
            return Err(ServerError::forbidden(
                "Custom endpoints and proxies can only be configured in local mode. In hosted mode, set HF_ENDPOINT or HTTPS_PROXY on the server.",
            ));
        }

        let custom_endpoint = match (input.source, raw_custom) {
            (EmbeddingSourceMode::Custom, None) => {
                return Err(ServerError::bad_request(
                    "Custom mirror URL is required when source is custom.",
                ));
            }
            (_, Some(raw)) => Some(normalize_http_endpoint(raw, "Custom mirror URL")?),
            (_, None) => None,
        };
        let proxy_url = match raw_proxy {
            Some(raw) => Some(normalize_http_proxy(raw)?),
            None => None,
        };

        let config = EmbeddingDownloadConfig {
            source: input.source,
            custom_endpoint,
            proxy_url,
        };
        let serialized = serde_json::to_string(&config)?;
        self.deployment
            .db
            .set_setting(EMBEDDING_CONFIG_SETTING_KEY.to_owned(), serialized)
            .await?;
        self.embedder.update_config(config)?;
        self.retry_embeddings(owner).await
    }

    /// Stream and SHA-256 verify a manually uploaded embedding model file (local mode only).
    pub async fn install_model_file(
        self: &Arc<Self>,
        owner: &Owner,
        rel: String,
        body: Body,
    ) -> ServerResult<HistoryStatus> {
        if self.deployment.mode() != DeploymentMode::Local {
            return Err(ServerError::forbidden(
                "Manual model file uploads are only available in local mode.",
            ));
        }
        self.embedder.install_model_file(rel, body).await?;
        if self
            .embedder
            .snapshot()
            .is_some_and(|s| s.state == EmbedderState::Ready)
        {
            for a in self.loaded_accounts() {
                *a.embedding_error.lock() = None;
                *a.embedding_retry_at_ms.lock() = 0;
                self.pump_embeddings(a);
            }
        }
        self.status(owner).await
    }

    /// Shared by MCP and the authenticated web history reader. Keep structured
    /// errors until the transport boundary so the web can apply hosted redaction.
    pub async fn call(
        self: &Arc<Self>,
        owner: &Owner,
        tool: &str,
        args: Value,
    ) -> ServerResult<Value> {
        if self.cancel.is_cancelled() {
            return Err(ServerError::service_unavailable("Outpost history is restarting. Retry shortly."));
        }
        if self.deployment.account(&owner.user_id).is_none() {
            return Err(ServerError::unauthorized("This Outpost account is no longer available."));
        }
        let obj = args.as_object().cloned().unwrap_or_default();
        if tool == "search_history" {
            self.watch(owner);
        }
        let acct = self.account(owner).await?;
        let machines = self.load_machines(&acct).await?;

        let selected: Vec<HistoryMachine> = if let Some(wanted) =
            obj.get("machine").and_then(Value::as_str)
        {
            let exact: Vec<_> = machines.iter().filter(|m| m.id == wanted).cloned().collect();
            let matches = if !exact.is_empty() {
                exact
            } else {
                machines
                    .iter()
                    .filter(|m| m.name == wanted)
                    .cloned()
                    .collect()
            };
            if matches.len() != 1 {
                return Err(ServerError::bad_request(if matches.len() > 1 {
                    "Several machines have that name. Use a machine ID."
                } else {
                    "That machine is not configured for this account."
                }));
            }
            matches
        } else {
            machines
        };
        let ids: Vec<String> = selected.iter().map(|m| m.id.clone()).collect();

        match tool {
            "refresh_index" => {
                let sem = Arc::new(Semaphore::new(3));
                let mut handles = Vec::new();
                for m in selected.clone() {
                    let permit = sem.clone().acquire_owned().await.ok();
                    let this = self.clone();
                    let acct_c = acct.clone();
                    handles.push(tokio::spawn(async move {
                        let _p = permit;
                        this.refresh_machine(&acct_c, &m, SyncMode::Full).await;
                    }));
                }
                for h in handles {
                    let _ = h.await;
                }
                let embed_limit = obj
                    .get("embedLimit")
                    .and_then(Value::as_u64)
                    .unwrap_or(0)
                    .min(100) as usize;
                let embedded = if embed_limit > 0 {
                    acct.store
                        .embed_pending(&self.embedder, ids.clone(), embed_limit)
                        .await?
                } else {
                    0
                };
                let coverage = acct.store.coverage(ids).await?;
                Ok(json!({
                    "embedded": embedded,
                    "coverage": coverage,
                    "machines": self.machine_status(&acct, &selected),
                    "note": "Native source conversations are read-only. Further refreshes continue catalog pages and pending files.",
                }))
            }
            "search_history" => {
                let mut input: HistorySearchInput = serde_json::from_value(Value::Object(obj))
                    .map_err(|e| ServerError::bad_request(format!("Invalid history tool arguments: {e}")))?;
                if input.machine.is_some() && !selected.is_empty() {
                    input.machine = Some(selected[0].id.clone());
                }
                let mut res = acct.store.search(&self.embedder, input, ids).await?;
                let status = self.machine_status(&acct, &selected);
                let sem_status = res["semanticStatus"].as_str().unwrap_or("");
                let pending_chunks = res["coverage"]["pendingChunks"].as_u64().unwrap_or(0);
                let partial = status.iter().any(|m| {
                    m["indexing"] == true
                        || !m["error"].is_null()
                        || m["warnings"].as_array().is_some_and(|w| !w.is_empty())
                }) || res["coverage"]["truncatedMessages"].as_u64().unwrap_or(0) > 0
                    || sem_status == "unavailable"
                    || (matches!(sem_status, "used" | "pending") && pending_chunks > 0);
                if let Some(map) = res.as_object_mut() {
                    map.insert("machines".into(), Value::Array(status));
                    map.insert("partial".into(), Value::Bool(partial));
                    if let Some(err) = self.current_embedding_error(&acct) {
                        map.insert("embeddingError".into(), Value::String(err));
                    }
                }
                Ok(res)
            }
            "read_context" => {
                let cursor = obj.get("cursor").and_then(Value::as_str).map(ToOwned::to_owned);
                let session_id = obj
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                if cursor.is_none() && session_id.is_none() {
                    return Err(ServerError::bad_request("Supply a search cursor or sessionId."));
                }
                let direction = obj
                    .get("direction")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let limit = obj.get("limit").and_then(Value::as_u64).map(|v| v as usize);
                let max_chars = obj
                    .get("maxChars")
                    .and_then(Value::as_u64)
                    .map(|v| v as usize);
                acct.store
                    .read_context(cursor, session_id, direction, limit, max_chars, ids)
                    .await
            }
            "read_message" => {
                let cursor = obj
                    .get("cursor")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ServerError::bad_request("Supply a history cursor."))?
                    .to_owned();
                let offset = obj.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
                let limit = obj
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(8000)
                    .clamp(1, 20_000) as usize;
                let outcome = acct.store.read_message(cursor, offset, limit, ids).await?;
                let Some(native) = outcome.native else {
                    return Ok(outcome.page);
                };
                let ctx = resolve_target(
                    &self.deployment,
                    &self.machines,
                    self.multiplex_dir.clone(),
                    owner,
                    &native.machine_id,
                )
                .await?;
                let native_page = self.reader.message(ctx, native).await?;
                let mut merged = outcome.page;
                if let Some(map) = merged.as_object_mut() {
                    map.insert("text".into(), Value::String(native_page.text));
                    map.insert("totalChars".into(), json!(native_page.total_chars));
                    map.insert("nextOffset".into(), json!(native_page.next_offset));
                }
                Ok(merged)
            }
            "get_session" => {
                let session_id = obj
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ServerError::bad_request("Supply a sessionId."))?
                    .to_owned();
                acct.store
                    .get_session(session_id, ids)
                    .await
            }
            _ => Err(ServerError::bad_request(format!("Unknown Outpost history tool: {tool}"))),
        }
    }
}

fn target_host_label(target: &Target) -> String {
    match target {
        Target::Ssh { host, .. } => host.clone(),
        Target::Local { .. } => "localhost".into(),
        Target::Wsl { distro, user, .. } => match user.as_deref() {
            Some(u) if !u.is_empty() => format!("wsl:{u}@{distro}"),
            _ => format!("wsl:{distro}"),
        },
        Target::Outbound { name, .. } => name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::embeddings::{Embedder, EMBEDDING_DIM};
    use outpost_protocol::harness::HarnessId;
    use outpost_protocol::history::HistoryCheckpoint;
    use std::sync::atomic::AtomicUsize;

    struct DummyEmbedder;
    impl Embedder for DummyEmbedder {
        fn embed_batch(
            &self,
            _kind: EmbedKind,
            _priority: EmbedPriority,
            texts: Vec<String>,
        ) -> BoxFuture<'static, ServerResult<Vec<[f32; EMBEDDING_DIM]>>> {
            Box::pin(async move { Ok(texts.into_iter().map(|_| [0.0; EMBEDDING_DIM]).collect()) })
        }
        fn close(&self) {}
    }

    struct PagedMockReader {
        /// Map target_id -> total pages returned before `next: None`.
        pages_by_target: HashMap<String, usize>,
        /// Optional pending source returned on the last page that stalls with `pending: true`
        /// and unchanged offset (simulating a trailing line without `\n`).
        stalled_source_target: Option<String>,
        catalog_calls: Arc<Mutex<HashMap<String, usize>>>,
        read_calls: Arc<AtomicUsize>,
    }

    impl HistoryReader for PagedMockReader {
        fn catalog(
            &self,
            ctx: TargetContext,
            after: Option<String>,
        ) -> BoxFuture<'static, ServerResult<HistoryCatalog>> {
            let tid = ctx.target.id().to_owned();
            let total = *self.pages_by_target.get(&tid).unwrap_or(&1);
            let stalled = self.stalled_source_target.as_deref() == Some(tid.as_str());
            let calls = self.catalog_calls.clone();
            Box::pin(async move {
                *calls.lock().entry(tid.clone()).or_insert(0) += 1;
                let page_idx = after
                    .as_deref()
                    .and_then(|s| s.strip_prefix("page-"))
                    .and_then(|n| n.parse::<usize>().ok())
                    .unwrap_or(0)
                    + 1;
                let next = if page_idx < total {
                    Some(format!("page-{page_idx}"))
                } else {
                    None
                };
                let sources = if stalled && next.is_none() {
                    vec![HistorySource {
                        id: "stalled-src".into(),
                        tool: HarnessId::Codex,
                        native_id: "019d0000-0000-7000-8000-000000000001".into(),
                        home: "/tmp/.codex".into(),
                        path: "/tmp/.codex/sessions/stalled.jsonl".into(),
                        title: "stalled".into(),
                        cwd: "/tmp".into(),
                        forked_from: None,
                        managed_session_id: None,
                        size: 50,
                        modified: "100".into(),
                    }]
                } else {
                    Vec::new()
                };
                Ok(HistoryCatalog { sources, next, warnings: Vec::new() })
            })
        }

        fn read(
            &self,
            _ctx: TargetContext,
            sources: Vec<Value>,
        ) -> BoxFuture<'static, ServerResult<HistoryBatch>> {
            let reads = self.read_calls.clone();
            Box::pin(async move {
                reads.fetch_add(1, Ordering::SeqCst);
                let mut files = Vec::new();
                for item in sources {
                    let src: HistorySource =
                        serde_json::from_value(item.get("source").cloned().unwrap()).unwrap();
                    files.push(HistoryBatchFile {
                        source: src,
                        checkpoint: HistoryCheckpoint {
                            offset: 20,
                            size: 50,
                            source_size: 50,
                            modified: "100".into(),
                            generation: "g1".into(),
                            prefix: "p".into(),
                            prefix_size: 20,
                            tail: "t".into(),
                            tail_size: 20,
                            identity: None,
                        },
                        reset: false,
                        messages: Vec::new(),
                        pending: true,
                    });
                }
                Ok(HistoryBatch { files, warnings: Vec::new() })
            })
        }

        fn message(
            &self,
            _ctx: TargetContext,
            _source: NativeMessageSource,
        ) -> BoxFuture<'static, ServerResult<HistoryMessagePage>> {
            Box::pin(async { Err(crate::error::ServerError::not_found("unused")) })
        }
    }

    #[tokio::test]
    async fn continuation_only_refreshes_unfinished_machines_and_drains_stalled_pending() {
        let dir = tempfile::tempdir().unwrap();
        let dep = Arc::new(
            Deployment::open_local(dir.path().to_path_buf(), None, false, None).unwrap(),
        );
        let owner = Owner::local();

        // Register two machines with coprime / out-of-phase page counts (6 pages vs 2 pages).
        let t_six = Target::Outbound {
            id: "m-six".into(),
            name: "Main 114".into(),
            created_at: now_iso(),
            environment: None,
        };
        let t_two = Target::Outbound {
            id: "m-two".into(),
            name: "jxf".into(),
            created_at: now_iso(),
            environment: None,
        };
        dep.db.add_target(owner.user_id.clone(), t_six).await.unwrap();
        dep.db.add_target(owner.user_id.clone(), t_two).await.unwrap();

        let catalog_calls = Arc::new(Mutex::new(HashMap::new()));
        let read_calls = Arc::new(AtomicUsize::new(0));
        let mut pages = HashMap::new();
        pages.insert("m-six".to_owned(), 6);
        pages.insert("m-two".to_owned(), 2);

        let reader = Arc::new(PagedMockReader {
            pages_by_target: pages,
            stalled_source_target: Some("m-two".to_owned()),
            catalog_calls: catalog_calls.clone(),
            read_calls: read_calls.clone(),
        });

        let machines = Arc::new(Machines::new("test-secret", None));
        let hub = HistoryHub::new(
            dep,
            machines,
            None,
            HistoryHubOptions {
                background: true,
                embedder: Some(Arc::new(DummyEmbedder)),
                reader: Some(reader),
            },
        );

        // Pre-seed m-two out of phase (`after = Some("page-1")`) to simulate a machine that
        // reconnected mid-cycle (the exact phase-lock condition that previously looped forever).
        let acct = hub.account(&owner).await.unwrap();
        acct.states.lock().insert(
            "m-two".to_owned(),
            MachineSyncState { after: Some("page-1".into()), ..Default::default() },
        );

        hub.spawn_sync(acct.clone(), SyncMode::Full);

        // Wait up to 3s for all continuations to settle.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let settled = !acct.syncing.load(Ordering::SeqCst)
                && !acct.continuation_scheduled.load(Ordering::SeqCst)
                && acct
                    .states
                    .lock()
                    .values()
                    .all(|s| s.after.is_none() && s.pending.is_empty());
            if settled {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "HistoryHub failed to settle (infinite continuation loop?)"
            );
        }

        // Wait an extra 350ms to be certain no spurious continuations fire after settling.
        tokio::time::sleep(Duration::from_millis(350)).await;
        let counts = catalog_calls.lock().clone();
        assert_eq!(counts.get("m-six").copied(), Some(6), "m-six must scan exactly 6 pages");
        // m-two started at page-1 so it only needed 1 call (page 2 -> None) and must NOT restart
        // while m-six continues pages 2..6!
        assert_eq!(
            counts.get("m-two").copied(),
            Some(1),
            "m-two must NOT restart from page 1 while m-six finishes its pages"
        );

        // Both reads after the last catalog page should share one discovery pass.
        assert_eq!(read_calls.load(Ordering::SeqCst), 2);
        // The next regular sweep should check the stalled file once.
        hub.spawn_sync(acct.clone(), SyncMode::Full);
        let deadline2 = tokio::time::Instant::now() + Duration::from_secs(3);
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let settled = !acct.syncing.load(Ordering::SeqCst)
                && !acct.continuation_scheduled.load(Ordering::SeqCst)
                && acct
                    .states
                    .lock()
                    .values()
                    .all(|s| s.after.is_none() && s.pending.is_empty());
            if settled {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline2,
                "Stalled pending file caused infinite continuation loop"
            );
        }
        assert_eq!(read_calls.load(Ordering::SeqCst), 3);
        assert_eq!(catalog_calls.lock()["m-two"], 3);
        hub.close();
    }
}
