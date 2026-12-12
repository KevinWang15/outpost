//! Exercise the server's MCP handlers with a deterministic extractive reader.
//! The reader sees only returned turns. Gold answers are used solely by the scorer.
use super::{Controlled, conversation, language, local_model, machine, p95};
use outpost_protocol::history::{HistoryBatch, HistoryRole};
use outpost_protocol::target::Target;
use outpost_server::auth::{Deployment, Owner};
use outpost_server::history::{HistoryHub, HistoryHubOptions, embeddings::Embedder, store::HistoryStore};
use outpost_server::machines::Machines;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

#[derive(Deserialize)]
struct Benchmark {
    sessions: BTreeMap<String, Vec<(HistoryRole, String)>>,
    cases: Vec<Question>,
}

#[derive(Deserialize)]
struct Question {
    query: String,
    #[serde(default)]
    lookup: bool,
    expected: Option<(String, String)>,
}

// The synthetic conversations use inline code for values. Pick the latest
// reported value in the top conversation, ignoring guesses from the user.
fn answer(context: &Value) -> Option<&str> {
    context["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .filter(|m| m["role"] != "user")
        .find_map(|m| m["text"].as_str()?.split_once('`')?.1.split_once('`').map(|(value, _)| value))
}

async fn read(hub: &Arc<HistoryHub>, hit: &Value) -> Value {
    let args = json!({"cursor": hit["cursor"], "limit": 5, "maxChars": 500});
    let mut ctx = hub.call(&Owner::local(), "read_context", args).await.unwrap();
    assert_eq!(ctx["nativeSessionId"], hit["nativeSessionId"]);
    for message in ctx["messages"].as_array_mut().unwrap() {
        if message["truncated"] == true && message["cursor"] == hit["cursor"] {
            let args = json!({"cursor": hit["cursor"], "offset": hit["snippetOffset"], "limit": 700});
            let page = hub.call(&Owner::local(), "read_message", args).await.unwrap();
            assert_eq!(page["cursor"], hit["cursor"]);
            message["text"] = page["text"].clone();
        }
    }
    ctx
}

#[derive(Default)]
struct Scores {
    questions: usize,
    lookups: usize,
    snippets: usize,
    evidence: usize,
    correct: usize,
    unknown: usize,
    abstained: usize,
    times: Vec<f64>,
}

async fn run(with_model: bool) {
    let Benchmark { sessions, cases } = serde_json::from_str(include_str!("rag.json")).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let dep = Arc::new(Deployment::open_local(tmp.path().to_owned(), None, false, None).unwrap());
    let owner = Owner::local();
    let machine = machine();
    let target = Target::Outbound {
        id: machine.id.clone(),
        name: machine.name.clone(),
        created_at: "2026-12-01T00:00:00Z".into(),
        environment: None,
    };
    dep.db.add_target(owner.user_id.clone(), target).await.unwrap();
    let emb: Arc<dyn Embedder> = if with_model { local_model(tmp.path()) } else { Arc::new(Controlled) };
    let mode = if with_model { "mixed" } else { "text" };
    let store = HistoryStore::open(&tmp.path().join("history.sqlite"), "seed").unwrap();
    let files = sessions.iter().map(|(id, turns)| conversation(id.clone(), turns.clone())).collect();
    store.ingest_batch(machine.clone(), HistoryBatch { files, warnings: vec![] }, true).await.unwrap();
    if with_model {
        while store.embed_pending(&emb, vec![machine.id.clone()], 32).await.unwrap() > 0 {}
    }
    drop(store);
    let hub = HistoryHub::new(
        dep,
        Arc::new(Machines::new("test", None)),
        None,
        HistoryHubOptions { background: false, embedder: Some(emb), reader: None },
    );

    let mut groups = BTreeMap::<&str, Scores>::new();
    for case in cases {
        let lang = language(&case.query);
        let scores = groups.entry(lang).or_default();
        let start = Instant::now();
        let args = json!({"query": case.query, "limit": 3});
        let result = hub.call(&owner, "search_history", args).await.unwrap();
        assert_eq!(result["semanticUsed"], with_model, "{}", case.query);
        let hits = result["results"].as_array().unwrap();
        let mut contexts = Vec::new();
        for hit in hits {
            contexts.push(read(&hub, hit).await);
        }
        let predicted = contexts.first().and_then(answer);
        scores.times.push(start.elapsed().as_secs_f64() * 1000.);
        let top = contexts.first().and_then(|ctx| ctx["nativeSessionId"].as_str());
        if let Some((id, value)) = case.expected {
            let quoted = format!("`{value}`");
            assert!(
                sessions[&id].iter().any(|(role, text)| *role != HistoryRole::User && text.contains(&quoted))
            );
            let supports = |m: &Value| m["role"] != "user" && m["text"].as_str().unwrap().contains(&quoted);
            let snippet = hits.iter().any(|h| h["nativeSessionId"] == id && supports(h));
            let evidence = contexts.iter().any(|ctx| {
                ctx["nativeSessionId"] == id && ctx["messages"].as_array().unwrap().iter().any(supports)
            });
            let correct = top == Some(id.as_str()) && predicted == Some(value.as_str());
            scores.questions += 1;
            scores.snippets += usize::from(snippet);
            scores.evidence += usize::from(evidence);
            scores.correct += usize::from(correct);
            if case.lookup {
                scores.lookups += 1;
                assert!(correct, "failed lookup {} in {mode}", case.query);
            }
            if !correct {
                eprintln!(
                    "RAG {mode} | {} | expected {id}/{value} | got {top:?}/{predicted:?} | evidence {evidence}",
                    case.query
                );
            }
        } else {
            scores.unknown += 1;
            scores.abstained += usize::from(predicted.is_none());
            if predicted.is_some() {
                eprintln!("RAG {mode} | {} | expected abstention | got {top:?}/{predicted:?}", case.query);
            }
        }
    }
    hub.close();
    for (lang, s) in &mut groups {
        eprintln!(
            "RAG {mode} {lang} | snippets@3 {}/{} | evidence@3 {}/{} | grounded answer@1 {}/{} (questions {}/{}) | abstained {}/{} | p95 {:.1} ms",
            s.snippets,
            s.questions,
            s.evidence,
            s.questions,
            s.correct,
            s.questions,
            s.correct - s.lookups,
            s.questions - s.lookups,
            s.abstained,
            s.unknown,
            p95(&mut s.times)
        );
    }
    let zh = &groups["zh"];
    assert!(zh.lookups > 0 && zh.questions > zh.lookups, "include both Chinese lookups and questions");
    assert!(zh.abstained * 2 > zh.unknown, "most unknown Chinese questions received answers");
    if with_model {
        assert!(zh.evidence * 5 >= zh.questions * 4, "Chinese evidence recall below 80%");
        // Exact lookups must not mask failures on natural-language queries.
        assert!(
            (zh.correct - zh.lookups) * 4 >= (zh.questions - zh.lookups) * 3,
            "Chinese natural-language grounded accuracy below 75%"
        );
    }
}

#[tokio::test]
async fn chinese_lookups_and_context_without_vectors() {
    run(false).await;
}

#[tokio::test]
#[ignore = "requires a local multilingual-e5-small model"]
async fn evaluate_history_rag() {
    run(true).await;
}
