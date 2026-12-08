//! Batched local multilingual embeddings (`Xenova/multilingual-e5-small`, 384-dim cosine)
//! with interactive query preemption:
//! - Linux x64/arm64, macOS arm64, Windows x64/arm64: static `ort 2.0.0-rc.15` (int8 q8 ONNX).
//! - Intel macOS (`x86_64-apple-darwin`): pure-Rust `candle 0.11.1` (`accelerate` BLAS).

use crate::db::ensure_private_dir;
use crate::error::{ServerError, ServerResult};
use futures_util::future::BoxFuture;
use futures_util::StreamExt;
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokenizers::{PaddingDirection, PaddingParams, PaddingStrategy, Tokenizer, TruncationParams};
use tokio::sync::oneshot;

pub const EMBEDDING_DIM: usize = 384;
pub const MODEL_REPO: &str = "Xenova/multilingual-e5-small";
pub const MODEL_REV: &str = "761b726dd34fb83930e26aab4e9ac3899aa1fa78";
pub const EMBEDDING_IDENTITY: &str =
    "Xenova/multilingual-e5-small@761b726dd34fb83930e26aab4e9ac3899aa1fa78:q8";
pub const DEFAULT_EMBED_BATCH_SIZE: usize = 32;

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

pub trait Embedder: Send + Sync {
    fn embed_batch(
        &self,
        kind: EmbedKind,
        priority: EmbedPriority,
        texts: Vec<String>,
    ) -> BoxFuture<'static, ServerResult<Vec<[f32; EMBEDDING_DIM]>>>;

    fn close(&self) {}
}

struct EmbedJob {
    kind: EmbedKind,
    texts: Vec<String>,
    reply: oneshot::Sender<ServerResult<Vec<[f32; EMBEDDING_DIM]>>>,
}

struct QueueInner {
    high: VecDeque<EmbedJob>,
    background: VecDeque<EmbedJob>,
    closed: bool,
}

/// Priority-preempted dedicated OS worker embedding engine.
/// Interactive queries (`EmbedPriority::High`) jump immediately ahead of background indexing batches.
pub struct PriorityEmbedder {
    queue: Arc<(Mutex<QueueInner>, Condvar)>,
}

impl PriorityEmbedder {
    pub fn new(data_dir: PathBuf, model_dir_override: Option<PathBuf>) -> Arc<Self> {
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

        let _ = std::thread::Builder::new()
            .name("outpost-embed-worker".into())
            .spawn(move || run_worker(worker_queue, model_dir));

        Arc::new(Self { queue })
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
            let job = EmbedJob { kind, texts, reply: tx };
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

    fn close(&self) {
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
}

fn run_worker(queue: Arc<(Mutex<QueueInner>, Condvar)>, model_dir: PathBuf) {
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
            match ensure_model_files_blocking(&model_dir).and_then(|()| LoadedEngine::load(&model_dir))
            {
                Ok(loaded) => engine = Some(loaded),
                Err(err) => {
                    let _ = job.reply.send(Err(err));
                    continue;
                }
            }
        }

        let prefixed: Vec<String> = job
            .texts
            .iter()
            .map(|t| format!("{}{}", job.kind.prefix(), t))
            .collect();

        let Some(eng) = engine.as_mut() else {
            let _ = job.reply.send(Err(ServerError::internal(
                "Embedding engine failed to initialize.",
            )));
            continue;
        };

        let result = eng.embed_prefixed(&prefixed);
        let _ = job.reply.send(result);
    }
}

fn load_tokenizer(model_dir: &Path) -> ServerResult<Tokenizer> {
    let mut tokenizer = Tokenizer::from_file(model_dir.join("tokenizer.json"))
        .map_err(|e| ServerError::internal(format!("Failed to load tokenizer: {e}")))?;
    tokenizer
        .with_truncation(Some(TruncationParams { max_length: 512, ..Default::default() }))
        .map_err(|e| ServerError::internal(format!("Failed to set truncation: {e}")))?;
    tokenizer.with_padding(Some(PaddingParams {
        strategy: PaddingStrategy::BatchLongest,
        direction: PaddingDirection::Right,
        pad_id: 1,
        pad_token: "<pad>".into(),
        ..Default::default()
    }));
    Ok(tokenizer)
}

fn required_model_files() -> &'static [(&'static str, &'static str)] {
    #[cfg(not(all(target_os = "macos", target_arch = "x86_64")))]
    {
        &[
            ("config.json", "config.json"),
            ("tokenizer.json", "tokenizer.json"),
            ("onnx/model_quantized.onnx", "onnx/model_quantized.onnx"),
        ]
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        &[
            ("config.json", "config.json"),
            ("tokenizer.json", "tokenizer.json"),
            ("model.safetensors", "model.safetensors"),
        ]
    }
}

fn ensure_model_files_blocking(model_dir: &Path) -> ServerResult<()> {
    let missing: Vec<_> = required_model_files()
        .iter()
        .filter(|(rel, _)| !model_dir.join(rel).is_file())
        .copied()
        .collect();
    if missing.is_empty() {
        return Ok(());
    }

    ensure_private_dir(model_dir)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| ServerError::internal(format!("Failed to build download runtime: {e}")))?;
    rt.block_on(async {
        let client = reqwest::Client::builder()
            .user_agent("Outpost")
            .timeout(std::time::Duration::from_secs(300))
            .build()
            .map_err(|e| ServerError::internal(format!("HTTP client error: {e}")))?;
        for (rel, hf_path) in missing {
            let dest = model_dir.join(rel);
            if let Some(parent) = dest.parent() {
                ensure_private_dir(parent)?;
            }
            let url = format!("https://huggingface.co/{MODEL_REPO}/resolve/{MODEL_REV}/{hf_path}");
            let resp = client
                .get(&url)
                .send()
                .await
                .map_err(|e| ServerError::bad_gateway(format!("Download {rel} failed: {e}")))?;
            if !resp.status().is_success() {
                return Err(ServerError::bad_gateway(format!(
                    "Download {rel} returned HTTP {}",
                    resp.status()
                )));
            }
            let tmp = dest.with_extension(format!("tmp.{}", uuid::Uuid::new_v4()));
            let mut file = tokio::fs::File::create(&tmp).await?;
            let mut stream = resp.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let bytes = chunk
                    .map_err(|e| ServerError::bad_gateway(format!("Read {rel} failed: {e}")))?;
                tokio::io::AsyncWriteExt::write_all(&mut file, &bytes).await?;
            }
            tokio::io::AsyncWriteExt::flush(&mut file).await?;
            drop(file);
            tokio::fs::rename(&tmp, &dest).await?;
        }
        Ok(())
    })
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
        let env = ort::init()
            .build()
            .map_err(|e| ServerError::internal(format!("ONNX Runtime init failed: {e}")))?;
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .min(8);
        let session = Session::builder(&env)
            .map_err(|e| ServerError::internal(format!("ORT builder error: {e}")))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| ServerError::internal(format!("ORT opt level error: {e}")))?
            .with_intra_threads(threads)
            .map_err(|e| ServerError::internal(format!("ORT intra threads error: {e}")))?
            .with_inter_threads(1)
            .map_err(|e| ServerError::internal(format!("ORT inter threads error: {e}")))?
            .commit_from_file(model_dir.join("onnx/model_quantized.onnx"))
            .map_err(|e| ServerError::internal(format!("ORT model load failed: {e}")))?;
        Ok(Self { session, tokenizer })
    }

    fn embed_prefixed(&mut self, texts: &[String]) -> ServerResult<Vec<[f32; EMBEDDING_DIM]>> {
        use ort::value::Tensor;

        let mut all_out = Vec::with_capacity(texts.len());
        for chunk in texts.chunks(DEFAULT_EMBED_BATCH_SIZE) {
            let encodings = self
                .tokenizer
                .encode_batch(chunk.to_vec(), true)
                .map_err(|e| ServerError::internal(format!("Tokenize failed: {e}")))?;
            let batch = encodings.len();
            let seq_len = encodings.iter().map(|e| e.get_ids().len()).max().unwrap_or(0);
            if seq_len == 0 {
                all_out.extend(std::iter::repeat_n([0.0f32; EMBEDDING_DIM], batch));
                continue;
            }

            let mut input_ids = vec![0i64; batch * seq_len];
            let mut attention_mask = vec![0i64; batch * seq_len];
            let mut token_type_ids = vec![0i64; batch * seq_len];

            for (b, enc) in encodings.iter().enumerate() {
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

            for b in 0..batch {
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
                all_out.push(pooled);
            }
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

    fn embed_prefixed(&mut self, texts: &[String]) -> ServerResult<Vec<[f32; EMBEDDING_DIM]>> {
        use candle_core::{DType, Tensor};

        let mut all_out = Vec::with_capacity(texts.len());
        for chunk in texts.chunks(DEFAULT_EMBED_BATCH_SIZE) {
            let encodings = self
                .tokenizer
                .encode_batch(chunk.to_vec(), true)
                .map_err(|e| ServerError::internal(format!("Tokenize failed: {e}")))?;
            let batch = encodings.len();
            let seq_len = encodings.iter().map(|e| e.get_ids().len()).max().unwrap_or(0);
            if seq_len == 0 {
                all_out.extend(std::iter::repeat_n([0.0f32; EMBEDDING_DIM], batch));
                continue;
            }
            let mut input_ids = vec![1u32; batch * seq_len];
            let mut attention_mask = vec![0u32; batch * seq_len];
            let mut token_type_ids = vec![0u32; batch * seq_len];
            for (b, enc) in encodings.iter().enumerate() {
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
            for row in normalized {
                let mut arr = [0.0f32; EMBEDDING_DIM];
                if row.len() != EMBEDDING_DIM {
                    return Err(ServerError::internal("Unexpected Candle embedding dim"));
                }
                arr.copy_from_slice(&row);
                all_out.push(arr);
            }
        }
        Ok(all_out)
    }
}
