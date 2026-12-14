//! RSS includes all threads in the process. Give the embedding workload its
//! own test binary so concurrent password hashing cannot affect the limit.
#[path = "history_retrieval/model.rs"]
mod model;

use outpost_server::history::embeddings::{EmbedKind, EmbedPriority};

#[tokio::test]
async fn real_ort_embeddings_preserve_accuracy_and_bound_rss() {
    if !model::cache_dir().join("onnx/model_quantized.onnx").is_file() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let embedder = model::local_model(tmp.path());

    let short_msg = "Fix the Rust ONNX memory arena bloat on outpost.zoco.cc".to_owned();
    let long_msg =
        "fn embed_prefixed(texts: &[String]) { /* dynamic sequence length padding benchmark */ } "
            .repeat(90);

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
            batch
                .push(format!("round={round} item={i} {}", "token alpha beta gamma ".repeat(reps)));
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
