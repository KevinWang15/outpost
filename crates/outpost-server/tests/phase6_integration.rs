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
    assert_eq!(cancelled["cancelled"], true);

    #[cfg(unix)]
    verify_session_messaging(&state, &caller_ref, &machine_home, &work_dir, &fake_claude, &test_path).await;

    let _ = ws_tx.close().await;
    let _ = connect_child.kill().await;
    state.close().await;
    let _ = server_handle.await;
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
    let cases = [
        (DeliveryVia::Chat, "ping-chat"),
        (DeliveryVia::Terminal, "ping-terminal"),
        (DeliveryVia::Chat, "crash"),
    ];
    for (i, (via, message)) in cases.into_iter().enumerate() {
        let name = format!("peer-{i}");
        let input = serde_json::from_value(json!({
            "name": name, "rootDir": work_dir, "tool": HarnessId::Claude,
            "env": { "PATH": test_path }
        })).unwrap();
        let peer = sessions.create(&ctx, &input, None).await.unwrap();
        state.chat.refresh_for(&owner).await.unwrap();
        // Deliberately start after refresh to exercise a stale driver in inventory.
        let terminal = if via == DeliveryVia::Terminal {
            let stream = sessions.attach(&ctx, &peer.id, 80, 24, true, None, None).await.unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                while !work_dir.join("heartbeat.json").exists() {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            }).await.unwrap();
            Some(stream)
        } else {
            None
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
        if let Some(stream) = terminal {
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
    let _e2 = state
        .activity
        .record_sync(
            &owner,
            LogInput::info(LogKind::Agent, "status", "Billing API stopped with an error: OOM")
                .level(LogLevel::Error)
                .machine("m-beta", "GPU Node")
                .session("s-1", "Billing API")
                .detail("state", LogDetailValue::String("error".into())),
        )
        .await
        .unwrap();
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
