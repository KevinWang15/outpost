//! Offline, labeled evaluation of the actual history search path. See docs/ARCHITECTURE.md.
mod rag;

use futures_util::future::BoxFuture;
use outpost_protocol::harness::HarnessId;
use outpost_protocol::history::{
    HistoryBatch, HistoryBatchFile, HistoryCheckpoint, HistoryMachine, HistoryMessage, HistoryMode,
    HistoryRole, HistorySearchInput, HistorySource,
};
use outpost_server::error::ServerResult;
use outpost_server::history::embeddings::{
    EMBEDDING_DIM, EmbedKind, EmbedPriority, Embedder, MODEL_REPO, MODEL_REV, PriorityEmbedder,
    required_model_file_specs,
};
use outpost_server::history::store::{HistoryStore, sha256_hex};
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

#[derive(Deserialize)]
struct Scenario {
    name: String,
    documents: Vec<Document>,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct Document {
    id: String,
    role: HistoryRole,
    text: String,
    repeat: Option<usize>,
    #[serde(default)]
    suffix: String,
}

#[derive(Deserialize)]
struct Case {
    kind: String,
    query: String,
    expected: Option<String>,
}

fn scenarios() -> Vec<Scenario> {
    serde_json::from_str(include_str!("retrieval.json")).unwrap()
}

// The fixtures use English and Chinese. Count mixed queries such as
// “为什么要改用HTTP2？” with the Chinese queries.
fn language(query: &str) -> &'static str {
    if query.chars().any(|c| ('一'..='鿿').contains(&c)) { "zh" } else { "en" }
}

#[test]
fn labeled_queries_refer_to_distinct_history_sessions() {
    for scenario in scenarios() {
        let ids: HashSet<_> = scenario.documents.iter().map(|d| &d.id).collect();
        assert_eq!(ids.len(), scenario.documents.len());
        for case in scenario.cases {
            assert_eq!(case.kind == "negative", case.expected.is_none());
            if let Some(target) = case.expected {
                assert!(ids.contains(&target), "missing target {target}");
            }
        }
    }
}

fn machine() -> HistoryMachine {
    HistoryMachine { id: "m".into(), name: "local".into(), host: "local".into() }
}

fn file(doc: Document) -> HistoryBatchFile {
    let text = doc.text.repeat(doc.repeat.unwrap_or(1)) + &doc.suffix;
    conversation(doc.id, vec![(doc.role, text)])
}

fn conversation(id: String, turns: Vec<(HistoryRole, String)>) -> HistoryBatchFile {
    let size = turns.iter().map(|(_, text)| text.len() as u64).sum();
    let messages = turns
        .into_iter()
        .enumerate()
        .map(|(index, (role, text))| HistoryMessage {
            position: index as u64,
            identity: format!("{id}-{index}"),
            role,
            kind: if role == HistoryRole::Tool { "tool_result" } else { "message" }.into(),
            timestamp: Some(format!("2026-12-01T12:00:{index:02}Z")),
            turn_id: None,
            truncated: false,
            total_chars: text.chars().count() as u64,
            content_hash: sha256_hex(&text),
            text,
        })
        .collect();
    HistoryBatchFile {
        source: HistorySource {
            id: id.clone(),
            home: "/test".into(),
            tool: HarnessId::Codex,
            native_id: id.clone(),
            path: format!("/test/{id}"),
            cwd: "/test".into(),
            title: id.clone(),
            size,
            modified: "1".into(),
            forked_from: None,
            managed_session_id: None,
        },
        checkpoint: HistoryCheckpoint {
            offset: size,
            size,
            source_size: size,
            modified: "1".into(),
            generation: "g".into(),
            prefix: sha256_hex("a"),
            prefix_size: 1,
            tail: sha256_hex("b"),
            tail_size: 1,
            identity: None,
        },
        reset: true,
        pending: false,
        messages,
    }
}

fn p95(times: &mut [f64]) -> f64 {
    times.sort_by(f64::total_cmp);
    times[(times.len() * 95).div_ceil(100) - 1]
}

#[derive(Default)]
struct Metrics {
    queries: usize,
    hits: usize,
    reciprocal_rank: f64,
    false_positives: usize,
    negatives: usize,
    latency_ms: Vec<f64>,
}

impl Metrics {
    fn record(&mut self, case: &Case, ids: &[&str], elapsed: f64) {
        self.latency_ms.push(elapsed);
        if let Some(expected) = &case.expected {
            self.queries += 1;
            if let Some(rank) = ids.iter().position(|id| *id == expected) {
                self.hits += 1;
                self.reciprocal_rank += 1. / (rank + 1) as f64;
            }
        } else {
            self.negatives += 1;
            self.false_positives += usize::from(!ids.is_empty());
        }
    }

    fn report(&mut self, label: &str) {
        let p95 = p95(&mut self.latency_ms);
        eprint!("{label:20}");
        if self.queries > 0 {
            eprint!(
                "  recall@5 {}/{} ({:.1}%)  MRR@5 {:.3}",
                self.hits,
                self.queries,
                100. * self.hits as f64 / self.queries as f64,
                self.reciprocal_rank / self.queries as f64,
            );
        }
        if self.negatives > 0 {
            eprint!("  negatives with hits {}/{}", self.false_positives, self.negatives);
        }
        eprintln!("  p95 {p95:.1} ms");
    }
}

fn local_model(path: &std::path::Path) -> Arc<dyn Embedder> {
    let cache = std::env::var_os("OUTPOST_HISTORY_MODEL_DIR").map(PathBuf::from).unwrap_or_else(|| {
        let data = std::env::var_os("OUTPOST_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| directories::BaseDirs::new().unwrap().home_dir().join(".outpost"));
        data.join("history-models").join(MODEL_REPO).join(MODEL_REV)
    });
    // Keep model recovery and all writes confined to the test directory.
    let dir = path.join("model");
    for spec in required_model_file_specs() {
        let src = cache.join(spec.rel);
        assert!(
            src.is_file(),
            "Missing {}. Set OUTPOST_HISTORY_MODEL_DIR to the local model revision directory.",
            src.display()
        );
        let dest = dir.join(spec.rel);
        std::fs::create_dir_all(dest.parent().unwrap()).unwrap();
        if std::fs::hard_link(&src, &dest).is_err() {
            std::fs::copy(src, dest).unwrap();
        }
    }
    PriorityEmbedder::new(path.to_owned(), Some(dir))
}

#[tokio::test]
#[ignore = "requires a local multilingual-e5-small model"]
async fn evaluate_history_retrieval() {
    let root = tempfile::tempdir().unwrap();
    let emb = local_model(root.path());
    let mut total = Metrics::default();
    let mut by_language = BTreeMap::<&str, Metrics>::new();
    for scenario in scenarios() {
        let store =
            HistoryStore::open(&root.path().join(&scenario.name).join("history.sqlite"), "test").unwrap();
        let ids = vec!["m".to_owned()];
        let machine = machine();
        let files = scenario.documents.into_iter().map(file).collect();
        store.ingest_batch(machine, HistoryBatch { files, warnings: vec![] }, true).await.unwrap();
        while store.embed_pending(&emb, ids.clone(), 32).await.unwrap() > 0 {}
        let mut all = Metrics::default();
        let mut by_kind = BTreeMap::<&str, Metrics>::new();
        for case in &scenario.cases {
            let start = Instant::now();
            let result = store
                .search(
                    &emb,
                    HistorySearchInput { query: case.query.clone(), ..Default::default() },
                    ids.clone(),
                )
                .await
                .unwrap();
            let elapsed = start.elapsed().as_secs_f64() * 1000.;
            let hits: Vec<_> = result["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v["nativeSessionId"].as_str().unwrap())
                .collect();
            let lang = language(&case.query);
            if lang == "zh" {
                assert_eq!(result["semanticUsed"], true, "Chinese query bypassed semantics: {}", case.query);
            }
            by_language.entry(lang).or_default().record(case, &hits, elapsed);
            all.record(case, &hits, elapsed);
            total.record(case, &hits, elapsed);
            by_kind.entry(&case.kind).or_default().record(case, &hits, elapsed);
            if case.expected.as_deref().map_or(!hits.is_empty(), |id| !hits.contains(&id)) {
                eprintln!(
                    "  {} | expected {} | hits {:?}",
                    case.query,
                    case.expected.as_deref().unwrap_or("none"),
                    hits
                );
            }
        }
        all.report(&scenario.name);
        let literal = &by_kind["literal"];
        assert_eq!(literal.hits, literal.queries, "lost a literal match");
        for (kind, mut group) in by_kind {
            group.report(kind);
        }
    }
    for (lang, group) in &mut by_language {
        group.report(lang);
    }
    total.report("overall");
    emb.close();
    // Leave room for small differences across inference engines.
    let zh = &by_language["zh"];
    assert!(zh.queries > 0 && zh.hits * 5 >= zh.queries * 4, "Chinese recall fell below 80%");
    assert!(zh.false_positives * 2 < zh.negatives, "most unanswerable Chinese queries returned hits");
    assert!(total.hits * 4 >= total.queries * 3, "retrieval recall dropped below 75%");
    assert!(total.false_positives * 2 < total.negatives, "most unanswerable queries returned results");
}

#[tokio::test]
#[ignore = "requires a local multilingual-e5-small model"]
async fn dense_code_retrieves_the_correct_window_and_preserves_legacy_vectors() {
    let tmp = tempfile::tempdir().unwrap();
    let emb = local_model(tmp.path());
    let ids = vec!["m".to_owned()];
    let db = tmp.path().join("history.sqlite");
    let store = HistoryStore::open(&db, "test").unwrap();
    let machine = machine();
    // These inputs differ only after the model's first 512 tokens. Multibyte
    // identifiers make a byte offset visibly different from a character offset.
    let prefix = "let é=items[i%8];\n".repeat(70);
    let endings =
        ["Fix deployment by moving to the blue region.", "Do not deploy. Roll back the green cluster."];
    let texts = endings.map(|end| format!("{prefix}{end}"));
    let files = texts
        .iter()
        .enumerate()
        .map(|(i, text)| {
            file(Document {
                id: format!("doc{i}"),
                role: HistoryRole::User,
                text: text.clone(),
                repeat: None,
                suffix: String::new(),
            })
        })
        .collect();
    store.ingest_batch(machine, HistoryBatch { files, warnings: vec![] }, true).await.unwrap();
    assert_eq!(store.embed_pending(&emb, ids.clone(), 32).await.unwrap(), 2);
    let conn = rusqlite::Connection::open(&db).unwrap();
    let read_vectors = || {
        conn.prepare(
            "SELECT w.chunk_id, w.start, e.embedding FROM embedding_windows w
             JOIN embeddings e ON e.chunk_id=w.id ORDER BY w.chunk_id, w.start",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, usize>(1)?, row.get::<_, Vec<u8>>(2)?)))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap()
    };
    let vectors = read_vectors();
    assert_eq!(vectors.len(), 4);
    assert_eq!(vectors[0].2, vectors[2].2);
    assert_ne!(vectors[1].2, vectors[3].2);
    assert!(vectors[1].1 > 0 && vectors[1].1 < prefix.chars().count());

    // Emulate a v1 vec0 table with just the two truncated prefixes.
    drop(store);
    conn.execute_batch(
        "CREATE TEMP TABLE old AS SELECT w.chunk_id, e.embedding
            FROM embedding_windows w JOIN embeddings e ON e.chunk_id=w.id WHERE w.start=0;
        DELETE FROM embeddings;
        INSERT INTO embeddings SELECT * FROM old;
        DROP TRIGGER embedding_inputs_insert;
        DROP TRIGGER embedding_inputs_delete;
        DROP VIEW embedding_inputs;
        DROP TABLE embedding_windows;
        UPDATE settings SET value='1' WHERE key='schema';",
    )
    .unwrap();
    let store = HistoryStore::open(&db, "test").unwrap();
    assert_eq!(store.coverage(ids.clone()).await.unwrap().pending_chunks, 2);
    let prior = store
        .search(
            &emb,
            HistorySearchInput {
                query: "code".into(),
                mode: Some(HistoryMode::Semantic),
                min_similarity: Some(0.0),
                ..Default::default()
            },
            ids.clone(),
        )
        .await
        .unwrap();
    assert_eq!(prior["results"].as_array().unwrap().len(), 2);
    assert_eq!(store.embed_pending(&emb, ids.clone(), 32).await.unwrap(), 2);
    assert_eq!(store.embed_pending(&emb, ids.clone(), 32).await.unwrap(), 0);
    let upgraded = read_vectors();
    assert_eq!(upgraded.len(), 4);
    assert_eq!(vectors[0], upgraded[0]);
    assert_eq!(vectors[2], upgraded[2]);
    for (i, query) in endings.iter().enumerate() {
        let result = store
            .search(
                &emb,
                HistorySearchInput {
                    query: query.to_string(),
                    role: Some(HistoryRole::User),
                    mode: Some(HistoryMode::Semantic),
                    min_similarity: Some(0.0),
                    ..Default::default()
                },
                ids.clone(),
            )
            .await
            .unwrap();
        let hit = &result["results"][0];
        assert_eq!(hit["nativeSessionId"], format!("doc{i}"));
        let offset = hit["snippetOffset"].as_u64().unwrap() as usize;
        assert_eq!(offset, upgraded[2 * i + 1].1);
        assert!(hit["text"].as_str().unwrap().ends_with(query));
        assert_eq!(hit["text"], texts[i].chars().skip(offset).take(700).collect::<String>());
    }
    emb.close();
}

/// Unit vectors with a prescribed cosine to every query. This exercises the real
/// SQLite ranking, thresholds and scope on CI without loading any model.
struct Controlled;
impl Embedder for Controlled {
    fn embed_batch(
        &self,
        kind: EmbedKind,
        _priority: EmbedPriority,
        texts: Vec<String>,
    ) -> BoxFuture<'static, ServerResult<Vec<[f32; EMBEDDING_DIM]>>> {
        Box::pin(async move {
            Ok(texts
                .into_iter()
                .map(|text| {
                    let score = match kind {
                        EmbedKind::Query => 1.0,
                        EmbedKind::Passage => text.split_whitespace().next().unwrap().parse::<f32>().unwrap(),
                    };
                    let mut v = [0.0; EMBEDDING_DIM];
                    v[0] = score;
                    v[1] = (1.0 - score * score).sqrt();
                    v
                })
                .collect())
        })
    }
}

fn scored(id: &str, score: f32) -> HistoryBatchFile {
    file(Document {
        id: id.to_owned(),
        role: HistoryRole::Assistant,
        text: format!("{score} {id}"),
        suffix: String::new(),
        repeat: None,
    })
}

#[tokio::test]
async fn calibration_respects_query_intent_explicit_thresholds_and_filters() {
    let tmp = tempfile::tempdir().unwrap();
    let store = HistoryStore::open(&tmp.path().join("history.sqlite"), "test").unwrap();
    let emb: Arc<dyn Embedder> = Arc::new(Controlled);
    let ids = vec!["m".to_owned()];
    let machine = machine();
    let ingest = |files| store.ingest_batch(machine.clone(), HistoryBatch { files, warnings: vec![] }, true);
    let search = |q: &str, min_similarity, session_id| {
        store.search(
            &emb,
            HistorySearchInput { query: q.to_owned(), min_similarity, session_id, ..Default::default() },
            ids.clone(),
        )
    };

    ingest(vec![scored("support", 0.81), scored("exact-term", 0.3)]).await.unwrap();
    store.embed_pending(&emb, ids.clone(), 32).await.unwrap();
    let q = "为什么要改用HTTP2？";
    let weak = search(q, None, None).await.unwrap();
    assert_eq!(weak["semanticUsed"], true);
    assert_eq!(weak["results"], serde_json::json!([]));
    let relaxed = search(q, Some(0.8), None).await.unwrap();
    assert_eq!(relaxed["results"][0]["nativeSessionId"], "support");
    let session = relaxed["results"][0]["sessionId"].as_str().unwrap().to_owned();
    let exact = search("exact-term", None, None).await.unwrap();
    assert_eq!(exact["results"][0]["nativeSessionId"], "exact-term");
    assert_eq!(search("src/lib.rs", None, None).await.unwrap()["semanticStatus"], "literal_query");
    let forced = search("src/lib.rs", Some(0.8), None).await.unwrap();
    assert_eq!(forced["results"][0]["nativeSessionId"], "support");

    // Cross-language adjustment changes ranking, while the API always
    // returns raw cosine and applies an explicit threshold to that value.
    ingest(vec![scored("中文", 0.79)]).await.unwrap();
    store.embed_pending(&emb, ids.clone(), 32).await.unwrap();
    let adjusted = search("a question", None, None).await.unwrap();
    let first = &adjusted["results"][0];
    assert_eq!(first["nativeSessionId"], "中文");
    assert!((first["similarity"].as_f64().unwrap() - 0.79).abs() < 1e-5);
    let raw = search("a question", Some(0.8), None).await.unwrap();
    assert_eq!(raw["results"].as_array().unwrap().len(), 1);
    assert_eq!(raw["results"][0]["nativeSessionId"], "support");

    ingest(vec![scored("strong", 0.88)]).await.unwrap();
    store.embed_pending(&emb, ids.clone(), 32).await.unwrap();
    let mixed = search(q, None, None).await.unwrap();
    assert_eq!(mixed["results"][0]["nativeSessionId"], "strong");
    assert_eq!(mixed["results"][0]["matchType"], "semantic");
    let both = search("strong", None, None).await.unwrap();
    assert_eq!(both["results"][0]["matchType"], "both");
    assert_eq!(mixed["results"][1]["nativeSessionId"], "support");
    // A strong match in another session must not enable a weak match here.
    assert_eq!(search(q, None, Some(session)).await.unwrap()["results"], serde_json::json!([]));
    assert_eq!(search(q, Some(0.9), None).await.unwrap()["results"], serde_json::json!([]));
}

#[tokio::test]
async fn a_full_pool_of_similar_scores_does_not_look_like_evidence() {
    let tmp = tempfile::tempdir().unwrap();
    let store = HistoryStore::open(&tmp.path().join("history.sqlite"), "test").unwrap();
    let emb: Arc<dyn Embedder> = Arc::new(Controlled);
    let ids = vec!["m".to_owned()];
    let machine = machine();
    let mut log = scored("many", 0.84);
    for i in 1..1050 {
        let mut m = scored(&format!("noise{i}"), 0.84).messages.remove(0);
        m.position = i;
        log.messages.push(m);
    }
    let ingest = |files| store.ingest_batch(machine.clone(), HistoryBatch { files, warnings: vec![] }, true);
    let search = || {
        store.search(
            &emb,
            HistorySearchInput { query: "unrelated question".into(), ..Default::default() },
            ids.clone(),
        )
    };
    ingest(vec![log]).await.unwrap();
    while store.embed_pending(&emb, ids.clone(), 32).await.unwrap() > 0 {}
    assert_eq!(search().await.unwrap()["results"], serde_json::json!([]));
    ingest(vec![scored("standout", 0.885)]).await.unwrap();
    store.embed_pending(&emb, ids.clone(), 32).await.unwrap();
    let result = search().await.unwrap();
    assert_eq!(result["results"].as_array().unwrap().len(), 1);
    assert_eq!(result["results"][0]["nativeSessionId"], "standout");
}
