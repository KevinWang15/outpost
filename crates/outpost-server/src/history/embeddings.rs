//! Batched local multilingual embeddings (`Xenova/multilingual-e5-small`, 384-dim cosine)
//! with interactive query preemption:
//! - Linux x64/arm64, macOS arm64, Windows x64/arm64: static `ort 2.0.0-rc.15` (int8 q8 ONNX).
//! - Intel macOS (`x86_64-apple-darwin`): pure-Rust `candle 0.11.1` (`accelerate` BLAS).

use crate::db::ensure_private_dir;
use crate::error::{ServerError, ServerResult};
use axum::body::Body;
use futures_util::future::BoxFuture;
use futures_util::StreamExt;
use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokenizers::{Encoding, Tokenizer, TruncationParams};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

pub const EMBEDDING_DIM: usize = 384;
pub const MODEL_REPO: &str = "Xenova/multilingual-e5-small";
pub const MODEL_REV: &str = "761b726dd34fb83930e26aab4e9ac3899aa1fa78";
pub const EMBEDDING_IDENTITY: &str =
    "Xenova/multilingual-e5-small@761b726dd34fb83930e26aab4e9ac3899aa1fa78:q8";
pub const DEFAULT_EMBED_BATCH_SIZE: usize = 32;
const PAD_TOKEN_ID: i64 = 1;
/// Maximum passages in a single transformer forward pass.
const MAX_INFER_BATCH: usize = 8;
/// Upper bound on `batch * seq_len * seq_len` per forward pass (`4 * 512^2 = 1_048_576`).
/// Caps multi-head self-attention intermediates at ~50 MiB instead of >400 MiB (at 32 x 512).
const MAX_ATTENTION_CELLS: usize = 4 * 512 * 512;
pub const HUGGINGFACE_ENDPOINT: &str = "https://huggingface.co";
pub const HF_MIRROR_ENDPOINT: &str = "https://hf-mirror.com";
pub const EMBEDDING_CONFIG_SETTING_KEY: &str = "history_embedding_config";
const DOWNLOAD_RESTARTED_MSG: &str = "Model download restarted with updated settings.";

pub fn is_download_restarted(err: &ServerError) -> bool {
    err.message == DOWNLOAD_RESTARTED_MSG
}

#[derive(Debug, Clone, Copy)]
pub struct ModelFileSpec {
    pub rel: &'static str,
    pub hf_path: &'static str,
    pub sha256: Option<&'static str>,
    pub expected_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EmbeddingSourceMode {
    #[default]
    Auto,
    Huggingface,
    HfMirror,
    Custom,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingDownloadConfig {
    #[serde(default)]
    pub source: EmbeddingSourceMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_endpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EmbedderState {
    Idle,
    Downloading,
    Ready,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelFileStatus {
    pub rel: String,
    pub present: bool,
    pub size: Option<u64>,
    pub expected_bytes: u64,
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbedderSnapshot {
    pub state: EmbedderState,
    pub model_dir: String,
    pub model_repo: String,
    pub model_rev: String,
    pub active_source: Option<String>,
    pub current_file: Option<String>,
    pub bytes_downloaded: u64,
    pub bytes_total: Option<u64>,
    pub error: Option<String>,
    pub tried_sources: Vec<String>,
    pub files: Vec<ModelFileStatus>,
    pub config: EmbeddingDownloadConfig,
    pub env_endpoint: Option<String>,
}

pub fn normalize_http_endpoint(raw: &str, label: &str) -> ServerResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ServerError::bad_request(format!("{label} is required.")));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ServerError::bad_request(format!(
            "{label} must not contain whitespace or control characters."
        )));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| ServerError::bad_request(format!("{label} must be a valid URL.")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ServerError::bad_request(format!(
            "{label} must start with http:// or https://."
        )));
    }
    if parsed.host_str().is_none() {
        return Err(ServerError::bad_request(format!(
            "{label} must include a hostname."
        )));
    }
    Ok(trimmed.trim_end_matches('/').to_owned())
}

pub fn normalize_http_proxy(raw: &str) -> ServerResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ServerError::bad_request("Proxy URL must not be empty."));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(ServerError::bad_request(
            "Proxy URL must not contain whitespace or control characters.",
        ));
    }
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| ServerError::bad_request("Proxy URL must be a valid URL."))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ServerError::bad_request(
            "Proxy URL must start with http:// or https://.",
        ));
    }
    if parsed.host_str().is_none() {
        return Err(ServerError::bad_request(
            "Proxy URL must include a hostname.",
        ));
    }
    Ok(trimmed.to_owned())
}

pub fn read_env_hf_endpoint() -> Option<String> {
    std::env::var("HF_ENDPOINT")
        .ok()
        .and_then(|v| normalize_http_endpoint(&v, "HF_ENDPOINT").ok())
}

pub fn candidate_endpoints(
    config: &EmbeddingDownloadConfig,
    env_endpoint: Option<&str>,
) -> Vec<String> {
    match config.source {
        EmbeddingSourceMode::Auto => {
            if let Some(ep) = env_endpoint.filter(|s| !s.is_empty()) {
                if ep == HUGGINGFACE_ENDPOINT {
                    vec![HUGGINGFACE_ENDPOINT.to_owned(), HF_MIRROR_ENDPOINT.to_owned()]
                } else {
                    vec![ep.to_owned()]
                }
            } else {
                vec![HUGGINGFACE_ENDPOINT.to_owned(), HF_MIRROR_ENDPOINT.to_owned()]
            }
        }
        EmbeddingSourceMode::Huggingface => vec![HUGGINGFACE_ENDPOINT.to_owned()],
        EmbeddingSourceMode::HfMirror => vec![HF_MIRROR_ENDPOINT.to_owned()],
        EmbeddingSourceMode::Custom => config
            .custom_endpoint
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|s| vec![s.trim_end_matches('/').to_owned()])
            .unwrap_or_else(|| vec![HUGGINGFACE_ENDPOINT.to_owned()]),
    }
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedKind {
    Query,
    Passage,
}

impl EmbedKind {
    pub fn prefix(self) -> &'static str {
        match self {
            Self::Query => "query: ",
            Self::Passage => "passage: ",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbedPriority {
    /// Interactive `search_history` queries: ALWAYS preempt background backfill batches.
    High,
    /// Background history indexing batches.
    Background,
}

pub struct Passage {
    pub text: String,
    /// The old index already has the vector for the first 512 tokens.
    pub reuse_first: bool,
}

pub struct EmbeddedWindow {
    pub offset: usize,
    pub vector: [f32; EMBEDDING_DIM],
}

pub trait Embedder: Send + Sync {
    fn embed_batch(
        &self,
        kind: EmbedKind,
        priority: EmbedPriority,
        texts: Vec<String>,
    ) -> BoxFuture<'static, ServerResult<Vec<[f32; EMBEDDING_DIM]>>>;

    /// One list per source passage. Embedders without an input limit have one window.
    fn embed_passages(
        &self,
        passages: Vec<Passage>,
    ) -> BoxFuture<'static, ServerResult<Vec<Vec<EmbeddedWindow>>>> {
        let texts = passages.into_iter().map(|p| p.text).collect();
        let batch = self.embed_batch(EmbedKind::Passage, EmbedPriority::Background, texts);
        Box::pin(async move {
            Ok(batch.await?.into_iter().map(|vector| vec![EmbeddedWindow { offset: 0, vector }]).collect())
        })
    }

    fn close(&self) {}

    fn snapshot(&self) -> Option<EmbedderSnapshot> {
        None
    }

    fn update_config(&self, _config: EmbeddingDownloadConfig) -> ServerResult<()> {
        Ok(())
    }

    fn install_model_file(
        &self,
        _rel: String,
        _body: Body,
    ) -> BoxFuture<'static, ServerResult<()>> {
        Box::pin(async {
            Err(ServerError::bad_request(
                "Model upload is not supported by this embedder.",
            ))
        })
    }
}

enum EmbedInput {
    Single(EmbedKind, Vec<String>),
    Index(Vec<Passage>),
}

struct EmbedJob {
    input: EmbedInput,
    reply: oneshot::Sender<ServerResult<Vec<Vec<EmbeddedWindow>>>>,
}

struct QueueInner {
    high: VecDeque<EmbedJob>,
    background: VecDeque<EmbedJob>,
    closed: bool,
}

struct EmbedderShared {
    model_dir: PathBuf,
    config: EmbeddingDownloadConfig,
    env_endpoint: Option<String>,
    state: EmbedderState,
    active_source: Option<String>,
    current_file: Option<String>,
    bytes_downloaded: u64,
    bytes_total: Option<u64>,
    error: Option<String>,
    tried_sources: Vec<String>,
    active_download_cancel: Option<CancellationToken>,
}

impl EmbedderShared {
    fn file_statuses(&self) -> Vec<ModelFileStatus> {
        required_model_file_specs()
            .iter()
            .map(|spec| {
                let path = self.model_dir.join(spec.rel);
                let meta = std::fs::metadata(&path).ok().filter(|m| m.is_file());
                ModelFileStatus {
                    rel: spec.rel.to_owned(),
                    present: meta.is_some(),
                    size: meta.map(|m| m.len()),
                    expected_bytes: spec.expected_bytes,
                    sha256: spec.sha256.map(str::to_owned),
                }
            })
            .collect()
    }

    fn to_snapshot(&self) -> EmbedderSnapshot {
        EmbedderSnapshot {
            state: self.state,
            model_dir: self.model_dir.display().to_string(),
            model_repo: MODEL_REPO.to_owned(),
            model_rev: MODEL_REV.to_owned(),
            active_source: self.active_source.clone(),
            current_file: self.current_file.clone(),
            bytes_downloaded: self.bytes_downloaded,
            bytes_total: self.bytes_total,
            error: self.error.clone(),
            tried_sources: self.tried_sources.clone(),
            files: self.file_statuses(),
            config: self.config.clone(),
            env_endpoint: self.env_endpoint.clone(),
        }
    }
}

/// Priority-preempted dedicated OS worker embedding engine.
/// Interactive queries (`EmbedPriority::High`) jump immediately ahead of background indexing batches.
pub struct PriorityEmbedder {
    queue: Arc<(Mutex<QueueInner>, Condvar)>,
    shared: Arc<Mutex<EmbedderShared>>,
}

impl PriorityEmbedder {
    pub fn new(data_dir: PathBuf, model_dir_override: Option<PathBuf>) -> Arc<Self> {
        Self::with_config(data_dir, model_dir_override, EmbeddingDownloadConfig::default())
    }

    pub fn with_config(
        data_dir: PathBuf,
        model_dir_override: Option<PathBuf>,
        config: EmbeddingDownloadConfig,
    ) -> Arc<Self> {
        let queue = Arc::new((
            Mutex::new(QueueInner {
                high: VecDeque::new(),
                background: VecDeque::new(),
                closed: false,
            }),
            Condvar::new(),
        ));
        let worker_queue = queue.clone();
        let model_dir = model_dir_override.unwrap_or_else(|| {
            if let Ok(env_dir) = std::env::var("OUTPOST_HISTORY_MODEL_DIR")
                && !env_dir.trim().is_empty()
            {
                return PathBuf::from(env_dir.trim());
            }
            data_dir
                .join("history-models")
                .join("Xenova")
                .join("multilingual-e5-small")
                .join(MODEL_REV)
        });
        let initial_state = if required_model_file_specs()
            .iter()
            .all(|s| model_dir.join(s.rel).is_file())
        {
            EmbedderState::Ready
        } else {
            EmbedderState::Idle
        };
        let shared = Arc::new(Mutex::new(EmbedderShared {
            model_dir: model_dir.clone(),
            config,
            env_endpoint: read_env_hf_endpoint(),
            state: initial_state,
            active_source: None,
            current_file: None,
            bytes_downloaded: 0,
            bytes_total: None,
            error: None,
            tried_sources: Vec::new(),
            active_download_cancel: None,
        }));
        let worker_shared = shared.clone();

        let _ = std::thread::Builder::new()
            .name("outpost-embed-worker".into())
            .spawn(move || run_worker(worker_queue, model_dir, worker_shared));

        Arc::new(Self { queue, shared })
    }

    fn submit(
        &self,
        priority: EmbedPriority,
        input: EmbedInput,
    ) -> BoxFuture<'static, ServerResult<Vec<Vec<EmbeddedWindow>>>> {
        let (tx, rx) = oneshot::channel();
        {
            let (lock, cv) = &*self.queue;
            let mut g = lock.lock();
            if g.closed {
                return Box::pin(async {
                    Err(ServerError::service_unavailable(
                        "Embedding worker is shutting down.",
                    ))
                });
            }
            let job = EmbedJob { input, reply: tx };
            match priority {
                EmbedPriority::High => g.high.push_back(job),
                EmbedPriority::Background => g.background.push_back(job),
            }
            cv.notify_one();
        }
        Box::pin(async move {
            rx.await.map_err(|_| {
                ServerError::service_unavailable("Embedding worker exited unexpectedly.")
            })?
        })
    }
}

impl Embedder for PriorityEmbedder {
    fn embed_batch(
        &self,
        kind: EmbedKind,
        priority: EmbedPriority,
        texts: Vec<String>,
    ) -> BoxFuture<'static, ServerResult<Vec<[f32; EMBEDDING_DIM]>>> {
        if texts.is_empty() {
            return Box::pin(async { Ok(Vec::new()) });
        }
        let job = self.submit(priority, EmbedInput::Single(kind, texts));
        Box::pin(async move {
            Ok(job.await?.into_iter().flatten().map(|w| w.vector).collect())
        })
    }

    fn embed_passages(
        &self,
        passages: Vec<Passage>,
    ) -> BoxFuture<'static, ServerResult<Vec<Vec<EmbeddedWindow>>>> {
        self.submit(EmbedPriority::Background, EmbedInput::Index(passages))
    }

    fn close(&self) {
        if let Some(tok) = self.shared.lock().active_download_cancel.take() {
            tok.cancel();
        }
        let (lock, cv) = &*self.queue;
        let mut g = lock.lock();
        g.closed = true;
        while let Some(job) = g.high.pop_front() {
            let _ = job.reply.send(Err(ServerError::service_unavailable(
                "Embedding worker closed.",
            )));
        }
        while let Some(job) = g.background.pop_front() {
            let _ = job.reply.send(Err(ServerError::service_unavailable(
                "Embedding worker closed.",
            )));
        }
        cv.notify_all();
    }

    fn snapshot(&self) -> Option<EmbedderSnapshot> {
        Some(self.shared.lock().to_snapshot())
    }

    fn update_config(&self, config: EmbeddingDownloadConfig) -> ServerResult<()> {
        let mut sh = self.shared.lock();
        sh.config = config;
        if let Some(tok) = sh.active_download_cancel.take() {
            tok.cancel();
        }
        if sh.state == EmbedderState::Error {
            sh.error = None;
        }
        Ok(())
    }

    fn install_model_file(
        &self,
        rel: String,
        body: Body,
    ) -> BoxFuture<'static, ServerResult<()>> {
        let shared = self.shared.clone();
        Box::pin(async move {
            let spec = required_model_file_specs()
                .iter()
                .find(|s| s.rel == rel)
                .copied()
                .ok_or_else(|| {
                    ServerError::bad_request(format!("Unknown model file: {rel}"))
                })?;
            let model_dir = shared.lock().model_dir.clone();
            ensure_private_dir(&model_dir)?;
            let dest = model_dir.join(spec.rel);
            if let Some(parent) = dest.parent() {
                ensure_private_dir(parent)?;
            }
            let max_bytes = spec
                .expected_bytes
                .saturating_mul(2)
                .max(16 * 1024 * 1024);
            let tmp = dest.with_extension(format!("upload.{}", uuid::Uuid::new_v4()));
            let mut file = tokio::fs::File::create(&tmp).await?;
            let mut hasher = Sha256::new();
            let mut total: u64 = 0;
            let mut stream = body.into_data_stream();

            let write_res: ServerResult<()> = async {
                while let Some(next) = stream.next().await {
                    let chunk = next.map_err(|e| {
                        ServerError::bad_request(format!("Failed reading upload body: {e}"))
                    })?;
                    total = total.saturating_add(chunk.len() as u64);
                    if total > max_bytes {
                        return Err(ServerError::payload_too_large(format!(
                            "Uploaded file exceeds maximum allowed size for {}.",
                            spec.rel
                        )));
                    }
                    hasher.update(&chunk);
                    tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await?;
                }
                if total == 0 {
                    return Err(ServerError::bad_request("Uploaded file is empty."));
                }
                tokio::io::AsyncWriteExt::flush(&mut file).await?;
                Ok(())
            }
            .await;

            drop(file);
            if let Err(err) = write_res {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(err);
            }

            if let Some(expected) = spec.sha256 {
                let got = hex_lower(&hasher.finalize());
                if got != expected {
                    let _ = tokio::fs::remove_file(&tmp).await;
                    return Err(ServerError::bad_request(format!(
                        "Checksum mismatch for {}: expected {expected}, got {got}. Make sure you selected the exact file from {MODEL_REPO} ({MODEL_REV}).",
                        spec.rel
                    )));
                }
            }

            tokio::fs::rename(&tmp, &dest).await?;

            let all_present = required_model_file_specs()
                .iter()
                .all(|s| model_dir.join(s.rel).is_file());
            let mut sh = shared.lock();
            if all_present {
                if let Some(tok) = sh.active_download_cancel.take() {
                    tok.cancel();
                }
                sh.state = EmbedderState::Ready;
                sh.error = None;
                sh.current_file = None;
                sh.bytes_downloaded = 0;
                sh.bytes_total = None;
            }
            Ok(())
        })
    }
}

fn run_worker(
    queue: Arc<(Mutex<QueueInner>, Condvar)>,
    model_dir: PathBuf,
    shared: Arc<Mutex<EmbedderShared>>,
) {
    let mut engine: Option<LoadedEngine> = None;
    let (lock, cv) = &*queue;

    loop {
        let job = {
            let mut g = lock.lock();
            loop {
                if let Some(j) = g.high.pop_front() {
                    break j;
                }
                if let Some(j) = g.background.pop_front() {
                    break j;
                }
                if g.closed {
                    return;
                }
                cv.wait(&mut g);
            }
        };

        if engine.is_none() {
            let init_res = ensure_model_files_blocking(&model_dir, &shared).and_then(|()| {
                LoadedEngine::load(&model_dir).inspect_err(|_| {
                    // Self-heal if an on-disk file from an earlier run is corrupt/truncated.
                    prune_corrupt_model_files(&model_dir);
                })
            });
            match init_res {
                Ok(loaded) => {
                    engine = Some(loaded);
                    let mut sh = shared.lock();
                    sh.state = EmbedderState::Ready;
                    sh.error = None;
                    sh.current_file = None;
                    sh.bytes_downloaded = 0;
                    sh.bytes_total = None;
                    sh.active_download_cancel = None;
                }
                Err(err) => {
                    let restarted = err.message == DOWNLOAD_RESTARTED_MSG;
                    {
                        let mut sh = shared.lock();
                        sh.current_file = None;
                        sh.active_download_cancel = None;
                        if restarted {
                            if sh.state == EmbedderState::Downloading {
                                sh.state = EmbedderState::Idle;
                            }
                        } else if sh.state != EmbedderState::Ready {
                            sh.state = EmbedderState::Error;
                            sh.error = Some(err.message.clone());
                        }
                    }
                    let _ = job.reply.send(Err(err));
                    continue;
                }
            }
        }

        let Some(eng) = engine.as_mut() else {
            let _ = job.reply.send(Err(ServerError::internal(
                "Embedding engine failed to initialize.",
            )));
            continue;
        };

        let result = eng.embed(job.input);
        let _ = job.reply.send(result);
    }
}

fn load_tokenizer(model_dir: &Path) -> ServerResult<Tokenizer> {
    let mut tokenizer = Tokenizer::from_file(model_dir.join("tokenizer.json"))
        .map_err(|e| ServerError::internal(format!("Failed to load tokenizer: {e}")))?;
    tokenizer
        .with_truncation(Some(TruncationParams { max_length: 512, ..Default::default() }))
        .map_err(|e| ServerError::internal(format!("Failed to set truncation: {e}")))?;
    // Pad per length-sorted micro-batch inside the inference backend instead of padding
    // an entire 32-item batch to its single longest passage.
    tokenizer.with_padding(None);
    Ok(tokenizer)
}

impl LoadedEngine {
    fn embed(&mut self, input: EmbedInput) -> ServerResult<Vec<Vec<EmbeddedWindow>>> {
        let (kind, texts) = match &input {
            EmbedInput::Single(kind, texts) => (*kind, texts.iter().map(String::as_str).collect::<Vec<_>>()),
            EmbedInput::Index(passages) => {
                (EmbedKind::Passage, passages.iter().map(|p| p.text.as_str()).collect())
            }
        };
        let prefix = kind.prefix();
        let prefixed: Vec<_> = texts.iter().map(|text| format!("{prefix}{text}")).collect();
        let first = self
            .tokenizer
            .encode_batch(prefixed, true)
            .map_err(|e| ServerError::internal(format!("Tokenize failed: {e}")))?;
        let mut locations = Vec::new();
        let mut encodings = Vec::new();
        for (index, mut encoding) in first.into_iter().enumerate() {
            let mut rest = texts[index];
            let mut offset = 0;
            loop {
                // The tokenizer accounts for the E5 prefix and special tokens.
                // Restart about 10% before the cut, with a fresh passage prefix.
                let next = if matches!(input, EmbedInput::Index(_)) && !encoding.get_overflowing().is_empty()
                {
                    let step = encoding.len() - encoding.len().div_ceil(10);
                    let byte = encoding.get_offsets()[step].0.saturating_sub(prefix.len());
                    if byte == 0 || byte >= rest.len() || !rest.is_char_boundary(byte) {
                        return Err(ServerError::internal("Invalid tokenizer window boundary."));
                    }
                    Some(byte)
                } else {
                    None
                };
                let reuse = offset == 0 && matches!(&input, EmbedInput::Index(p) if p[index].reuse_first);
                if !reuse {
                    encoding.set_overflowing(Vec::new());
                    locations.push((index, offset));
                    encodings.push(encoding);
                }
                let Some(byte) = next else { break };
                offset += rest[..byte].chars().count();
                rest = &rest[byte..];
                encoding = self
                    .tokenizer
                    .encode(format!("{prefix}{rest}"), true)
                    .map_err(|e| ServerError::internal(format!("Tokenize failed: {e}")))?;
            }
        }
        let vectors = self.embed_encodings(&encodings)?;
        if vectors.len() != locations.len() {
            return Err(ServerError::internal("Incomplete history embedding batch."));
        }
        let mut result: Vec<Vec<EmbeddedWindow>> = (0..texts.len()).map(|_| Vec::new()).collect();
        for ((index, offset), vector) in locations.into_iter().zip(vectors) {
            result[index].push(EmbeddedWindow { offset, vector });
        }
        Ok(result)
    }
}

/// Group passage indices into length-sorted micro-batches whose `batch * seq_len^2`
/// attention cost stays within `MAX_ATTENTION_CELLS` and `MAX_INFER_BATCH`.
fn plan_micro_batches(lengths: &[usize]) -> Vec<Vec<usize>> {
    if lengths.is_empty() {
        return Vec::new();
    }
    let mut order: Vec<(usize, usize)> = lengths.iter().copied().enumerate().collect();
    order.sort_by_key(|&(idx, len)| (len, idx));

    let mut batches: Vec<Vec<usize>> = Vec::new();
    let mut current: Vec<usize> = Vec::new();

    for (idx, len) in order {
        let next_count = current.len() + 1;
        let next_cells = next_count
            .saturating_mul(len)
            .saturating_mul(len);
        if !current.is_empty()
            && (next_count > MAX_INFER_BATCH || next_cells > MAX_ATTENTION_CELLS)
        {
            batches.push(std::mem::take(&mut current));
        }
        current.push(idx);
    }
    if !current.is_empty() {
        batches.push(current);
    }
    batches
}

pub fn required_model_file_specs() -> &'static [ModelFileSpec] {
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    {
        &[
            ModelFileSpec {
                rel: "config.json",
                hf_path: "config.json",
                sha256: Some("cb99455288675345e1a4f411438d5d0adbba5fbd3a67ea4fb03c015433b996c1"),
                expected_bytes: 658,
            },
            ModelFileSpec {
                rel: "tokenizer.json",
                hf_path: "tokenizer.json",
                sha256: Some("0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39"),
                expected_bytes: 17_082_730,
            },
            ModelFileSpec {
                rel: "onnx/model_quantized.onnx",
                hf_path: "onnx/model_quantized.onnx",
                sha256: Some("f80102d3f2a1229f387d3c81909990d8945513e347b0eab049f7de3c6f98c193"),
                expected_bytes: 118_308_185,
            },
        ]
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        &[
            ModelFileSpec {
                rel: "config.json",
                hf_path: "config.json",
                sha256: Some("cb99455288675345e1a4f411438d5d0adbba5fbd3a67ea4fb03c015433b996c1"),
                expected_bytes: 658,
            },
            ModelFileSpec {
                rel: "tokenizer.json",
                hf_path: "tokenizer.json",
                sha256: Some("0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39"),
                expected_bytes: 17_082_730,
            },
            ModelFileSpec {
                rel: "model.safetensors",
                hf_path: "model.safetensors",
                sha256: None,
                expected_bytes: 470_000_000,
            },
        ]
    }
}

fn ensure_model_files_blocking(
    model_dir: &Path,
    shared: &Arc<Mutex<EmbedderShared>>,
) -> ServerResult<()> {
    let missing_initial: Vec<ModelFileSpec> = required_model_file_specs()
        .iter()
        .filter(|spec| !model_dir.join(spec.rel).is_file())
        .copied()
        .collect();
    if missing_initial.is_empty() {
        return Ok(());
    }

    ensure_private_dir(model_dir)?;
    let (config, env_endpoint, cancel) = {
        let mut sh = shared.lock();
        let tok = CancellationToken::new();
        sh.active_download_cancel = Some(tok.clone());
        sh.state = EmbedderState::Downloading;
        sh.error = None;
        sh.tried_sources.clear();
        (sh.config.clone(), sh.env_endpoint.clone(), tok)
    };

    let endpoints = candidate_endpoints(&config, env_endpoint.as_deref());
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| ServerError::internal(format!("Failed to build download runtime: {e}")))?;

    rt.block_on(async {
        let mut builder = reqwest::Client::builder()
            .user_agent("Outpost")
            .connect_timeout(Duration::from_secs(12))
            .read_timeout(Duration::from_secs(30));
        if let Some(ref proxy_url) = config.proxy_url {
            let proxy = reqwest::Proxy::all(proxy_url)
                .map_err(|e| ServerError::bad_request(format!("Invalid proxy URL: {e}")))?;
            builder = builder.proxy(proxy);
        }
        let client = builder
            .build()
            .map_err(|e| ServerError::internal(format!("HTTP client error: {e}")))?;

        let mut failures: Vec<(String, String)> = Vec::new();
        for endpoint in &endpoints {
            if cancel.is_cancelled() {
                return Err(ServerError::service_unavailable(DOWNLOAD_RESTARTED_MSG));
            }
            {
                let mut sh = shared.lock();
                sh.active_source = Some(endpoint.clone());
                if !sh.tried_sources.contains(endpoint) {
                    sh.tried_sources.push(endpoint.clone());
                }
            }
            match download_missing_from_endpoint(
                &client,
                model_dir,
                endpoint,
                shared,
                &cancel,
            )
            .await
            {
                Ok(()) => return Ok(()),
                Err(err) => {
                    if cancel.is_cancelled() {
                        return Err(ServerError::service_unavailable(DOWNLOAD_RESTARTED_MSG));
                    }
                    failures.push((endpoint.clone(), err.message));
                }
            }
        }

        let summary = if failures.len() == 1 {
            failures[0].1.clone()
        } else {
            failures
                .iter()
                .map(|(ep, msg)| format!("{ep}: {msg}"))
                .collect::<Vec<_>>()
                .join(" | ")
        };
        Err(ServerError::bad_gateway(summary))
    })
}

async fn download_missing_from_endpoint(
    client: &reqwest::Client,
    model_dir: &Path,
    endpoint: &str,
    shared: &Arc<Mutex<EmbedderShared>>,
    cancel: &CancellationToken,
) -> ServerResult<()> {
    let missing: Vec<ModelFileSpec> = required_model_file_specs()
        .iter()
        .filter(|spec| !model_dir.join(spec.rel).is_file())
        .copied()
        .collect();
    if missing.is_empty() {
        return Ok(());
    }

    for spec in missing {
        let dest = model_dir.join(spec.rel);
        if let Some(parent) = dest.parent() {
            ensure_private_dir(parent)?;
        }
        let url = format!("{endpoint}/{MODEL_REPO}/resolve/{MODEL_REV}/{}", spec.hf_path);
        {
            let mut sh = shared.lock();
            sh.current_file = Some(spec.rel.to_owned());
            sh.bytes_downloaded = 0;
            sh.bytes_total = Some(spec.expected_bytes);
        }

        let resp = tokio::select! {
            _ = cancel.cancelled() => {
                return Err(ServerError::service_unavailable("Download cancelled."));
            }
            res = client.get(&url).send() => {
                res.map_err(|e| ServerError::bad_gateway(format!("Download {} failed: {e}", spec.rel)))?
            }
        };
        if !resp.status().is_success() {
            return Err(ServerError::bad_gateway(format!(
                "Download {} returned HTTP {}",
                spec.rel,
                resp.status()
            )));
        }
        let content_len = resp.content_length().or(Some(spec.expected_bytes));
        {
            shared.lock().bytes_total = content_len;
        }

        let tmp = dest.with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
        let mut file = tokio::fs::File::create(&tmp).await?;
        let mut stream = resp.bytes_stream();
        let mut hasher = Sha256::new();
        let mut downloaded: u64 = 0;
        let mut last_report = Instant::now();

        let stream_res: ServerResult<()> = async {
            loop {
                let next = tokio::select! {
                    _ = cancel.cancelled() => {
                        return Err(ServerError::service_unavailable("Download cancelled."));
                    }
                    item = stream.next() => item,
                };
                let Some(item) = next else { break };
                let bytes = item.map_err(|e| {
                    ServerError::bad_gateway(format!("Read {} failed: {e}", spec.rel))
                })?;
                hasher.update(&bytes);
                downloaded = downloaded.saturating_add(bytes.len() as u64);
                tokio::io::AsyncWriteExt::write_all(&mut file, &bytes).await?;
                if last_report.elapsed() >= Duration::from_millis(120) {
                    shared.lock().bytes_downloaded = downloaded;
                    last_report = Instant::now();
                }
            }
            shared.lock().bytes_downloaded = downloaded;
            tokio::io::AsyncWriteExt::flush(&mut file).await?;
            Ok(())
        }
        .await;

        drop(file);
        if let Err(err) = stream_res {
            let _ = tokio::fs::remove_file(&tmp).await;
            return Err(err);
        }

        if let Some(expected) = spec.sha256 {
            let got = hex_lower(&hasher.finalize());
            if got != expected {
                let _ = tokio::fs::remove_file(&tmp).await;
                return Err(ServerError::bad_gateway(format!(
                    "Checksum mismatch for {} from {endpoint} (expected {expected}, got {got})",
                    spec.rel
                )));
            }
        }

        tokio::fs::rename(&tmp, &dest).await?;
    }
    Ok(())
}

fn prune_corrupt_model_files(model_dir: &Path) {
    use std::io::Read;
    for spec in required_model_file_specs() {
        let Some(expected) = spec.sha256 else { continue };
        let path = model_dir.join(spec.rel);
        let Ok(mut file) = std::fs::File::open(&path) else {
            continue;
        };
        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut ok = true;
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => hasher.update(&buf[..n]),
                Err(_) => {
                    ok = false;
                    break;
                }
            }
        }
        drop(file);
        if !ok || hex_lower(&hasher.finalize()) != expected {
            let _ = std::fs::remove_file(&path);
        }
    }
}

// ------------------------------------------------------------------------------------------------
// Backend A: Static ONNX Runtime (`ort 2.0.0-rc.15`, int8 q8) — Linux, Windows, Apple Silicon
// ------------------------------------------------------------------------------------------------

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
struct LoadedEngine {
    session: ort::session::Session,
    tokenizer: Tokenizer,
}

#[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
impl LoadedEngine {
    fn load(model_dir: &Path) -> ServerResult<Self> {
        use ort::session::builder::GraphOptimizationLevel;
        use ort::session::Session;

        let tokenizer = load_tokenizer(model_dir)?;
        // ORT permits one environment per process, even after a session
        // failed to load. Share it across retries and independent engines.
        static ENV: Mutex<Option<ort::environment::Environment>> = Mutex::new(None);
        let env = {
            let mut shared = ENV.lock();
            match &*shared {
                Some(env) => env.clone(),
                None => {
                    let env = ort::init()
                        .build()
                        .map_err(|e| ServerError::internal(format!("ONNX Runtime init failed: {e}")))?;
                    *shared = Some(env.clone());
                    env
                }
            }
        };
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(1, 4);
        // Disable ORT memory pattern & CPU BFC arena: dynamic `(batch, seq_len)` inputs cause
        // both to retain multi-gigabyte high-water-mark slabs for the lifetime of the process.
        let session = Session::builder(&env)
            .map_err(|e| ServerError::internal(format!("ORT builder error: {e}")))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| ServerError::internal(format!("ORT opt level error: {e}")))?
            .with_memory_pattern(false)
            .map_err(|e| ServerError::internal(format!("ORT memory pattern error: {e}")))?
            .with_execution_providers([
                ort::ep::CPU::default().with_arena_allocator(false).build(),
            ])
            .map_err(|e| ServerError::internal(format!("ORT CPU EP error: {e}")))?
            .with_intra_op_spinning(false)
            .map_err(|e| ServerError::internal(format!("ORT spinning error: {e}")))?
            .with_intra_threads(threads)
            .map_err(|e| ServerError::internal(format!("ORT intra threads error: {e}")))?
            .with_inter_threads(1)
            .map_err(|e| ServerError::internal(format!("ORT inter threads error: {e}")))?
            .commit_from_file(model_dir.join("onnx/model_quantized.onnx"))
            .map_err(|e| ServerError::internal(format!("ORT model load failed: {e}")))?;
        Ok(Self { session, tokenizer })
    }

    fn embed_encodings(&mut self, inputs: &[Encoding]) -> ServerResult<Vec<[f32; EMBEDDING_DIM]>> {
        use ort::value::Tensor;

        let mut all_out = Vec::with_capacity(inputs.len());
        for encodings in inputs.chunks(DEFAULT_EMBED_BATCH_SIZE) {
            let lengths: Vec<usize> = encodings.iter().map(|e| e.get_ids().len()).collect();
            let mut chunk_out = vec![[0.0f32; EMBEDDING_DIM]; encodings.len()];

            for indices in plan_micro_batches(&lengths) {
                let batch = indices.len();
                let seq_len = indices.iter().map(|&i| lengths[i]).max().unwrap_or(0);
                if seq_len == 0 {
                    continue;
                }

                let mut input_ids = vec![PAD_TOKEN_ID; batch * seq_len];
                let mut attention_mask = vec![0i64; batch * seq_len];
                let mut token_type_ids = vec![0i64; batch * seq_len];

                for (b, &orig_idx) in indices.iter().enumerate() {
                    let enc = &encodings[orig_idx];
                    let base = b * seq_len;
                    for (t, &id) in enc.get_ids().iter().enumerate() {
                        input_ids[base + t] = id as i64;
                    }
                    for (t, &m) in enc.get_attention_mask().iter().enumerate() {
                        attention_mask[base + t] = m as i64;
                    }
                    for (t, &tt) in enc.get_type_ids().iter().enumerate() {
                        token_type_ids[base + t] = tt as i64;
                    }
                }

                let ids_tensor = Tensor::from_array(([batch, seq_len], input_ids))
                    .map_err(|e| ServerError::internal(format!("ORT tensor error: {e}")))?;
                let mask_tensor = Tensor::from_array(([batch, seq_len], attention_mask.clone()))
                    .map_err(|e| ServerError::internal(format!("ORT tensor error: {e}")))?;
                let types_tensor = Tensor::from_array(([batch, seq_len], token_type_ids))
                    .map_err(|e| ServerError::internal(format!("ORT tensor error: {e}")))?;

                let outputs = self
                    .session
                    .run(ort::inputs![
                        "input_ids" => ids_tensor,
                        "attention_mask" => mask_tensor,
                        "token_type_ids" => types_tensor,
                    ])
                    .map_err(|e| ServerError::internal(format!("ORT inference failed: {e}")))?;

                let (shape, data) = outputs[0]
                    .try_extract_tensor::<f32>()
                    .map_err(|e| ServerError::internal(format!("ORT extract failed: {e}")))?;
                if shape.len() != 3 || shape[2] as usize != EMBEDDING_DIM {
                    return Err(ServerError::internal(format!(
                        "Unexpected embedding shape: {shape:?}"
                    )));
                }

                for (b, &orig_idx) in indices.iter().enumerate() {
                    let mut pooled = [0.0f32; EMBEDDING_DIM];
                    let mut count = 0.0f32;
                    for t in 0..seq_len {
                        let m = attention_mask[b * seq_len + t] as f32;
                        if m > 0.0 {
                            count += m;
                            let off = (b * seq_len + t) * EMBEDDING_DIM;
                            for (d, slot) in pooled.iter_mut().enumerate() {
                                *slot += data[off + d] * m;
                            }
                        }
                    }
                    if count > 0.0 {
                        for v in &mut pooled {
                            *v /= count;
                        }
                    }
                    let norm: f32 = pooled.iter().map(|v| v * v).sum::<f32>().sqrt();
                    if norm > 0.0 {
                        for v in &mut pooled {
                            *v /= norm;
                        }
                    }
                    chunk_out[orig_idx] = pooled;
                }
            }
            all_out.extend(chunk_out);
        }
        Ok(all_out)
    }
}

// ------------------------------------------------------------------------------------------------
// Backend B: Pure-Rust Candle (`accelerate` BLAS) — Exclusively `x86_64-apple-darwin`
// ------------------------------------------------------------------------------------------------

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
struct LoadedEngine {
    model: candle_transformers::models::xlm_roberta::XLMRobertaModel,
    tokenizer: Tokenizer,
    device: candle_core::Device,
}

#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
impl LoadedEngine {
    fn load(model_dir: &Path) -> ServerResult<Self> {
        use candle_core::{DType, Device};
        use candle_nn::VarBuilder;
        use candle_transformers::models::xlm_roberta::{Config, XLMRobertaModel};

        let tokenizer = load_tokenizer(model_dir)?;
        let cfg_raw = std::fs::read_to_string(model_dir.join("config.json"))?;
        let config: Config = serde_json::from_str(&cfg_raw)?;
        let device = Device::Cpu;
        let weights = model_dir.join("model.safetensors");
        // SAFETY: safetensors file is read-only immutable model weights on local disk.
        let vb = unsafe {
            VarBuilder::from_mmaped_safetensors(&[weights], DType::F32, &device)
                .map_err(|e| ServerError::internal(format!("Candle weights load failed: {e}")))?
        };
        let model = XLMRobertaModel::new(&config, vb)
            .map_err(|e| ServerError::internal(format!("Candle model init failed: {e}")))?;
        Ok(Self { model, tokenizer, device })
    }

    fn embed_encodings(&mut self, inputs: &[Encoding]) -> ServerResult<Vec<[f32; EMBEDDING_DIM]>> {
        use candle_core::{DType, Tensor};

        let mut all_out = Vec::with_capacity(inputs.len());
        for encodings in inputs.chunks(DEFAULT_EMBED_BATCH_SIZE) {
            let lengths: Vec<usize> = encodings.iter().map(|e| e.get_ids().len()).collect();
            let mut chunk_out = vec![[0.0f32; EMBEDDING_DIM]; encodings.len()];

            for indices in plan_micro_batches(&lengths) {
                let batch = indices.len();
                let seq_len = indices.iter().map(|&i| lengths[i]).max().unwrap_or(0);
                if seq_len == 0 {
                    continue;
                }
                let mut input_ids = vec![PAD_TOKEN_ID as u32; batch * seq_len];
                let mut attention_mask = vec![0u32; batch * seq_len];
                let mut token_type_ids = vec![0u32; batch * seq_len];
                for (b, &orig_idx) in indices.iter().enumerate() {
                    let enc = &encodings[orig_idx];
                    let base = b * seq_len;
                    for (t, &id) in enc.get_ids().iter().enumerate() {
                        input_ids[base + t] = id;
                    }
                    for (t, &m) in enc.get_attention_mask().iter().enumerate() {
                        attention_mask[base + t] = m;
                    }
                    for (t, &tt) in enc.get_type_ids().iter().enumerate() {
                        token_type_ids[base + t] = tt;
                    }
                }
                let ids = Tensor::from_vec(input_ids, (batch, seq_len), &self.device)
                    .map_err(|e| ServerError::internal(format!("Candle tensor: {e}")))?;
                let mask_u32 = Tensor::from_vec(attention_mask, (batch, seq_len), &self.device)
                    .map_err(|e| ServerError::internal(format!("Candle tensor: {e}")))?;
                let types = Tensor::from_vec(token_type_ids, (batch, seq_len), &self.device)
                    .map_err(|e| ServerError::internal(format!("Candle tensor: {e}")))?;
                let hidden = self
                    .model
                    .forward(&ids, &mask_u32, &types, None, None, None)
                    .map_err(|e| ServerError::internal(format!("Candle forward: {e}")))?;
                let mask_f32 = mask_u32
                    .to_dtype(DType::F32)
                    .and_then(|m| m.unsqueeze(2))
                    .map_err(|e| ServerError::internal(format!("Candle mask: {e}")))?;
                let summed = hidden
                    .broadcast_mul(&mask_f32)
                    .and_then(|t| t.sum(1))
                    .map_err(|e| ServerError::internal(format!("Candle pool: {e}")))?;
                let counts = mask_f32
                    .sum(1)
                    .and_then(|c| c.clamp(1e-9, f64::INFINITY))
                    .map_err(|e| ServerError::internal(format!("Candle counts: {e}")))?;
                let mean = summed
                    .broadcast_div(&counts)
                    .map_err(|e| ServerError::internal(format!("Candle mean: {e}")))?;
                let norm = mean
                    .sqr()
                    .and_then(|t| t.sum_keepdim(1))
                    .and_then(|t| t.sqrt())
                    .and_then(|t| t.clamp(1e-12, f64::INFINITY))
                    .map_err(|e| ServerError::internal(format!("Candle norm: {e}")))?;
                let normalized = mean
                    .broadcast_div(&norm)
                    .and_then(|t| t.to_vec2::<f32>())
                    .map_err(|e| ServerError::internal(format!("Candle vec2: {e}")))?;
                for (row, &orig_idx) in normalized.into_iter().zip(indices.iter()) {
                    let mut arr = [0.0f32; EMBEDDING_DIM];
                    if row.len() != EMBEDDING_DIM {
                        return Err(ServerError::internal("Unexpected Candle embedding dim"));
                    }
                    arr.copy_from_slice(&row);
                    chunk_out[orig_idx] = arr;
                }
            }
            all_out.extend(chunk_out);
        }
        Ok(all_out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_endpoints_cover_auto_env_and_overrides() {
        assert_eq!(
            candidate_endpoints(&EmbeddingDownloadConfig::default(), None),
            vec![HUGGINGFACE_ENDPOINT.to_owned(), HF_MIRROR_ENDPOINT.to_owned()]
        );
        assert_eq!(
            candidate_endpoints(
                &EmbeddingDownloadConfig::default(),
                Some("https://mirror.internal.test")
            ),
            vec!["https://mirror.internal.test".to_owned()]
        );
        assert_eq!(
            candidate_endpoints(
                &EmbeddingDownloadConfig::default(),
                Some(HUGGINGFACE_ENDPOINT)
            ),
            vec![HUGGINGFACE_ENDPOINT.to_owned(), HF_MIRROR_ENDPOINT.to_owned()]
        );
        assert_eq!(
            candidate_endpoints(
                &EmbeddingDownloadConfig {
                    source: EmbeddingSourceMode::HfMirror,
                    ..Default::default()
                },
                None
            ),
            vec![HF_MIRROR_ENDPOINT.to_owned()]
        );
        assert_eq!(
            candidate_endpoints(
                &EmbeddingDownloadConfig {
                    source: EmbeddingSourceMode::Custom,
                    custom_endpoint: Some("https://hf.example.com/".to_owned()),
                    proxy_url: None,
                },
                None
            ),
            vec!["https://hf.example.com".to_owned()]
        );
    }

    #[test]
    fn url_validation_rejects_non_http_and_whitespace() {
        assert_eq!(
            normalize_http_endpoint("https://hf-mirror.com///", "Mirror").unwrap(),
            "https://hf-mirror.com"
        );
        assert!(normalize_http_endpoint("", "Mirror").is_err());
        assert!(normalize_http_endpoint("file:///etc/passwd", "Mirror").is_err());
        assert!(normalize_http_endpoint("https://hf mirror.com", "Mirror").is_err());
        assert_eq!(
            normalize_http_proxy("http://127.0.0.1:7890").unwrap(),
            "http://127.0.0.1:7890"
        );
        assert!(normalize_http_proxy("socks5://127.0.0.1:1080").is_err());
        assert!(normalize_http_proxy("ftp://127.0.0.1:21").is_err());
    }

    #[tokio::test]
    async fn manual_upload_enforces_filename_and_sha256() {
        let tmp = tempfile::tempdir().unwrap();
        let embedder = PriorityEmbedder::with_config(
            tmp.path().to_path_buf(),
            Some(tmp.path().join("model")),
            EmbeddingDownloadConfig::default(),
        );

        let err = embedder
            .install_model_file("../escape.json".into(), Body::from("hello"))
            .await
            .unwrap_err();
        assert!(err.message.contains("Unknown model file"), "got: {}", err.message);

        let err = embedder
            .install_model_file("config.json".into(), Body::from(Vec::<u8>::new()))
            .await
            .unwrap_err();
        assert!(err.message.contains("empty"), "got: {}", err.message);

        let err = embedder
            .install_model_file("config.json".into(), Body::from("not the real config"))
            .await
            .unwrap_err();
        assert!(err.message.contains("Checksum mismatch"), "got: {}", err.message);
        assert!(!tmp.path().join("model/config.json").exists());

        embedder.close();
    }

    #[tokio::test]
    async fn download_rejects_bad_checksum_and_records_error_snapshot() {
        use axum::routing::get;
        use axum::Router;

        let mock = Router::new().route(
            "/{*path}",
            get(|| async { "tampered-body-with-wrong-sha256" }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, mock).await;
        });

        let tmp = tempfile::tempdir().unwrap();
        let embedder = PriorityEmbedder::with_config(
            tmp.path().to_path_buf(),
            Some(tmp.path().join("model")),
            EmbeddingDownloadConfig {
                source: EmbeddingSourceMode::Custom,
                custom_endpoint: Some(format!("http://{addr}")),
                proxy_url: None,
            },
        );
        let err = embedder
            .embed_batch(EmbedKind::Query, EmbedPriority::High, vec!["hello".into()])
            .await
            .unwrap_err();
        assert!(err.message.contains("Checksum mismatch"), "got: {}", err.message);
        let snap = embedder.snapshot().unwrap();
        assert_eq!(snap.state, EmbedderState::Error);
        assert!(snap.error.as_deref().unwrap().contains("Checksum mismatch"));
        assert_eq!(snap.tried_sources, vec![format!("http://{addr}")]);
        assert!(!tmp.path().join("model/config.json").exists());

        embedder.close();
        server.abort();
    }

    #[test]
    fn micro_batch_planner_sorts_and_caps_attention_budget() {
        let lengths = vec![
            512, 16, 512, 32, 512, 512, 512, 24, 200, 180, 12, 14, 18, 20, 22, 26, 28, 30,
        ];
        let batches = plan_micro_batches(&lengths);
        let mut seen = vec![false; lengths.len()];
        for b in &batches {
            assert!(!b.is_empty());
            assert!(b.len() <= MAX_INFER_BATCH);
            let max_len = b.iter().map(|&i| lengths[i]).max().unwrap();
            assert!(
                b.len() * max_len * max_len <= MAX_ATTENTION_CELLS,
                "batch len {} with max_len {} exceeded attention budget",
                b.len(),
                max_len
            );
            for &idx in b {
                assert!(!seen[idx], "duplicate index {idx}");
                seen[idx] = true;
            }
        }
        assert!(seen.into_iter().all(|v| v));
        // Five 512-token passages must split into a batch of 4 + a batch of 1 (never 5+).
        let max_len_batches: Vec<usize> = batches
            .iter()
            .filter(|b| b.iter().all(|&i| lengths[i] == 512))
            .map(Vec::len)
            .collect();
        assert_eq!(max_len_batches, vec![4, 1]);
    }

    #[tokio::test]
    async fn real_ort_embeddings_preserve_accuracy_and_bound_rss() {
        let candidates = [
            "/mnt/c/Users/ke-wang/.outpost/history-models/Xenova/multilingual-e5-small/761b726dd34fb83930e26aab4e9ac3899aa1fa78",
            "/root/.outpost/history-models/Xenova/multilingual-e5-small/761b726dd34fb83930e26aab4e9ac3899aa1fa78",
        ];
        let Some(model_dir) = candidates
            .iter()
            .map(PathBuf::from)
            .find(|p| p.join("onnx/model_quantized.onnx").is_file())
        else {
            return;
        };

        let tmp = tempfile::tempdir().unwrap();
        let embedder = PriorityEmbedder::with_config(
            tmp.path().to_path_buf(),
            Some(model_dir),
            EmbeddingDownloadConfig::default(),
        );

        let short_msg = "Fix the Rust ONNX memory arena bloat on outpost.zoco.cc".to_owned();
        let long_msg = "fn embed_prefixed(texts: &[String]) { /* dynamic sequence length padding benchmark */ } ".repeat(90);

        let single_short = embedder
            .embed_batch(EmbedKind::Passage, EmbedPriority::High, vec![short_msg.clone()])
            .await
            .unwrap()[0];
        let single_long = embedder
            .embed_batch(EmbedKind::Passage, EmbedPriority::High, vec![long_msg.clone()])
            .await
            .unwrap()[0];

        // Run 6 varied batches of 32 passages mixing short, medium, and max-length (512-token) inputs.
        for round in 0..6 {
            let mut batch = Vec::with_capacity(32);
            batch.push(short_msg.clone());
            batch.push(long_msg.clone());
            for i in 2..32 {
                let reps = match (i + round) % 5 {
                    0 => 90, // 512 tokens (truncated)
                    1 => 45, // ~400 tokens
                    2 => 25, // ~250 tokens
                    3 => 10, // ~100 tokens
                    _ => 2,  // ~25 tokens
                };
                batch.push(format!("round={round} item={i} {}", "token alpha beta gamma ".repeat(reps)));
            }
            let vecs = embedder
                .embed_batch(EmbedKind::Passage, EmbedPriority::Background, batch)
                .await
                .unwrap();
            assert_eq!(vecs.len(), 32);
            let cos_short: f32 = single_short.iter().zip(&vecs[0]).map(|(a, b)| a * b).sum();
            let cos_long: f32 = single_long.iter().zip(&vecs[1]).map(|(a, b)| a * b).sum();
            assert!(cos_short > 0.99, "short passage cosine drifted: {cos_short}");
            assert!(cos_long > 0.99, "long passage cosine drifted: {cos_long}");
        }

        #[cfg(target_os = "linux")]
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            let mut rss_kb = 0u64;
            let mut hwm_kb = 0u64;
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    rss_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
                } else if let Some(rest) = line.strip_prefix("VmHWM:") {
                    hwm_kb = rest.split_whitespace().next().and_then(|s| s.parse().ok()).unwrap_or(0);
                }
            }
            eprintln!(
                "REAL ORT BENCHMARK: VmRSS = {} MiB, VmHWM = {} MiB",
                rss_kb / 1024,
                hwm_kb / 1024
            );
            assert!(
                rss_kb < 900 * 1024,
                "VmRSS exceeded 900 MiB after mixed 32x512 batches: {} MiB",
                rss_kb / 1024
            );
        }

        embedder.close();
    }
}
