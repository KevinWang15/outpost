//! Phase 6 End-to-End Integration Tests:
//! 1. High-Speed History Engine (`history.sqlite` + static `sqlite-vec` + batched `ort` embeddings
//!    + 4-reader WAL concurrent queries + fork lineage + compaction + HMAC cursors).
//! 2. SQLite-Backed Chat Hub + `/api/chat` WS + Streaming 5 MiB Channel Files + Draft-Key Dedup
//!    + Channel File Preview + Schedules + Agent MCP Tools.
//! 3. Native Activity Log (`outpost.sqlite` FTS5 + Filtered SSE) + Local Webhook Delivery
//!    + Hosted SSRF DNS/IP Blocking.

use axum::body::Bytes;
use axum::http::HeaderMap as AxumHeaderMap;
use axum::routing::post as axum_post;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use outpost_protocol::chat::{SessionRef, CHAT_PROTOCOL_VERSION};
use outpost_protocol::harness::HarnessId;
use outpost_protocol::history::{
    HistoryBatch, HistoryBatchFile, HistoryCheckpoint, HistoryMachine, HistoryMessage, HistoryMode,
    HistoryRole, HistorySearchInput, HistorySource,
};
use outpost_protocol::logs::{LogDetailValue, LogKind, LogLevel, WebhookHeaderInput, WebhookInput};
use outpost_server::activity_bus::LogInput;
use outpost_server::app::{AppOptions, AppState};
use outpost_server::auth::{Deployment, Owner};
use outpost_server::history::embeddings::{
    EmbedKind, EmbedPriority, Embedder, PriorityEmbedder, EMBEDDING_DIM,
};
use outpost_server::history::store::{sha256_hex, HistoryStore};
use outpost_server::logs::Webhooks;
use outpost_server::loopback::TrustProxy;
use outpost_server::{build_router, serve_with_nodelay};
use reqwest::StatusCode;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message as WsMessage;

const CACHED_MODEL_DIR: &str =
    "/root/.outpost/history-models/Xenova/multilingual-e5-small/761b726dd34fb83930e26aab4e9ac3899aa1fa78";

fn machine_bin() -> PathBuf {
    if let Ok(p) = std::env::var("OUTPOST_TEST_TERMINAL_BIN") {
        let bin = PathBuf::from(p);
        assert!(bin.is_file(), "OUTPOST_TEST_TERMINAL_BIN does not exist: {}", bin.display());
        return bin;
    }
    let exe = if cfg!(windows) {
        "outpost-terminal.exe"
    } else {
        "outpost-terminal"
    };
    if let Ok(cur) = std::env::current_exe()
        && let Some(profile_dir) = cur.parent().and_then(|p| p.parent())
    {
        let sibling = profile_dir.join(exe);
        if sibling.is_file() {
            return sibling;
        }
    }
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let target_dir = manifest_dir.parent().unwrap().parent().unwrap().join("target/debug");
    let bin = target_dir.join(exe);
    assert!(
        bin.is_file(),
        "Build `outpost-terminal` first: `cargo build -p outpost-machine --bin outpost-terminal`"
    );
    bin
}

async fn spawn_server(state: AppState) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = build_router(state.clone());
    let cancel = state.shutdown.clone();
    let handle = tokio::spawn(async move {
        let _ = serve_with_nodelay(listener, router, async move {
            cancel.cancelled().await;
        })
        .await;
    });
    (addr, handle)
}

fn sha256_bytes(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(data);
    let mut s = String::with_capacity(64);
    for b in d {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

/// Deterministic fallback embedder only used if the cached ONNX model is absent on disk.
struct FallbackHashEmbedder;
impl Embedder for FallbackHashEmbedder {
    fn embed_batch(
        &self,
        _kind: EmbedKind,
        _priority: EmbedPriority,
        texts: Vec<String>,
    ) -> futures_util::future::BoxFuture<'static, outpost_server::error::ServerResult<Vec<[f32; EMBEDDING_DIM]>>>
    {
        Box::pin(async move {
            let mut out = Vec::with_capacity(texts.len());
            for t in texts {
                let mut v = [0.0f32; EMBEDDING_DIM];
                for w in t.to_lowercase().split_whitespace() {
                    let h = sha256_bytes(w.as_bytes());
                    let idx = usize::from_str_radix(&h[..4], 16).unwrap() % EMBEDDING_DIM;
                    v[idx] += 1.0;
                }
                let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
                for x in &mut v {
                    *x /= norm;
                }
                out.push(v);
            }
            Ok(out)
        })
    }
}

fn make_checkpoint(generation: &str, size: u64) -> HistoryCheckpoint {
    HistoryCheckpoint {
        offset: size,
        size,
        source_size: size,
        modified: "1765000000000".into(),
        generation: generation.into(),
        prefix: sha256_hex("prefix"),
        prefix_size: 6,
        tail: sha256_hex("tail"),
        tail_size: 4,
        identity: None,
    }
}

fn make_msg(pos: u64, ident: &str, role: HistoryRole, kind: &str, text: &str, ts: &str) -> HistoryMessage {
    HistoryMessage {
        position: pos,
        identity: ident.into(),
        role,
        kind: kind.into(),
        text: text.into(),
        timestamp: Some(ts.into()),
        turn_id: Some(format!("turn-{pos}")),
        truncated: false,
        total_chars: text.chars().count() as u64,
        content_hash: sha256_hex(text),
    }
}

#[tokio::test]
async fn history_engine_batched_ort_sqlite_vec_and_concurrent_wal_readers() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("history.sqlite");
    let store = HistoryStore::open(&db_path, "test-secret:local").unwrap();

    let use_real_ort = Path::new(CACHED_MODEL_DIR).join("onnx/model_quantized.onnx").is_file();
    let embedder: Arc<dyn Embedder> = if use_real_ort {
        PriorityEmbedder::new(tmp.path().to_path_buf(), Some(PathBuf::from(CACHED_MODEL_DIR)))
    } else {
        Arc::new(FallbackHashEmbedder)
    };

    let machine = HistoryMachine {
        id: "machine-1".into(),
        name: "Dev Workstation".into(),
        host: "localhost".into(),
    };

    let parent_source = HistorySource {
        id: "src-parent".into(),
        tool: HarnessId::Claude,
        native_id: "conv-parent-001".into(),
        home: "/home/dev/.claude".into(),
        path: "/home/dev/.claude/projects/outpost/conv-parent-001.jsonl".into(),
        title: "Rust Terminal Architecture".into(),
        cwd: "/home/dev/outpost".into(),
        size: 4096,
        modified: "1765000000000".into(),
        forked_from: None,
        managed_session_id: Some("sess-outpost-1".into()),
    };
    let child_source = HistorySource {
        id: "src-fork".into(),
        tool: HarnessId::Claude,
        native_id: "conv-fork-002".into(),
        home: "/home/dev/.claude".into(),
        path: "/home/dev/.claude/projects/outpost/conv-fork-002.jsonl".into(),
        title: "Forked Clipboard Work".into(),
        cwd: "/home/dev/outpost".into(),
        size: 2048,
        modified: "1765000100000".into(),
        forked_from: Some("conv-parent-001".into()),
        managed_session_id: None,
    };

    let batch = HistoryBatch {
        files: vec![
            HistoryBatchFile {
                source: parent_source.clone(),
                checkpoint: make_checkpoint("g1", 4096),
                reset: false,
                pending: false,
                messages: vec![
                    make_msg(
                        0,
                        "id-shared-0",
                        HistoryRole::User,
                        "text",
                        "How does Outpost handle scrollback checkpoints with zero NodeJS overhead?",
                        "2026-12-08T10:00:00Z",
                    ),
                    make_msg(
                        1,
                        "id-parent-1",
                        HistoryRole::Assistant,
                        "text",
                        "Outpost uses alacritty_terminal inside outpost-vt to emit Checkpoint v1 frames over zero-copy binary framing.",
                        "2026-12-08T10:01:00Z",
                    ),
                    make_msg(
                        2,
                        "id-parent-2",
                        HistoryRole::Assistant,
                        "summary",
                        "Compacted summary of terminal scrollback architecture discussion.",
                        "2026-12-08T10:02:00Z",
                    ),
                    make_msg(
                        3,
                        "id-parent-3",
                        HistoryRole::User,
                        "text",
                        "请帮我检查中文和英文混合的语义检索以及 SQLite WAL 并发性能。",
                        "2026-12-08T10:03:00Z",
                    ),
                ],
            },
            HistoryBatchFile {
                source: child_source.clone(),
                checkpoint: make_checkpoint("g2", 2048),
                reset: false,
                pending: false,
                messages: vec![
                    make_msg(
                        0,
                        "id-shared-0",
                        HistoryRole::User,
                        "text",
                        "How does Outpost handle scrollback checkpoints with zero NodeJS overhead?",
                        "2026-12-08T10:00:00Z",
                    ),
                    make_msg(
                        1,
                        "id-fork-1",
                        HistoryRole::Assistant,
                        "text",
                        "Linux headless clipboard uses pure-Rust x11rb talking directly to private Xvfb without Python or GTK.",
                        "2026-12-08T10:05:00Z",
                    ),
                ],
            },
        ],
        warnings: vec![],
    };

    let inserted = store.ingest_batch(machine.clone(), batch, true).await.unwrap();
    assert_eq!(inserted, 6);

    let ids = vec![machine.id.clone()];
    let cov_before = store.coverage(ids.clone()).await.unwrap();
    assert!(cov_before.searchable_chunks >= 5);
    assert_eq!(cov_before.embedded_chunks, 0);

    // Batch-embed all pending chunks in ONE batched inference call!
    let embedded = store.embed_pending(&embedder, ids.clone(), 64).await.unwrap();
    assert_eq!(embedded as u64, cov_before.searchable_chunks);

    let cov_after = store.coverage(ids.clone()).await.unwrap();
    assert_eq!(cov_after.pending_chunks, 0);
    assert_eq!(cov_after.embedded_chunks, cov_after.searchable_chunks);

    // Run 8 concurrent searches in parallel across the 4-reader WAL pool!
    let mut handles = Vec::new();
    for i in 0..8 {
        let st = store.clone();
        let emb = embedder.clone();
        let mids = ids.clone();
        handles.push(tokio::spawn(async move {
            let input = match i % 4 {
                0 => HistorySearchInput {
                    query: "alacritty_terminal Checkpoint".into(),
                    mode: Some(HistoryMode::Keyword),
                    ..Default::default()
                },
                1 => HistorySearchInput {
                    query: "headless X11 clipboard without GTK".into(),
                    mode: Some(HistoryMode::Semantic),
                    min_similarity: Some(0.1),
                    ..Default::default()
                },
                2 => HistorySearchInput {
                    query: "SQLite WAL 并发".into(),
                    mode: Some(HistoryMode::Substring),
                    ..Default::default()
                },
                _ => HistorySearchInput {
                    query: "scrollback checkpoints".into(),
                    mode: Some(HistoryMode::Mixed),
                    min_similarity: Some(0.1),
                    ..Default::default()
                },
            };
            st.search(&emb, input, mids).await.unwrap()
        }));
    }
    let mut search_results = Vec::new();
    for h in handles {
        let res = h.await.unwrap();
        assert!(!res["results"].as_array().unwrap().is_empty(), "empty search: {res}");
        search_results.push(res);
    }

    // Check semantic result matched the x11rb clipboard message!
    let sem_res = &search_results[1];
    assert_eq!(sem_res["semanticUsed"], true);
    if use_real_ort {
        let top_text = sem_res["results"][0]["text"].as_str().unwrap();
        assert!(
            top_text.contains("x11rb") || top_text.contains("clipboard"),
            "Expected semantic top hit to mention x11rb clipboard, got: {top_text}"
        );
    }

    // Verify fork deduplication (`alsoIn`) and compaction warning (`beforeCompaction`)!
    let mixed = &search_results[3];
    let top = &mixed["results"][0];
    assert!(
        top["alsoIn"].as_array().is_some_and(|a| !a.is_empty()),
        "Expected shared message to report `alsoIn`: {top}"
    );
    assert!(
        top["beforeCompaction"].as_str().is_some(),
        "Expected pre-summary message to report `beforeCompaction`: {top}"
    );

    // Verify `read_context`, `read_message`, `get_session`, and HMAC cursor tamper rejection!
    let cursor = top["cursor"].as_str().unwrap().to_owned();
    let session_id = top["sessionId"].as_str().unwrap().to_owned();

    let ctx = store
        .read_context(Some(cursor.clone()), None, Some("around".into()), Some(10), None, ids.clone())
        .await
        .unwrap();
    assert!(ctx["messages"].as_array().unwrap().len() >= 3);
    assert!(
        ctx["messages"][0]["branches"].as_array().is_some_and(|b| !b.is_empty()),
        "Expected branch link on fork point: {ctx}"
    );

    let msg_page = store.read_message(cursor.clone(), 0, 20, ids.clone()).await.unwrap();
    assert_eq!(msg_page.page["text"].as_str().unwrap().chars().count(), 20);
    assert_eq!(msg_page.page["nextOffset"].as_u64(), Some(20));

    let sess_meta = store.get_session(session_id, ids.clone()).await.unwrap();
    assert!(!sess_meta["lineage"]["branches"].as_array().unwrap().is_empty());

    // Tampered cursor must be rejected cleanly!
    let mut bad_cursor = cursor.clone();
    bad_cursor.push('X');
    assert!(
        store
            .read_message(bad_cursor, 0, 20, ids)
            .await
            .is_err()
    );

    embedder.close();
}

#[tokio::test]
async fn chat_ws_sqlite_channels_streaming_attachments_schedules_and_agent_tools() {
    let tmp = TempDir::new().unwrap();
    let server_data = tmp.path().join("server");
    let machine_home = tmp.path().join("machine-home");
    let work_dir = tmp.path().join("work");
    let fake_bin = tmp.path().join("fake-bin");
    std::fs::create_dir_all(&machine_home).unwrap();
    std::fs::create_dir_all(&work_dir).unwrap();
    std::fs::create_dir_all(&fake_bin).unwrap();

    let fake_claude = fake_bin.join("claude");
    std::fs::write(
        &fake_claude,
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '2.0.0-stub'; exit 0; fi\nexec /bin/sh\n",
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake_claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let test_path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let deployment = Arc::new(Deployment::open_local(server_data, None, false, None).unwrap());
    let state = AppState::new(AppOptions {
        deployment,
        env: std::env::vars().collect(),
        trust_proxy: TrustProxy::default(),
        multiplex: false,
        client_dir: None,
        start_initial_local_setup: false,
    })
    .await
    .unwrap();
    state.chat.start();
    let (addr, server_handle) = spawn_server(state.clone()).await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // Enroll and connect live Rust `outpost-terminal` so ChatHub sees a real session.
    let target: Value = http
        .post(format!("{base}/api/targets"))
        .header("x-outpost-request", "1")
        .json(&json!({ "kind": "outbound", "name": "Chat Machine" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let target_id = target["id"].as_str().unwrap().to_owned();
    let issued: Value = http
        .post(format!("{base}/api/targets/{target_id}/enrollment"))
        .header("x-outpost-request", "1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let code = issued["code"].as_str().unwrap().to_owned();

    let mut enroll = Command::new(machine_bin())
        .args(["enroll", "outbound", &base, &target_id])
        .env("HOME", &machine_home)
        .env("OUTPOST_STATE_DIRECTORY", machine_home.join(".outpost"))
        .env_remove("OUTPOST_SESSION_ID")
        .env_remove("OUTPOST_DRIVER")
        .env("PATH", &test_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    enroll
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{code}\n").as_bytes())
        .await
        .unwrap();
    assert!(enroll.wait_with_output().await.unwrap().status.success());

    let mut connect_child = Command::new(machine_bin())
        .arg("connect")
        .env("HOME", &machine_home)
        .env("OUTPOST_STATE_DIRECTORY", machine_home.join(".outpost"))
        .env_remove("OUTPOST_SESSION_ID")
        .env_remove("OUTPOST_DRIVER")
        .env("PATH", &test_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    for _ in 0..80 {
        let st: Value = http
            .get(format!("{base}/api/targets/{target_id}/enrollment"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if st["connected"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let created_sess: Value = http
        .post(format!("{base}/api/targets/{target_id}/sessions"))
        .header("x-outpost-request", "1")
        .json(&json!({
            "name": "Backend API",
            "rootDir": work_dir.to_string_lossy(),
            "tool": HarnessId::Claude,
            "env": { "PATH": test_path }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let session_id = created_sess["id"].as_str().unwrap().to_owned();

    // Refresh ChatHub inventory and open `/api/chat?protocol=1` WebSocket!
    let owner = Owner::local();
    state.chat.refresh_for(&owner).await.unwrap();

    let ws_url = format!("ws://{addr}/api/chat?protocol={CHAT_PROTOCOL_VERSION}");
    let (ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut ws_tx, mut ws_rx) = ws.split();

    let hello_txt = match tokio::time::timeout(Duration::from_secs(5), ws_rx.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap()
    {
        WsMessage::Text(t) => t,
        other => panic!("expected hello text, got {other:?}"),
    };
    let hello: Value = serde_json::from_str(&hello_txt).unwrap();
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["protocol"], CHAT_PROTOCOL_VERSION);
    let chat_token = hello["token"].as_str().unwrap().to_owned();

    // Helper to send a WS request and wait for its matching `result`.
    async fn ws_rpc(
        ws_tx: &mut futures_util::stream::SplitSink<
            tokio_tungstenite::WebSocketStream<
                tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
            >,
            WsMessage,
        >,
        ws_rx: &mut futures_util::stream::SplitStream<
            tokio_tungstenite::WebSocketStream<
                tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
            >,
        >,
        id: &str,
        msg: Value,
    ) -> Value {
        ws_tx
            .send(WsMessage::Text(msg.to_string().into()))
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while tokio::time::Instant::now() < deadline {
            if let Ok(Some(Ok(WsMessage::Text(t)))) =
                tokio::time::timeout(Duration::from_secs(3), ws_rx.next()).await
            {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["type"] == "result" && v["id"] == id {
                    return v;
                }
            }
        }
        panic!("timeout waiting for WS result {id}");
    }

    // Create channel `#engineering` with our live session member!
    let ch_res = ws_rpc(
        &mut ws_tx,
        &mut ws_rx,
        "req-ch-1",
        json!({
            "type": "channel-save",
            "id": "req-ch-1",
            "channel": {
                "name": "engineering",
                "topic": "Rust rewrite",
                "members": [{ "targetId": target_id, "sessionId": session_id }]
            }
        }),
    )
    .await;
    assert_eq!(ch_res["ok"], true, "channel-save failed: {ch_res}");
    let channel_id = ch_res["data"]["id"].as_str().unwrap().to_owned();

    // Stage a 5 MiB binary attachment via streaming channel upload route!
    let big_size = 5 * 1024 * 1024usize;
    let mut big_bytes = vec![0u8; big_size];
    for (i, b) in big_bytes.iter_mut().enumerate() {
        *b = ((i * 17 + 3) & 0xff) as u8;
    }
    let expected_hash = sha256_bytes(&big_bytes);
    let stage_resp = http
        .post(format!("{base}/api/chat/channels/{channel_id}/files?name=spec.bin"))
        .header("x-outpost-request", "1")
        .header("authorization", format!("Bearer {chat_token}"))
        .header("content-type", "application/octet-stream")
        .body(big_bytes)
        .send()
        .await
        .unwrap();
    assert_eq!(stage_resp.status(), StatusCode::CREATED);
    let staged: Value = stage_resp.json().await.unwrap();
    let bin_file_id = staged["id"].as_str().unwrap().to_owned();
    assert_eq!(staged["size"].as_u64(), Some(big_size as u64));

    // Also stage a small HTML file to verify `/api/file-views/:token` preview for channel files!
    let html_stage: Value = http
        .post(format!("{base}/api/chat/channels/{channel_id}/files?name=report.html"))
        .header("x-outpost-request", "1")
        .header("authorization", format!("Bearer {chat_token}"))
        .header("content-type", "application/octet-stream")
        .body("<!doctype html><html><body><h1>Channel Report</h1></body></html>")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let html_file_id = html_stage["id"].as_str().unwrap().to_owned();

    // Post message committing both staged attachments + verify draft-key deduplication!
    let post1 = ws_rpc(
        &mut ws_tx,
        &mut ws_rx,
        "req-post-1",
        json!({
            "type": "channel-post",
            "id": "req-post-1",
            "channelId": channel_id,
            "key": "draft-key-001",
            "text": "Uploaded the spec and report.",
            "files": [bin_file_id, html_file_id]
        }),
    )
    .await;
    assert_eq!(post1["ok"], true, "post1 failed: {post1}");
    assert_eq!(post1["data"]["duplicate"], false);

    let post2 = ws_rpc(
        &mut ws_tx,
        &mut ws_rx,
        "req-post-2",
        json!({
            "type": "channel-post",
            "id": "req-post-2",
            "channelId": channel_id,
            "key": "draft-key-001",
            "text": "Uploaded the spec and report.",
            "files": []
        }),
    )
    .await;
    assert_eq!(post2["ok"], true);
    assert_eq!(post2["data"]["duplicate"], true);
    assert_eq!(post2["data"]["messageId"], post1["data"]["messageId"]);

    // Download the 5 MiB committed channel file via streaming GET and verify SHA-256 parity!
    let dl_resp = http
        .get(format!("{base}/api/chat/channels/{channel_id}/files/{bin_file_id}"))
        .header("authorization", format!("Bearer {chat_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(dl_resp.status(), StatusCode::OK);
    let dl_bytes = dl_resp.bytes().await.unwrap();
    assert_eq!(sha256_bytes(&dl_bytes), expected_hash);

    let part = http
        .get(format!("{base}/api/chat/channels/{channel_id}/files/{bin_file_id}"))
        .header("authorization", format!("Bearer {chat_token}"))
        .header("range", "bytes=65531-131072")
        .send()
        .await
        .unwrap();
    assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(part.bytes().await.unwrap(), dl_bytes.slice(65531..131073));

    // Preview channel HTML file via `/api/file-views/:token`!
    let view_resp: Value = http
        .post(format!("{base}/api/chat/channels/{channel_id}/files/{html_file_id}/view"))
        .header("x-outpost-request", "1")
        .header("authorization", format!("Bearer {chat_token}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let view_url = view_resp["url"].as_str().unwrap();
    let framed = http.get(format!("{base}{view_url}")).send().await.unwrap();
    assert_eq!(framed.status(), StatusCode::OK);
    assert!(framed
        .headers()
        .get("content-security-policy")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("sandbox"));
    let body_txt = framed.text().await.unwrap();
    assert!(body_txt.contains("<base target=\"_blank\">"));
    assert!(body_txt.contains("Channel Report"));

    // Verify channel-history pagination!
    let hist = ws_rpc(
        &mut ws_tx,
        &mut ws_rx,
        "req-hist-1",
        json!({
            "type": "channel-history",
            "id": "req-hist-1",
            "channelId": channel_id,
            "before": null
        }),
    )
    .await;
    assert_eq!(hist["ok"], true);
    assert_eq!(hist["data"]["messages"].as_array().unwrap().len(), 1);

    // Exercise MCP Agent Tools (`list_machines`, `list_sessions`, `post_to_channel`, `schedule_task`,
    // `list_schedules`, `cancel_schedule`) — both managed and standalone (`caller = None`)!
    let lm_standalone = state
        .chat
        .call_agent_tool(&owner, None, "list_machines", json!({}))
        .await
        .unwrap();
    assert!(
        lm_standalone["machines"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["machine"] == "Chat Machine")
    );
    let ls_standalone = state
        .chat
        .call_agent_tool(&owner, None, "list_sessions", json!({}))
        .await
        .unwrap();
    assert!(
        ls_standalone["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == session_id)
    );
    assert!(ls_standalone["channels"].as_array().unwrap().is_empty());
    assert!(
        state
            .chat
            .call_agent_tool(
                &owner,
                None,
                "post_to_channel",
                json!({ "channel": "engineering", "message": "nope" }),
            )
            .await
            .is_err()
    );

    let caller_ref = SessionRef { target_id: target_id.clone(), session_id: session_id.clone() };
    let lm = state
        .chat
        .call_agent_tool(&owner, Some(&caller_ref), "list_machines", json!({}))
        .await
        .unwrap();
    assert!(lm["machines"].as_array().unwrap().iter().any(|m| m["machine"] == "Chat Machine"));

    let ls = state
        .chat
        .call_agent_tool(&owner, Some(&caller_ref), "list_sessions", json!({}))
        .await
        .unwrap();
    assert!(ls["channels"].as_array().unwrap().iter().any(|c| c == "#engineering"));

    let posted_agent = state
        .chat
        .call_agent_tool(
            &owner,
            Some(&caller_ref),
            "post_to_channel",
            json!({ "channel": "engineering", "message": "Status update from agent" }),
        )
        .await
        .unwrap();
    assert_eq!(posted_agent["posted"], true);

    // Agent schedule faster than every 10 minutes must be rejected!
    let too_fast = state
        .chat
        .call_agent_tool(
            &owner,
            Some(&caller_ref),
            "schedule_task",
            json!({ "name": "Too fast", "message": "ping", "cron": "* * * * *", "time_zone": "UTC" }),
        )
        .await;
    assert!(too_fast.is_err());

    // Valid cron schedule every 15 minutes in America/New_York!
    let sched = state
        .chat
        .call_agent_tool(
            &owner,
            Some(&caller_ref),
            "schedule_task",
            json!({ "name": "Check CI", "message": "Inspect build status", "cron": "*/15 * * * *", "time_zone": "America/New_York" }),
        )
        .await
        .unwrap();
    assert_eq!(sched["scheduled"], true);
    let sched_id = sched["id"].as_str().unwrap().to_owned();

    let scheds = state
        .chat
        .call_agent_tool(&owner, Some(&caller_ref), "list_schedules", json!({}))
        .await
        .unwrap();
    assert_eq!(scheds["schedules"].as_array().unwrap().len(), 1);

    let cancelled = state
        .chat
        .call_agent_tool(
            &owner,
            Some(&caller_ref),
            "cancel_schedule",
            json!({ "schedule": sched_id }),
        )
        .await
        .unwrap();

    // `alert_user` MCP tool: requires managed session, validates style & http(s) URL,
    // persists to ActivityBus (live subscribers + Activity Log), and enforces rate limit.
    assert!(
        state
            .chat
            .call_agent_tool(
                &owner,
                None,
                "alert_user",
                json!({ "style": "incident", "title": "Nope", "message": "No session" }),
            )
            .await
            .is_err()
    );
    assert!(
        state
            .chat
            .call_agent_tool(
                &owner,
                Some(&caller_ref),
                "alert_user",
                json!({
                    "style": "approval",
                    "title": "Bad link",
                    "message": "Should reject non-http URL",
                    "url": "javascript:alert(1)"
                }),
            )
            .await
            .is_err()
    );
    let mut alert_rx = state.activity.subscribe(&owner.user_id);
    let alerted = state
        .chat
        .call_agent_tool(
            &owner,
            Some(&caller_ref),
            "alert_user",
            json!({
                "style": "approval",
                "badge": "NPM PUBLISH",
                "title": "Approve npm publish",
                "message": "Expires in 3 minutes.",
                "url": "https://www.npmjs.com/auth/approve",
                "action_label": "Approve now"
            }),
        )
        .await
        .unwrap();
    assert_eq!(alerted["alerted"], true);
    assert_eq!(alerted["style"], "approval");
    let live_ev = alert_rx.recv().await.unwrap();
    assert_eq!(live_ev.event_type, "alert");
    assert_eq!(
        live_ev.details.get("badge"),
        Some(&outpost_protocol::logs::LogDetailValue::String(
            "NPM PUBLISH".into()
        ))
    );
    assert_eq!(
        live_ev.details.get("url"),
        Some(&outpost_protocol::logs::LogDetailValue::String(
            "https://www.npmjs.com/auth/approve".into()
        ))
    );
    // Rate limit: 4 alerts per 10 minutes per session (we already sent 1 above).
    for i in 2..=4 {
        state
            .chat
            .call_agent_tool(
                &owner,
                Some(&caller_ref),
                "alert_user",
                json!({
                    "style": "warning",
                    "title": format!("Urgent warning {i}"),
                    "message": "Time-sensitive check."
                }),
            )
            .await
            .unwrap();
    }
    assert!(
        state
            .chat
            .call_agent_tool(
                &owner,
                Some(&caller_ref),
                "alert_user",
                json!({
                    "style": "incident",
                    "title": "Rate-limited 5th alert",
                    "message": "Should fail rate limit."
                }),
            )
            .await
            .is_err()
    );
    assert_eq!(cancelled["cancelled"], true);

    assert_eq!(lm["machines"][0]["id"], target_id);
    Box::pin(verify_human_parity_mcp_tools(
        &state,
        &owner,
        &target_id,
        &session_id,
        &caller_ref,
        &work_dir,
        &test_path,
    ))
    .await;

    #[cfg(unix)]
    verify_session_messaging(&state, &caller_ref, &machine_home, &work_dir, &fake_claude, &test_path).await;

    let _ = ws_tx.close().await;
    let _ = connect_child.kill().await;
    state.close().await;
    let _ = server_handle.await;
}

async fn verify_human_parity_mcp_tools(
    state: &AppState,
    owner: &Owner,
    target_id: &str,
    session_id: &str,
    caller_ref: &SessionRef,
    work_dir: &Path,
    test_path: &str,
) {
    use outpost_protocol::provider::{ProviderApi, ProviderInput};
    use outpost_protocol::proxy::{ProxyInput, ProxyType};
    use outpost_protocol::template::{SessionTemplateFields, SessionTemplateInput};
    use outpost_protocol::validate::Patch;

    let target_ctx = outpost_server::sessions::resolve_target(
        &state.deployment,
        &state.machines,
        None,
        owner,
        target_id,
    )
    .await
    .unwrap();
    let saved_provider = state
        .sessions
        .save_provider(
            &target_ctx,
            &ProviderInput {
                name: "Anthropic Corp".into(),
                api: ProviderApi::Anthropic,
                base_url: "https://anthropic.corp.example/v1".into(),
                model: Some("claude-sonnet-4-6".into()),
                skip_tls_verify: false,
                api_key: Some("sk-ant-secret-key".into()),
            },
            None,
        )
        .await
        .unwrap();
    let saved_proxy = state
        .sessions
        .save_proxy(
            &target_ctx,
            &ProxyInput {
                name: "Corp Proxy".into(),
                kind: ProxyType::Http,
                host: "127.0.0.1".into(),
                port: 3128,
                username: None,
                password: Patch::Unchanged,
                tls: false,
                skip_tls_verify: false,
                no_proxy: vec![],
            },
            None,
        )
        .await
        .unwrap();
    let _saved_template = state
        .deployment
        .db
        .create_session_template(
            owner.user_id.clone(),
            SessionTemplateInput {
                name: "Claude YOLO".into(),
                description: "Skip permissions for trusted local work".into(),
                fields: SessionTemplateFields {
                    target_id: Some(target_id.to_owned()),
                    session_name: "{{ project | kebabCase }}".into(),
                    tool: Some(HarnessId::Claude),
                    root_dir: work_dir.to_string_lossy().into_owned(),
                    instructions: "Work on {{ project }}".into(),
                    args: "--dangerously-skip-permissions".into(),
                    ..Default::default()
                },
            },
        )
        .await
        .unwrap();

    // `list_session_options` requires a managed Outpost session (not exposed in standalone SSH).
    assert!(state
        .chat
        .call_agent_tool(
            owner,
            None,
            "list_session_options",
            json!({ "machine": "Chat Machine" }),
        )
        .await
        .is_err());

    let opts_managed = state
        .chat
        .call_agent_tool(
            owner,
            Some(caller_ref),
            "list_session_options",
            json!({
                "machine": "Chat Machine",
                "directory": work_dir.parent().unwrap().to_string_lossy(),
            }),
        )
        .await
        .unwrap();
    assert_eq!(opts_managed["machineId"], target_id);
    assert!(opts_managed["providers"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["id"] == saved_provider.id && p["name"] == "Anthropic Corp" && p.get("apiKey").is_none()));
    assert!(opts_managed["proxies"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["id"] == saved_proxy.id && p["name"] == "Corp Proxy"));
    assert!(opts_managed["templates"]
        .as_array()
        .unwrap()
        .iter()
        .any(|t| t["name"] == "Claude YOLO" && t["variables"] == json!(["project"])));
    assert!(opts_managed["directories"].as_array().is_some());

    // `start_session` with full launch settings and no initial message (`created: true, started: false`).
    let full_created = state
        .chat
        .call_agent_tool(
            owner,
            Some(caller_ref),
            "start_session",
            json!({
                "name": "win-installer",
                "machine": "Chat Machine",
                "tool": "claude",
                "directory": work_dir.to_string_lossy(),
                "instructions": "Install silently and report logs",
                "model": "claude-opus-4-6",
                "context_window": "500k",
                "reasoning_effort": "high",
                "args": "--dangerously-skip-permissions",
                "env": { "PATH": test_path, "OUTPOST_TEST_VAR": "yes" },
                "mcp_servers": {
                    "docs": { "type": "http", "url": "https://docs.example.com/mcp" }
                },
                "provider": "Anthropic Corp",
                "proxy": "Corp Proxy",
                "delivery": "manual"
            }),
        )
        .await
        .unwrap();
    assert_eq!(full_created["created"], true);
    assert_eq!(full_created["started"], false);
    assert_eq!(full_created["delivery"], "manual");
    assert_eq!(full_created["config"]["args"], "--dangerously-skip-permissions");
    assert_eq!(full_created["config"]["model"], "claude-opus-4-6");
    assert_eq!(full_created["config"]["contextWindow"], 500_000);
    assert_eq!(full_created["config"]["reasoningEffort"], "high");
    assert_eq!(full_created["config"]["provider"], saved_provider.id);
    assert_eq!(full_created["config"]["providerName"], "Anthropic Corp");
    assert_eq!(full_created["config"]["proxy"], saved_proxy.id);
    assert_eq!(full_created["config"]["proxyName"], "Corp Proxy");
    assert_eq!(full_created["config"]["env"]["OUTPOST_TEST_VAR"], "yes");
    assert!(full_created["config"]["mcpServers"]["docs"].is_object());
    let start_cmd = full_created["startCommand"].as_str().unwrap();
    assert!(start_cmd.contains("--dangerously-skip-permissions"), "{start_cmd}");
    assert!(start_cmd.contains("--model claude-opus-4-6"), "{start_cmd}");
    assert!(start_cmd.contains("--effort high"), "{start_cmd}");

    // `list_sessions` and `read_session` expose args, model, delivery, and full config.
    let listed = state
        .chat
        .call_agent_tool(owner, Some(caller_ref), "list_sessions", json!({}))
        .await
        .unwrap();
    let entry = listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "win-installer")
        .unwrap();
    assert_eq!(entry["args"], "--dangerously-skip-permissions");
    assert_eq!(entry["model"], "claude-opus-4-6");
    assert_eq!(entry["delivery"], "manual");

    let read_full = state
        .chat
        .call_agent_tool(
            owner,
            Some(caller_ref),
            "read_session",
            json!({ "session": "win-installer" }),
        )
        .await
        .unwrap();
    assert_eq!(read_full["config"]["args"], "--dangerously-skip-permissions");
    assert_eq!(read_full["config"]["providerName"], "Anthropic Corp");
    assert_eq!(read_full["config"]["proxyName"], "Corp Proxy");
    assert!(read_full["startCommand"].as_str().unwrap().contains("--dangerously-skip-permissions"));

    // Template missing required Liquid variables returns a clear error.
    let missing_vars = state
        .chat
        .call_agent_tool(
            owner,
            Some(caller_ref),
            "start_session",
            json!({ "template": "Claude YOLO" }),
        )
        .await
        .unwrap_err();
    assert!(missing_vars.contains("project"), "{missing_vars}");

    // Template + template_variables renders Liquid fields & lets explicit args override.
    let from_template = state
        .chat
        .call_agent_tool(
            owner,
            Some(caller_ref),
            "start_session",
            json!({
                "template": "Claude YOLO",
                "template_variables": { "project": "Folio Desktop" },
                "model": "sonnet",
                "env": { "PATH": test_path }
            }),
        )
        .await
        .unwrap();
    assert_eq!(from_template["name"], "folio-desktop");
    assert_eq!(from_template["config"]["args"], "--dangerously-skip-permissions");
    assert_eq!(from_template["config"]["instructions"], "Work on Folio Desktop");
    assert_eq!(from_template["config"]["model"], "sonnet");

    // `copy_from` inherits launch settings and same-machine directory, while allowing explicit overrides.
    let copied = state
        .chat
        .call_agent_tool(
            owner,
            Some(caller_ref),
            "start_session",
            json!({
                "name": "win-installer-copy",
                "copy_from": "win-installer",
                "proxy": ""
            }),
        )
        .await
        .unwrap();
    assert_eq!(copied["directory"], full_created["directory"]);
    assert_eq!(copied["config"]["args"], "--dangerously-skip-permissions");
    assert_eq!(copied["config"]["provider"], saved_provider.id);
    assert!(copied["config"]["proxy"].is_null());

    // `fork_from` inherits settings on the target machine.
    let forked = state
        .chat
        .call_agent_tool(
            owner,
            Some(caller_ref),
            "start_session",
            json!({
                "name": "folio-desktop-fork",
                "fork_from": "folio-desktop"
            }),
        )
        .await
        .unwrap();
    assert_eq!(forked["config"]["args"], "--dangerously-skip-permissions");
    assert_eq!(forked["config"]["model"], "sonnet");

    // `update_session` treats `null` fields as omitted (no accidental wipe), edits flags,
    // clears optional fields with "", and supports `restart: true`.
    let updated = state
        .chat
        .call_agent_tool(
            owner,
            Some(caller_ref),
            "update_session",
            json!({
                "session": "folio-desktop",
                "name": null,
                "env": null,
                "provider": null,
                "args": "--dangerously-skip-permissions --verbose",
                "model": "",
                "reasoning_effort": "xhigh",
                "delivery": "auto",
                "restart": true
            }),
        )
        .await
        .unwrap();
    assert_eq!(updated["updated"], true);
    assert_eq!(updated["restarted"], true);
    assert_eq!(updated["name"], "folio-desktop");
    assert_eq!(updated["config"]["env"]["PATH"], test_path);
    assert_eq!(updated["config"]["args"], "--dangerously-skip-permissions --verbose");
    assert!(updated["config"]["model"].is_null());
    assert_eq!(updated["config"]["reasoningEffort"], "xhigh");

    // Safety guards: cannot restart, stop, new_conversation, or delete the calling session itself.
    for (tool_name, args) in [
        ("update_session", json!({ "session": session_id, "args": "--verbose", "restart": true })),
        ("stop_session", json!({ "session": session_id })),
        ("new_conversation", json!({ "session": session_id })),
        ("delete_session", json!({ "session": session_id })),
    ] {
        assert!(
            state
                .chat
                .call_agent_tool(owner, Some(caller_ref), tool_name, args)
                .await
                .is_err(),
            "{tool_name} must reject self"
        );
    }

    // `stop_session`, `new_conversation`, and `delete_session` on peer sessions.
    let stopped = state
        .chat
        .call_agent_tool(
            owner,
            Some(caller_ref),
            "stop_session",
            json!({ "session": "folio-desktop" }),
        )
        .await
        .unwrap();
    assert_eq!(stopped["stopped"], true);

    let fresh_conv = state
        .chat
        .call_agent_tool(
            owner,
            Some(caller_ref),
            "new_conversation",
            json!({ "session": "folio-desktop" }),
        )
        .await
        .unwrap();
    assert_eq!(fresh_conv["started"], true);

    for name in ["win-installer", "folio-desktop", "win-installer-copy", "folio-desktop-fork"] {
        let deleted = state
            .chat
            .call_agent_tool(
                owner,
                Some(caller_ref),
                "delete_session",
                json!({ "session": name }),
            )
            .await
            .unwrap();
        assert_eq!(deleted["deleted"], true);
    }
    state.sessions.remove_provider(&target_ctx, &saved_provider.id).await.unwrap();
    state.sessions.remove_proxy(&target_ctx, &saved_proxy.id).await.unwrap();
}

#[cfg(unix)]
async fn verify_session_messaging(
    state: &AppState,
    caller_ref: &SessionRef,
    machine_home: &Path,
    work_dir: &Path,
    fake_claude: &Path,
    test_path: &str,
) {
    use outpost_protocol::chat::{ChatHostRequest, ChatOrigin, DeliverySource, DeliveryState, DeliveryVia};
    use std::os::unix::fs::PermissionsExt;

    // The sender fixture runs the actual stdio MCP tool. Both hosts can emit
    // queued, started and ended before the server finishes a single DB write.
    let adapter = machine_home.join(".outpost/bin/claude-agent-acp");
    std::fs::create_dir_all(adapter.parent().unwrap()).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/acp-agent-fixture.py"),
        &adapter,
    ).unwrap();
    std::fs::set_permissions(&adapter, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/coding-tool-fixture.py"),
        fake_claude,
    ).unwrap();
    std::fs::set_permissions(fake_claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(work_dir.join("capture-input"), "").unwrap();
    std::fs::write(work_dir.join("answer-prompts"), "").unwrap();
    let owner = Owner::local();
    let ctx = outpost_server::sessions::resolve_target(
        &state.deployment, &state.machines, None, &owner, &caller_ref.target_id,
    ).await.unwrap();
    let sessions = &state.chat.sessions_client;
    let link = state.chat.link(&owner, caller_ref).await.unwrap();
    link.ensure(true);
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum PeerStart {
        Stopped,
        StoppedAfterChat,
        Terminal,
        Chat,
    }
    let cases = [
        (PeerStart::Stopped, DeliveryVia::Terminal, "ping-auto-terminal"),
        (PeerStart::StoppedAfterChat, DeliveryVia::Terminal, "ping-stale-chat"),
        (PeerStart::Terminal, DeliveryVia::Terminal, "ping-terminal"),
        (PeerStart::Chat, DeliveryVia::Chat, "ping-chat"),
        (PeerStart::Chat, DeliveryVia::Chat, "crash"),
    ];
    for (i, (start_mode, via, message)) in cases.into_iter().enumerate() {
        let name = format!("peer-{i}");
        let input = serde_json::from_value(json!({
            "name": name, "rootDir": work_dir, "tool": HarnessId::Claude,
            "env": { "PATH": test_path }
        })).unwrap();
        let peer = sessions.create(&ctx, &input, None).await.unwrap();
        if start_mode == PeerStart::StoppedAfterChat {
            // Cache `driver = Some(Chat)`, then stop the peer without refreshing inventory.
            let chat = sessions.chat_attach(&ctx, &peer.id, true).await.unwrap();
            state.chat.refresh_for(&owner).await.unwrap();
            chat.end(None);
            sessions.terminate(&ctx, &peer.id).await.unwrap();
        } else {
            state.chat.refresh_for(&owner).await.unwrap();
        }
        // Deliberately start after refresh to exercise a stale driver in inventory
        // (including Terminal->Chat fallback when a peer is already running in Chat).
        let stream = match start_mode {
            PeerStart::Stopped | PeerStart::StoppedAfterChat => None,
            PeerStart::Terminal => {
                let _ = std::fs::remove_file(work_dir.join("heartbeat.json"));
                let args = outpost_protocol::machine::TerminalStreamArgs {
                    window: None,
                    session: peer.id.clone(),
                    attachment: outpost_protocol::terminal::TerminalAttachment::Control { cols: 80, rows: 24 },
                    start: true,
                    scrollback: None,
                };
                let stream = sessions.attach(&ctx, &args, None).await.unwrap();
                tokio::time::timeout(Duration::from_secs(5), async {
                    while !work_dir.join("heartbeat.json").exists() {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                }).await.unwrap();
                Some(stream)
            }
            PeerStart::Chat => Some(sessions.chat_attach(&ctx, &peer.id, true).await.unwrap()),
        };
        if message == "crash" {
            // Only the recipient should see the fixture's exit command.
            state.chat.call_agent_tool(
                &owner, Some(caller_ref), "message_session",
                json!({ "session": name, "message": message }),
            ).await.unwrap();
        } else {
            let id = format!("delegate-{i}");
            let result = link.request(
                ChatHostRequest::Prompt {
                    id: id.clone(),
                    key: None,
                    origin: ChatOrigin::User,
                    prompt: vec![json!({"type":"text", "text":format!("message {name}: {message}")})],
                    files: vec![],
                },
                id,
                Duration::from_secs(10),
                None,
            ).await;
            assert!(result.ok, "{result:?}");
        }
        let mut rows = vec![];
        for _ in 0..200 {
            rows = state.chat.store.list_deliveries(&owner.user_id).await.unwrap();
            if rows.len() >= 2 * (i + 1) && rows.iter().all(|d| matches!(d.state, DeliveryState::Done | DeliveryState::Failed)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if let Some(stream) = stream {
            stream.end(None);
        }
        sessions.terminate(&ctx, &peer.id).await.unwrap();
        assert_eq!(rows.len(), 2 * (i + 1), "{rows:?} {:?}", link.journal_entries());
        let pair = &rows[2 * i..];
        assert_eq!(pair[0].via, Some(via), "{pair:?}");
        assert_eq!(pair[1].via, Some(DeliveryVia::Chat));
        assert!(matches!(pair[0].source, DeliverySource::Session { reply: false, .. }));
        assert!(matches!(pair[1].source, DeliverySource::Session { reply: true, .. }));
        assert_eq!(pair[1].state, DeliveryState::Done, "{pair:?}");
        let Some(ChatOrigin::Reply { summary, .. }) = &pair[1].origin else {
            panic!("No reply origin in {pair:?}");
        };
        if message == "crash" {
            assert_eq!(pair[0].state, DeliveryState::Failed, "{pair:?}");
            assert!(summary.contains("could not reply"), "{summary}");
            continue;
        }
        assert_eq!(pair[0].state, DeliveryState::Done, "{pair:?}");
        for row in pair {
            if row.via == Some(DeliveryVia::Chat) {
                assert!(row.host.is_some() && row.turn.is_some());
            }
        }
        assert!(summary.contains(&format!("Fixture reply to: {message}")), "{pair:?}");
        if via == DeliveryVia::Terminal {
            // The last receipt is still available if the poller missed the exit.
            let key = outpost_server::chat::hub::prompt_key(&pair[0]);
            let receipts = sessions.deliveries(&ctx, &peer.id, &[key]).await.unwrap();
            assert_eq!(receipts.len(), 1);
            assert_eq!(receipts[0].reply, Some(format!("Fixture reply to: {message}")));
        }
    }

    // `start_session` for a terminal-capable tool also starts it in Terminal.
    let started = state
        .chat
        .call_agent_tool(
            &owner,
            Some(caller_ref),
            "start_session",
            json!({
                "name": "peer-started",
                "tool": "claude",
                "directory": work_dir.to_string_lossy(),
                "message": "ping-start-session"
            }),
        )
        .await
        .unwrap();
    assert_eq!(started["started"], true);
    assert!(
        started["note"].as_str().unwrap().contains("in its own terminal"),
        "{started:?}"
    );
    let started_id = started["id"].as_str().unwrap().to_owned();
    let expected_total = 2 * (cases.len() + 1);
    let mut rows = vec![];
    for _ in 0..200 {
        rows = state.chat.store.list_deliveries(&owner.user_id).await.unwrap();
        if rows.len() >= expected_total
            && rows.iter().all(|d| matches!(d.state, DeliveryState::Done | DeliveryState::Failed))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    sessions.terminate(&ctx, &started_id).await.unwrap();
    assert_eq!(rows.len(), expected_total, "{rows:?}");
    let pair = &rows[expected_total - 2..];
    assert_eq!(pair[0].via, Some(DeliveryVia::Terminal), "{pair:?}");
    assert_eq!(pair[0].state, DeliveryState::Done, "{pair:?}");
    assert_eq!(pair[1].via, Some(DeliveryVia::Chat), "{pair:?}");
    assert_eq!(pair[1].state, DeliveryState::Done, "{pair:?}");
    let Some(ChatOrigin::Reply { summary, .. }) = &pair[1].origin else {
        panic!("No reply origin in {pair:?}");
    };
    assert!(summary.contains("Fixture reply to: ping-start-session"), "{pair:?}");

    sessions.terminate(&ctx, &caller_ref.session_id).await.unwrap();
}

#[tokio::test]
async fn activity_logs_fts5_filtered_sse_and_ssrf_pinned_webhooks() {
    let tmp = TempDir::new().unwrap();
    let deployment = Arc::new(Deployment::open_local(tmp.path().join("local-data"), None, false, None).unwrap());
    let state = AppState::new(AppOptions {
        deployment,
        env: std::env::vars().collect(),
        trust_proxy: TrustProxy::default(),
        multiplex: false,
        client_dir: None,
        start_initial_local_setup: false,
    })
    .await
    .unwrap();
    let (addr, server_handle) = spawn_server(state.clone()).await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let owner = Owner::local();

    // 1) Record diverse events synchronously into `outpost.sqlite:activity_logs`.
    let e1 = state
        .activity
        .record_sync(
            &owner,
            LogInput::info(LogKind::Machine, "added", "Workstation Alpha was added")
                .machine("m-alpha", "Workstation Alpha")
                .detail("region", LogDetailValue::String("us-west".into())),
        )
        .await
        .unwrap();
    let transition = LogInput::info(LogKind::Agent, "status", "Billing API stopped with an error: OOM")
        .level(LogLevel::Error)
        .time("2026-01-01T00:00:00.123Z")
        .machine("m-beta", "GPU Node")
        .session("s-1", "Billing API")
        .detail("state", LogDetailValue::String("error".into()));
    let first = state.activity.record_sync(&owner, transition.clone()).await.unwrap();
    let live = state.activity.subscribe(&owner.user_id);
    let renamed = transition.machine("m-beta", "Renamed");
    let replay = state.activity.record_sync(&owner, renamed).await.unwrap();
    assert_eq!(first.id, replay.id);
    assert!(first.seq.is_some() && replay.seq.is_none());
    assert!(live.is_empty());
    drop(live);
    let e3 = state
        .activity
        .record_sync(
            &owner,
            LogInput::info(LogKind::Webhook, "created", "Webhook Ops & 主机 = 1 was created")
                .detail("webhook", LogDetailValue::String("Ops & 主机 = 1".into())),
        )
        .await
        .unwrap();
    assert!(e3.seq.unwrap() > e1.seq.unwrap());

    // 2) FTS5 trigram search + kind/level/field filters + pagination!
    let fts_page: Value = http
        .get(format!("{base}/api/logs/events?text=Billing"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fts_page["events"].as_array().unwrap().len(), 1);
    assert_eq!(fts_page["events"][0]["level"], "error");

    let field_page: Value = http
        .get(format!(
            "{base}/api/logs/events?field.webhook={}",
            url::form_urlencoded::byte_serialize("Ops & 主机 = 1".as_bytes()).collect::<String>()
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(field_page["events"].as_array().unwrap().len(), 1);
    assert_eq!(field_page["events"][0]["kind"], "webhook");

    let kinds: Value = http
        .get(format!("{base}/api/logs/kinds"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(kinds.as_array().unwrap().len(), 8);

    // 3) Live filtered SSE stream (`/api/logs/stream?kind=machine`).
    let sse_resp = http
        .get(format!("{base}/api/logs/stream?kind=machine"))
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_stream = sse_resp.bytes_stream();

    // Emit one non-matching event (`session`) and one matching event (`machine`).
    state
        .activity
        .record_sync(
            &owner,
            LogInput::info(LogKind::Session, "started", "Should NOT appear on machine SSE"),
        )
        .await
        .unwrap();
    state
        .activity
        .record_sync(
            &owner,
            LogInput::info(LogKind::Machine, "reachable", "Live SSE Machine Event!"),
        )
        .await
        .unwrap();

    let mut sse_buf = String::new();
    let sse_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < sse_deadline && !sse_buf.contains("Live SSE Machine Event!") {
        if let Ok(Some(Ok(chunk))) =
            tokio::time::timeout(Duration::from_secs(1), sse_stream.next()).await
        {
            sse_buf.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    assert!(sse_buf.contains("Live SSE Machine Event!"), "missing SSE event: {sse_buf}");
    assert!(!sse_buf.contains("Should NOT appear"));

    // 4) Local webhook CRUD + masked secret header + live delivery + test endpoint!
    let received: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let recv_c = received.clone();
    let hook_app = Router::new().route(
        "/hook",
        axum_post(move |headers: AxumHeaderMap, body: Bytes| {
            let recv_c = recv_c.clone();
            async move {
                let auth = headers
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let payload: Value = serde_json::from_slice(&body).unwrap();
                recv_c.lock().await.push((auth, payload));
                StatusCode::OK
            }
        }),
    );
    let hook_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let hook_addr = hook_listener.local_addr().unwrap();
    let hook_task = tokio::spawn(async move {
        let _ = axum::serve(hook_listener, hook_app).await;
    });

    let created_wh: Value = http
        .post(format!("{base}/api/webhooks"))
        .header("x-outpost-request", "1")
        .json(&json!({
            "name": "Local Receiver",
            "url": format!("http://{hook_addr}/hook"),
            "headers": [{ "name": "Authorization", "value": "Bearer secret-xyz" }],
            "kinds": ["agent"],
            "level": "info",
            "enabled": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let wh_id = created_wh["id"].as_str().unwrap().to_owned();
    // Secret value must NEVER be echoed back!
    assert!(created_wh["headers"][0].get("value").is_none());

    // Edit keeping the secret header (value omitted).
    let updated_wh: Value = http
        .put(format!("{base}/api/webhooks/{wh_id}"))
        .header("x-outpost-request", "1")
        .json(&json!({
            "name": "Local Receiver",
            "url": format!("http://{hook_addr}/hook"),
            "headers": [{ "name": "Authorization" }],
            "kinds": ["agent"],
            "level": "info",
            "enabled": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_wh["id"], wh_id);

    // Send a test event and confirm the preserved secret header arrived!
    let test_delivery: Value = http
        .post(format!("{base}/api/webhooks/{wh_id}/test"))
        .header("x-outpost-request", "1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(test_delivery["ok"], true);
    assert_eq!(test_delivery["status"], 200);

    // Emit a matching `agent` event and confirm async fan-out delivery!
    state
        .activity
        .record_sync(
            &owner,
            LogInput::info(LogKind::Agent, "status", "Agent finished turn for webhook"),
        )
        .await
        .unwrap();

    for _ in 0..40 {
        if received.lock().await.len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let delivered = received.lock().await.clone();
    assert!(delivered.len() >= 2, "expected test + fan-out webhook deliveries, got {delivered:?}");
    assert!(delivered.iter().all(|(auth, _)| auth == "Bearer secret-xyz"));
    assert!(delivered
        .iter()
        .any(|(_, p)| p["event"]["message"] == "Agent finished turn for webhook"));

    // 5) Hosted SSRF protection: loopback & link-local metadata URLs MUST be blocked!
    let hosted_dep = Arc::new(
        Deployment::open_hosted(
            tmp.path().join("hosted-data"),
            "https://outpost.example.com",
            Some(false),
            Some(None),
            &HashMap::new(),
        )
        .await
        .unwrap(),
    );
    let hosted_bus = Arc::new(outpost_server::activity_bus::ActivityBus::new(
        hosted_dep.db.clone(),
    ));
    let hosted_wh = Webhooks::new(hosted_dep, hosted_bus);
    let hosted_owner = Owner { user_id: "user-1".into(), login_id: "login-1".into() };
    for bad_url in [
        format!("http://{hook_addr}/hook"),
        "http://169.254.169.254/latest/meta-data/".to_owned(),
    ] {
        let created = hosted_wh
            .create(
                &hosted_owner,
                WebhookInput {
                    name: "SSRF Attempt".into(),
                    url: bad_url,
                    headers: vec![WebhookHeaderInput { name: "X-Test".into(), value: Some("1".into()) }],
                    kinds: vec![],
                    level: LogLevel::Info,
                    enabled: true,
                },
            )
            .await
            .unwrap();
        let ev = outpost_protocol::logs::LogEvent {
            seq: None,
            id: "ev-ssrf".into(),
            time: "2026-12-08T00:00:00Z".into(),
            level: LogLevel::Info,
            kind: LogKind::Webhook,
            event_type: "test".into(),
            message: "test".into(),
            machine: None,
            session: None,
            details: Default::default(),
        };
        let res = hosted_wh.test(&hosted_owner, &created.id, ev).await.unwrap();
        assert!(!res.ok);
        assert_eq!(
            res.error.as_deref(),
            Some("Webhooks on this server can only reach public addresses.")
        );
    }

    hook_task.abort();
    state.close().await;
    let _ = server_handle.await;
}

#[tokio::test]
async fn history_status_config_and_hosted_security_boundaries() {
    use axum::body::Body;
    use outpost_server::history::embeddings::{
        EmbeddingDownloadConfig, EmbeddingSourceMode, EMBEDDING_CONFIG_SETTING_KEY,
    };
    use outpost_server::history::{EmbeddingConfigInput, HistoryHub, HistoryHubOptions};
    use outpost_server::machines::Machines;

    let tmp = TempDir::new().unwrap();

    // 1) Local mode HTTP routes: status, config persistence, upload rejection, retry & refresh.
    let local_dep = Arc::new(
        Deployment::open_local(tmp.path().join("local-data"), None, false, None).unwrap(),
    );
    let state = AppState::new(AppOptions {
        deployment: local_dep.clone(),
        env: HashMap::new(),
        trust_proxy: TrustProxy::default(),
        multiplex: false,
        client_dir: None,
        start_initial_local_setup: false,
    })
    .await
    .unwrap();
    let (addr, server_handle) = spawn_server(state.clone()).await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let status: Value = http
        .get(format!("{base}/api/history/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status["mode"], "local");
    assert_eq!(status["canConfigure"], true);
    assert!(status["embedding"]["modelDir"].as_str().is_some());
    assert_eq!(status["embedding"]["config"]["source"], "auto");

    let updated: Value = http
        .put(format!("{base}/api/history/config"))
        .header("x-outpost-request", "1")
        .json(&json!({
            "source": "custom",
            "customEndpoint": "https://hf.internal.example/",
            "proxyUrl": "http://127.0.0.1:7890"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated["embedding"]["config"]["source"], "custom");
    assert_eq!(
        updated["embedding"]["config"]["customEndpoint"],
        "https://hf.internal.example"
    );
    assert_eq!(
        updated["embedding"]["config"]["proxyUrl"],
        "http://127.0.0.1:7890"
    );

    // Persisted in outpost.sqlite settings table.
    let saved_raw = local_dep
        .db
        .get_setting_sync(EMBEDDING_CONFIG_SETTING_KEY)
        .unwrap()
        .unwrap();
    let saved: EmbeddingDownloadConfig = serde_json::from_str(&saved_raw).unwrap();
    assert_eq!(saved.source, EmbeddingSourceMode::Custom);
    assert_eq!(
        saved.custom_endpoint.as_deref(),
        Some("https://hf.internal.example")
    );

    // Bad checksum upload is rejected with 400.
    let bad_upload = http
        .put(format!("{base}/api/history/model-file?file=config.json"))
        .header("x-outpost-request", "1")
        .body("corrupt-data")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_upload.status(), StatusCode::BAD_REQUEST);

    // Retry and refresh endpoints respond 200.
    let retried = http
        .post(format!("{base}/api/history/retry"))
        .header("x-outpost-request", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(retried.status(), StatusCode::OK);
    let refreshed = http
        .post(format!("{base}/api/history/refresh"))
        .header("x-outpost-request", "1")
        .send()
        .await
        .unwrap();
    assert_eq!(refreshed.status(), StatusCode::OK);

    state.close().await;
    let _ = server_handle.await;

    // 2) Hosted mode: allowlisted mirror preset is allowed, custom endpoint / proxy / upload are 403.
    let hosted_dep = Arc::new(
        Deployment::open_hosted(
            tmp.path().join("hosted-data"),
            "https://outpost.example.com",
            Some(false),
            Some(None),
            &HashMap::new(),
        )
        .await
        .unwrap(),
    );
    let hosted_machines = Arc::new(Machines::new(hosted_dep.secret.clone(), None));
    let hosted_hub = HistoryHub::new(
        hosted_dep,
        hosted_machines,
        None,
        HistoryHubOptions { background: false, embedder: None, reader: None },
    );
    let hosted_owner = Owner { user_id: "user-1".into(), login_id: "login-1".into() };

    let hosted_status = hosted_hub.status(&hosted_owner).await.unwrap();
    assert!(!hosted_status.can_configure);

    let mirror_ok = hosted_hub
        .update_embedding_config(
            &hosted_owner,
            EmbeddingConfigInput {
                source: EmbeddingSourceMode::HfMirror,
                custom_endpoint: None,
                proxy_url: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        mirror_ok.embedding.as_ref().unwrap().config.source,
        EmbeddingSourceMode::HfMirror
    );

    let custom_err = hosted_hub
        .update_embedding_config(
            &hosted_owner,
            EmbeddingConfigInput {
                source: EmbeddingSourceMode::Custom,
                custom_endpoint: Some("http://169.254.169.254".into()),
                proxy_url: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(custom_err.status, StatusCode::FORBIDDEN);

    let proxy_err = hosted_hub
        .update_embedding_config(
            &hosted_owner,
            EmbeddingConfigInput {
                source: EmbeddingSourceMode::Auto,
                custom_endpoint: None,
                proxy_url: Some("http://127.0.0.1:7890".into()),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(proxy_err.status, StatusCode::FORBIDDEN);

    let upload_err = hosted_hub
        .install_model_file(&hosted_owner, "config.json".into(), Body::from("x"))
        .await
        .unwrap_err();
    assert_eq!(upload_err.status, StatusCode::FORBIDDEN);

    hosted_hub.close();
}

#[tokio::test]
async fn history_search_respects_message_boundaries_and_budgets() {
    use outpost_protocol::history::{HistoryGroupBy, HistorySort};
    let dir = TempDir::new().unwrap();
    let store = HistoryStore::open(&dir.path().join("history.sqlite"), "secret").unwrap();
    let emb: Arc<dyn Embedder> = Arc::new(FallbackHashEmbedder);
    let machine = HistoryMachine { id: "m".into(), name: "desktop".into(), host: "local".into() };
    let source = HistorySource {
        id: "src".into(),
        home: "/dev".into(),
        tool: HarnessId::Claude,
        native_id: "n".into(),
        path: "/dev/a".into(),
        cwd: "/dev".into(),
        title: "example".into(),
        size: 0,
        modified: "1".into(),
        forked_from: None,
        managed_session_id: None,
    };
    let ids = vec![machine.id.clone()];
    let ingest = |messages, reset| {
        let file = HistoryBatchFile {
            source: source.clone(),
            checkpoint: make_checkpoint("g", 100),
            reset,
            pending: false,
            messages,
        };
        store.ingest_batch(machine.clone(), HistoryBatch { files: vec![file], warnings: vec![] }, true)
    };
    let search = |text: &str, mode, role, sort| {
        store.search(
            &emb,
            HistorySearchInput {
                query: text.into(),
                mode: Some(mode),
                role,
                group_by: Some(HistoryGroupBy::Message),
                sort,
                ..Default::default()
            },
            ids.clone(),
        )
    };
    let now = "2026-12-01T10:00:00Z";
    let prompt = |i, text: &str| make_msg(i, &format!("prompt{i}"), HistoryRole::User, "message", text, now);
    let output =
        |i, text: &str| make_msg(i, &format!("output{i}"), HistoryRole::Tool, "tool_result", text, now);
    let phrase = format!("word-a {} word-b", "long".repeat(60));
    let term = format!("prefix{}tail", "文".repeat(72));
    let text = format!("word-a elsewhere {}{phrase}{}endmark", "x".repeat(1360), " ".repeat(2000));
    let mixed = format!("{}{term}", "文".repeat(338));
    let repeated = "common-needle ".repeat(65000);
    ingest(
        vec![
            prompt(1, &text),
            prompt(2, &mixed),
            prompt(3, &term.replace("tail", "different")),
            prompt(4, "word-a"),
            prompt(5, "word-b"),
            prompt(6, "common-needle"),
            output(7, &repeated),
            prompt(12, "部署"),
            prompt(13, "旧部署"),
            prompt(14, "部署吧"),
            prompt(15, &format!("{}unicode-offset", "ﬃ".repeat(500))),
            prompt(16, &format!("{}accent-offset", "e\u{301}".repeat(800))),
        ],
        true,
    )
    .await
    .unwrap();

    let cjk = search("部署", HistoryMode::Substring, None, None).await.unwrap();
    assert_eq!(cjk["results"].as_array().unwrap().len(), 3);
    let exact = search(&phrase, HistoryMode::Substring, None, None).await.unwrap();
    let hits = exact["results"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "a phrase longer than the overlap must survive a boundary");
    let hit = &hits[0];
    assert!(hit["text"].as_str().unwrap().contains(&phrase));
    let offset = hit["snippetOffset"].as_u64().unwrap() as usize;
    let page =
        store.read_message(hit["cursor"].as_str().unwrap().into(), offset, 700, ids.clone()).await.unwrap();
    assert_eq!(page.page["text"], hit["text"]);
    let words = search("word-a endmark", HistoryMode::Keyword, None, None).await.unwrap();
    assert_eq!(words["results"].as_array().unwrap().len(), 1);
    assert_eq!(words["results"][0]["cursor"], hit["cursor"]);
    let separate = search("word-a 部署", HistoryMode::Keyword, None, None).await.unwrap();
    assert_eq!(separate["results"], json!([]), "never join terms from different turns");
    for (needle, offset) in [("unicode-offset", 400), ("accent-offset", 1500)] {
        let result = search(needle, HistoryMode::Keyword, None, None).await.unwrap();
        assert_eq!(result["results"][0]["snippetOffset"], offset);
        assert!(result["results"][0]["text"].as_str().unwrap().ends_with(needle));
    }
    let token = search(&term, HistoryMode::Mixed, None, None).await.unwrap();
    assert_eq!(token["results"].as_array().unwrap().len(), 1, "check the entire token, not only its prefix");
    let repeated = search("common-needle", HistoryMode::Keyword, None, None).await.unwrap();
    assert_eq!(repeated["results"].as_array().unwrap().len(), 2);
    assert_eq!(repeated["results"][0]["role"], "user");

    let large = format!("{}needle-at-center{}", "a".repeat(5000), "b".repeat(5000));
    ingest(vec![output(8, &large)], true).await.unwrap();
    let lexical =
        search("needle-at-center", HistoryMode::Keyword, Some(HistoryRole::Tool), None).await.unwrap();
    assert_eq!(lexical["results"].as_array().unwrap().len(), 1);
    assert_eq!(store.coverage(ids.clone()).await.unwrap().pending_chunks, 2);
    ingest(vec![prompt(9, &large)], false).await.unwrap();
    let count = store.coverage(ids.clone()).await.unwrap().pending_chunks;
    assert!(count > 2, "shared chunks in a prompt get full semantic coverage");
    let (a, b) =
        tokio::join!(store.embed_pending(&emb, ids.clone(), 32), store.embed_pending(&emb, ids.clone(), 32));
    assert_eq!((a.unwrap() + b.unwrap()) as u64, count);
    assert_eq!(store.coverage(ids.clone()).await.unwrap().pending_chunks, 0);
    ingest(
        vec![
            prompt(10, "same words"),
            make_msg(11, "zz", HistoryRole::User, "message", "same words", "2026-12-01T10:00:00.1Z"),
        ],
        true,
    )
    .await
    .unwrap();
    let newest = search("same words", HistoryMode::Keyword, None, Some(HistorySort::Newest)).await.unwrap();
    assert_eq!(newest["results"][0]["timestamp"], "2026-12-01T10:00:00.1Z");
    let filtered = store
        .search(
            &emb,
            HistorySearchInput {
                query: "same words".into(),
                mode: Some(HistoryMode::Keyword),
                after: Some(now.into()),
                before: Some("2026-12-01T10:00:00.05Z".into()),
                ..Default::default()
            },
            ids.clone(),
        )
        .await
        .unwrap();
    assert_eq!(filtered["results"][0]["timestamp"], now);
    assert_eq!(store.coverage(ids.clone()).await.unwrap().searchable_chunks, 1);
}

#[tokio::test]
async fn history_upgrade_preserves_vectors_cursors_and_machine_scope() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("history.sqlite");
    let store = HistoryStore::open(&path, "secret").unwrap();
    let emb: Arc<dyn Embedder> = Arc::new(FallbackHashEmbedder);
    let machine = HistoryMachine { id: "m".into(), name: "desktop".into(), host: "local".into() };
    let ids = vec![machine.id.clone()];
    let source = HistorySource {
        id: "src".into(),
        home: "/dev".into(),
        tool: HarnessId::Claude,
        native_id: "n".into(),
        path: "/dev/a".into(),
        cwd: "/dev".into(),
        title: "example".into(),
        size: 100,
        modified: "1".into(),
        forked_from: None,
        managed_session_id: None,
    };
    let now = "2026-12-01T10:00:00Z";
    let text = format!("{}center-token{}", "a".repeat(4000), "b".repeat(4000));
    let mut log = make_msg(1, "log", HistoryRole::Tool, "tool_result", &text, now);
    log.truncated = true;
    log.total_chars += 20;
    let prompt = make_msg(2, "prompt", HistoryRole::User, "message", "user first", now);
    let file = HistoryBatchFile {
        source: source.clone(),
        checkpoint: make_checkpoint("g", 100),
        reset: true,
        pending: false,
        messages: vec![log, prompt],
    };
    store.ingest_batch(machine, HistoryBatch { files: vec![file], warnings: vec![] }, true).await.unwrap();
    let query = HistorySearchInput {
        query: "center-token".into(),
        mode: Some(HistoryMode::Keyword),
        ..Default::default()
    };
    let before = store.search(&emb, query.clone(), ids.clone()).await.unwrap();
    let cursor = before["results"][0]["cursor"].as_str().unwrap().to_owned();
    assert_eq!(store.embed_pending(&emb, ids.clone(), 1).await.unwrap(), 1);
    drop(store);

    // Reproduce a v1 index where every passage is in the embedding queue.
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(
            "UPDATE settings SET value='1' WHERE key='schema';
             DROP TRIGGER embedding_inputs_insert;
             DROP TRIGGER embedding_inputs_delete;
             DROP VIEW embedding_inputs;
             DROP TABLE chunk_terms;
             DROP INDEX document_suffix;
             CREATE TEMP TABLE old_vectors AS
             SELECT w.chunk_id, e.embedding FROM embeddings e JOIN embedding_windows w ON w.id=e.chunk_id;
             DELETE FROM embeddings;
             INSERT INTO embeddings SELECT * FROM old_vectors;
             DROP TABLE embedding_windows;
             INSERT OR IGNORE INTO machine_chunks
             SELECT 'm', id, 1, 0, 0 FROM chunks;
             UPDATE machine_chunks SET priority = 0;",
        )
        .unwrap();
        let first: String = conn
            .query_row(
                "SELECT c.text FROM machine_chunks mc JOIN chunks c ON c.id=mc.chunk_id WHERE embedded=1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(first, "user first");
    }
    let store = HistoryStore::open(&path, "secret").unwrap();
    let coverage = store.coverage(ids.clone()).await.unwrap();
    assert_eq!((coverage.embedded_chunks, coverage.pending_chunks), (1, 2));
    assert_eq!(coverage.truncated_messages, 1);
    let other = store.coverage(vec!["other".into()]).await.unwrap();
    assert_eq!((other.searchable_chunks, other.truncated_messages), (0, 0));
    let after = store.search(&emb, query, ids.clone()).await.unwrap();
    assert_eq!(after["results"], before["results"]);
    // Cached vectors without a local model should not block mixed search on a download.
    let idle: Arc<dyn Embedder> =
        PriorityEmbedder::new(dir.path().to_owned(), Some(dir.path().join("empty")));
    let mixed = store
        .search(&idle, HistorySearchInput { query: "user first".into(), ..Default::default() }, ids.clone())
        .await
        .unwrap();
    idle.close();
    assert_eq!(mixed["semanticStatus"], "unavailable");
    assert_eq!(mixed["results"][0]["role"], "user");
    let page = store.read_message(cursor.clone(), text.len(), 50, ids.clone()).await.unwrap();
    assert_eq!(page.native.unwrap().position, 1);
    assert!(store.read_message(cursor, 0, 20, vec!["other".into()]).await.is_err());
    let cp = store.checkpoints("m".into(), vec![source]).await.unwrap();
    assert_eq!(cp[0]["checkpoint"]["offset"], 100);
}

#[tokio::test]
async fn web_history_search_and_context_follow_the_current_machine_scope() {
    use outpost_protocol::target::Target;

    let tmp = TempDir::new().unwrap();
    let dep = Arc::new(Deployment::open_local(tmp.path().to_owned(), None, false, None).unwrap());
    let owner = Owner::local();
    let machine = HistoryMachine { id: "m-web".into(), name: "Lab".into(), host: "lab".into() };
    dep.db
        .add_target(
            owner.user_id.clone(),
            Target::Outbound {
                id: machine.id.clone(),
                name: machine.name.clone(),
                created_at: "2026-12-01T00:00:00Z".into(),
                environment: None,
            },
        )
        .await
        .unwrap();
    let store = HistoryStore::open(&tmp.path().join("history.sqlite"), "seed").unwrap();
    let ts = "2026-12-01T12:00:00Z";
    let log = format!("{}构建完成，最终版本 v42", "正在编译。\n".repeat(1000));
    let file = HistoryBatchFile {
        source: HistorySource {
            id: "src-web".into(),
            home: "/dev".into(),
            tool: HarnessId::Codex,
            native_id: "run42".into(),
            path: "/dev/run42.jsonl".into(),
            cwd: "/dev/code".into(),
            title: "Web release".into(),
            size: 20_000,
            modified: "1".into(),
            forked_from: None,
            managed_session_id: Some("release".into()),
        },
        checkpoint: make_checkpoint("g", 20_000),
        reset: true,
        pending: false,
        messages: vec![
            make_msg(0, "a", HistoryRole::User, "message", "开始吧", ts),
            make_msg(1, "b", HistoryRole::Tool, "tool_result", &log, ts),
            make_msg(2, "c", HistoryRole::Assistant, "message", "发布成功", ts),
        ],
    };
    store
        .ingest_batch(machine.clone(), HistoryBatch { files: vec![file], warnings: vec![] }, true)
        .await
        .unwrap();
    drop(store);

    let state = AppState::new(AppOptions {
        deployment: dep.clone(),
        env: HashMap::new(),
        trust_proxy: TrustProxy::default(),
        multiplex: false,
        client_dir: None,
        start_initial_local_setup: false,
    })
    .await
    .unwrap();
    let (addr, server) = spawn_server(state.clone()).await;
    let base = format!("http://{addr}/api/history");
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let post = |path: &str, args: Value| {
        client.post(format!("{base}/{path}")).header("x-outpost-request", "1").json(&args).send()
    };
    let input = json!({"query":"构建完成","mode":"keyword","role":"tool","machine":"m-web"});
    let unguarded = client.post(format!("{base}/search")).json(&input).send().await.unwrap();
    assert_eq!(unguarded.status(), StatusCode::FORBIDDEN);
    let response = post("search", input).await.unwrap().error_for_status().unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let results: Value = response.json().await.unwrap();
    let hit = &results["results"][0];
    assert_eq!(hit["title"], "Web release");
    assert_eq!(hit["matchType"], "text");
    assert_eq!(hit["outpostSessionId"], "release");
    assert!(hit["snippetOffset"].as_u64().unwrap() > 0);
    let anchor = json!({"cursor":hit["cursor"],"maxChars":500});
    let ctx: Value =
        post("context", anchor.clone()).await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(ctx["messages"][0]["text"], "开始吧");
    assert_eq!(ctx["messages"][1]["cursor"], hit["cursor"]);
    assert_eq!(ctx["messages"][1]["truncated"], true);
    assert_eq!(ctx["messages"][2]["text"], "发布成功");
    let page = json!({"cursor":hit["cursor"],"offset":hit["snippetOffset"]});
    let message: Value =
        post("message", page.clone()).await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(message["text"], hit["text"]);
    assert_eq!(post("context", json!({"cursor":"forged"})).await.unwrap().status(), StatusCode::BAD_REQUEST);
    dep.db.remove_target(owner.user_id, machine.id).await.unwrap();
    assert_eq!(post("context", anchor).await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(post("message", page).await.unwrap().status(), StatusCode::NOT_FOUND);
    let empty: Value = post("search", json!({"query":"构建完成"})).await.unwrap().json().await.unwrap();
    assert_eq!(empty["results"], json!([]));
    state.close().await;
    server.await.unwrap();
}

#[tokio::test]
async fn session_templates_web_and_desktop_api_round_trip() {
    let tmp = TempDir::new().unwrap();
    let dep = Arc::new(Deployment::open_local(tmp.path().join("local-data"), None, false, None).unwrap());
    let state = AppState::new(AppOptions {
        deployment: dep.clone(),
        env: HashMap::new(),
        trust_proxy: TrustProxy::default(),
        multiplex: false,
        client_dir: None,
        start_initial_local_setup: false,
    })
    .await
    .unwrap();
    let (addr, server) = spawn_server(state.clone()).await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1. Web CRUD + auto-resolved variable metadata
    let initial: Value = http
        .get(format!("{base}/api/templates"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(initial, json!([]));

    let created_res = http
        .post(format!("{base}/api/templates"))
        .header("x-outpost-request", "1")
        .json(&json!({
            "name": "Feature workflow",
            "description": "Liquid parameterized template",
            "fields": {
                "sessionName": "{{ name | upcase | truncate: 10 }}",
                "tool": "codex",
                "rootDir": "~/dev/{{ repo | kebabCase }}",
                "instructions": "Work on {{ name }} in {{ repo }}",
                "model": "gpt-5",
                "contextWindow": "{{ ctx | default: '500k' }}",
                "reasoningEffort": "high",
                "mode": "",
                "mcpServers": "{\"docs\":{\"type\":\"http\",\"url\":\"https://{{ env }}.example.com/mcp\"}}",
                "args": "--verbose",
                "env": [{ "name": "{{ env | constantCase }}_KEY", "value": "{{ token }}" }]
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(created_res.status(), StatusCode::CREATED);
    let created: Value = created_res.json().await.unwrap();
    let tpl_id = created["id"].as_str().unwrap().to_owned();
    assert_eq!(created["variables"], json!(["name", "repo", "ctx", "env", "token"]));

    // Duplicate name rejected with 409 + field "name"
    let dup = http
        .post(format!("{base}/api/templates"))
        .header("x-outpost-request", "1")
        .json(&json!({ "name": "feature workflow", "description": "", "fields": {} }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup.status(), StatusCode::CONFLICT);
    let dup_body: Value = dup.json().await.unwrap();
    assert_eq!(dup_body["field"], "name");

    // PATCH updates fields and recomputes variable metadata
    let updated: Value = http
        .patch(format!("{base}/api/templates/{tpl_id}"))
        .header("x-outpost-request", "1")
        .json(&json!({
            "name": "Feature workflow v2",
            "description": "Updated",
            "fields": {
                "sessionName": "{{ name | pascalCase }}",
                "tool": "claude",
                "rootDir": "~/dev/outpost",
                "instructions": "",
                "model": "",
                "contextWindow": "",
                "reasoningEffort": "",
                "mode": "",
                "mcpServers": "",
                "args": "",
                "env": []
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated["name"], "Feature workflow v2");
    assert_eq!(updated["variables"], json!(["name"]));

    // 2. Desktop /api/desktop/templates (PKCE login bearer token)
    let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
    let challenge = outpost_server::db::sha256_b64url(verifier.as_bytes());
    let auth_start: Value = http
        .post(format!("{base}/api/desktop/authorizations"))
        .header("x-outpost-request", "1")
        .json(&json!({ "challenge": challenge, "state": verifier }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let auth_id = auth_start["requestId"].as_str().unwrap();
    let approved: Value = http
        .post(format!("{base}/api/desktop/authorizations/{auth_id}"))
        .header("x-outpost-request", "1")
        .json(&json!({ "allow": true, "accountId": "local" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let callback = approved["callback"].as_str().unwrap();
    let code = callback.rsplit('/').next().unwrap().to_owned();
    let token_resp: Value = http
        .post(format!("{base}/api/desktop/token"))
        .header("x-outpost-request", "1")
        .json(&json!({
            "code": code,
            "verifier": verifier,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let bearer = format!("Bearer {}", token_resp["token"].as_str().unwrap());

    let desktop_list: Value = http
        .get(format!("{base}/api/desktop/templates"))
        .header("authorization", &bearer)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(desktop_list["templates"].as_array().unwrap().len(), 1);
    assert_eq!(desktop_list["templates"][0]["id"], tpl_id);

    let desktop_saved: Value = http
        .post(format!("{base}/api/desktop/templates"))
        .header("authorization", &bearer)
        .header("x-outpost-request", "1")
        .json(&json!({
            "name": "Desktop static",
            "description": "Saved from native terminal",
            "fields": {
                "sessionName": "Quick fix",
                "tool": "codex",
                "rootDir": "~/dev/app",
                "instructions": "",
                "model": "",
                "contextWindow": "",
                "reasoningEffort": "",
                "mode": "",
                "mcpServers": "",
                "args": "",
                "env": []
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(desktop_saved["variables"], json!([]));
    let desktop_id = desktop_saved["id"].as_str().unwrap().to_owned();

    // 3. Delete both via Web API
    for id in [tpl_id, desktop_id] {
        let del = http
            .delete(format!("{base}/api/templates/{id}"))
            .header("x-outpost-request", "1")
            .send()
            .await
            .unwrap();
        assert_eq!(del.status(), StatusCode::NO_CONTENT);
    }
    let after: Value = http
        .get(format!("{base}/api/templates"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after, json!([]));

    state.close().await;
    server.await.unwrap();
}
