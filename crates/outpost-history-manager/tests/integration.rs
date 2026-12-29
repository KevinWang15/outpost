use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures_util::future::BoxFuture;
use outpost_history_manager::db::{gc_and_vacuum, open_readwrite};
use outpost_history_manager::deleter::{
    execute_delete, preview_delete, preview_item, run_scan, ManagerConfig,
};
use outpost_history_manager::model::{DeleteRequest, IndexStatus};
use outpost_history_manager::scanner::{machine_source_id, sha256_hex};
use outpost_history_manager::server::{build_router, AppState};
use outpost_protocol::harness::HarnessId;
use outpost_protocol::history::{
    HistoryBatch, HistoryBatchFile, HistoryCheckpoint, HistoryMachine, HistoryMessage,
    HistoryMode, HistoryRole, HistorySearchInput, HistorySource,
};
use outpost_server::error::ServerResult;
use outpost_server::history::embeddings::{EmbedKind, EmbedPriority, Embedder, EMBEDDING_DIM};
use outpost_server::history::store::HistoryStore;
use rusqlite::Connection;
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tower::ServiceExt;

/// Deterministic unit-normalized embedder for offline integration testing of real `sqlite-vec` KNN.
struct DeterministicEmbedder;

impl DeterministicEmbedder {
    fn encode(text: &str) -> [f32; EMBEDDING_DIM] {
        let mut vec = [0.0f32; EMBEDDING_DIM];
        let lower = text.to_lowercase();
        // Distinct basis dimensions for our test topics so cosine similarity cleanly separates them.
        if lower.contains("nebula") {
            vec[0] = 1.0;
        }
        if lower.contains("glacier") {
            vec[1] = 1.0;
        }
        if lower.contains("shared-beacon") {
            vec[2] = 1.0;
        }
        if lower.contains("orphan-comet") {
            vec[3] = 1.0;
        }
        if lower.contains("antigravity-quasar") {
            vec[4] = 1.0;
        }
        // Fallback small hash projection so zero vectors never happen.
        let h = sha256_hex(lower.as_bytes());
        let bucket = usize::from(h.as_bytes()[0]) % (EMBEDDING_DIM - 10) + 10;
        vec[bucket] += 0.1;
        let norm: f32 = vec.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
        for v in &mut vec {
            *v /= norm;
        }
        vec
    }
}

impl Embedder for DeterministicEmbedder {
    fn embed_batch(
        &self,
        _kind: EmbedKind,
        _priority: EmbedPriority,
        texts: Vec<String>,
    ) -> BoxFuture<'static, ServerResult<Vec<[f32; EMBEDDING_DIM]>>> {
        Box::pin(async move { Ok(texts.iter().map(|t| Self::encode(t)).collect()) })
    }
}

fn make_codex_file(path: &Path, session_id: &str, cwd: &str, user_text: &str) -> (u64, String) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let content = format!(
        concat!(
            "{{\"timestamp\":\"2026-12-01T10:00:00Z\",\"type\":\"session_meta\",\"payload\":{{\"id\":\"{}\",\"timestamp\":\"2026-12-01T10:00:00Z\",\"cwd\":\"{}\"}}}}\n",
            "{{\"timestamp\":\"2026-12-01T10:00:05Z\",\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"{}\"}}]}}}}\n"
        ),
        session_id, cwd, user_text
    );
    fs::write(path, &content).unwrap();
    let meta = fs::symlink_metadata(path).unwrap();
    let modified = outpost_machine::stores::file_mtime_ns(&meta);
    (meta.len(), modified)
}

fn make_opencode_db(db_path: &Path) {
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        r#"
        PRAGMA foreign_keys = ON;
        CREATE TABLE project (id TEXT PRIMARY KEY, worktree TEXT NOT NULL, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL);
        CREATE TABLE session (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL REFERENCES project(id) ON DELETE CASCADE,
            parent_id TEXT,
            directory TEXT NOT NULL,
            title TEXT NOT NULL,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL
        );
        CREATE TABLE message (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            data TEXT NOT NULL
        );
        CREATE TABLE part (
            id TEXT PRIMARY KEY,
            message_id TEXT NOT NULL REFERENCES message(id) ON DELETE CASCADE,
            session_id TEXT NOT NULL,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            data TEXT NOT NULL
        );
        INSERT INTO project VALUES ('proj_1', '/work', 1700000000000, 1700000000000);
        INSERT INTO session VALUES ('ses_keep0001', 'proj_1', NULL, '/work/keep', 'Keep OpenCode', 1700000000000, 1700000005000);
        INSERT INTO session VALUES ('ses_drop0002', 'proj_1', NULL, '/work/drop', 'Drop OpenCode', 1700000000000, 1700000009000);
        INSERT INTO message VALUES ('msg_1', 'ses_keep0001', 1700000001000, 1700000001000, '{"role":"user"}');
        INSERT INTO part VALUES ('prt_1', 'msg_1', 'ses_keep0001', 1700000001000, 1700000001000, '{"type":"text","text":"Keep this OpenCode session"}');
        INSERT INTO message VALUES ('msg_2', 'ses_drop0002', 1700000002000, 1700000002000, '{"role":"user"}');
        INSERT INTO part VALUES ('prt_2', 'msg_2', 'ses_drop0002', 1700000002000, 1700000002000, '{"type":"text","text":"Delete this bloated OpenCode session"}');
        "#,
    )
    .unwrap();
}

fn hist_msg(pos: u64, identity: &str, role: HistoryRole, text: &str) -> HistoryMessage {
    HistoryMessage {
        position: pos,
        identity: identity.to_owned(),
        role,
        kind: "message".to_owned(),
        text: text.to_owned(),
        timestamp: Some("2026-12-01T10:00:05Z".to_owned()),
        turn_id: None,
        truncated: false,
        total_chars: text.chars().count() as u64,
        content_hash: sha256_hex(text.as_bytes()),
    }
}

fn make_checkpoint(size: u64, modified: &str, generation: &str) -> HistoryCheckpoint {
    HistoryCheckpoint {
        offset: size,
        size,
        source_size: size,
        modified: modified.to_owned(),
        generation: generation.to_owned(),
        prefix: "p".to_owned(),
        prefix_size: 1,
        tail: "t".to_owned(),
        tail_size: 1,
        identity: None,
    }
}

/// Env vars are process-global, so run the filesystem+env tests sequentially inside one test.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn full_lifecycle_disk_and_semantic_db_deletion_and_http_api() {
    let _env_guard = ENV_LOCK.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    let codex_home = root.join(".codex");
    let claude_home = root.join(".claude");
    let agy_home = root.join(".gemini");
    let dsh_home = root.join(".dsh");
    let kimi_home = root.join(".kimi-code");
    let pi_home = root.join(".pi/agent");
    let opencode_db = root.join(".local/share/opencode/opencode.db");
    let data_dir = root.join(".outpost");
    fs::create_dir_all(&data_dir).unwrap();

    // Point harness env vars into our isolated temp directory.
    // SAFETY: single test function in this test binary.
    unsafe {
        std::env::set_var("CODEX_HOME", &codex_home);
        std::env::set_var("CLAUDE_CONFIG_DIR", &claude_home);
        std::env::set_var("ANTIGRAVITY_GEMINI_DIR", &agy_home);
        std::env::set_var("DSH_HOME", &dsh_home);
        std::env::set_var("KIMI_CODE_HOME", &kimi_home);
        std::env::set_var("PI_CODING_AGENT_DIR", &pi_home);
        std::env::set_var("OPENCODE_DB", &opencode_db);
    }

    // 1. Create disk transcripts across multiple harnesses.
    let codex_keep_path = codex_home.join("sessions/2026/12/01/rollout-keep.jsonl");
    let (keep_sz, keep_mod) = make_codex_file(
        &codex_keep_path,
        "019d0000-0000-7000-8000-000000000001",
        "/work/keep",
        "Investigate glacier architecture",
    );

    let codex_drop_path = codex_home.join("sessions/2026/12/02/rollout-drop.jsonl");
    let (drop_sz, drop_mod) = make_codex_file(
        &codex_drop_path,
        "019d0000-0000-7000-8000-000000000002",
        "/work/drop",
        "Discard nebula scratch experiment",
    );

    let codex_unindexed_path = codex_home.join("sessions/2026/12/03/rollout-unindexed.jsonl");
    let _ = make_codex_file(
        &codex_unindexed_path,
        "019d0000-0000-7000-8000-000000000003",
        "/work/new",
        "Brand new unindexed conversation",
    );

    // Antigravity: BOTH transcript_full.jsonl and fallback transcript.jsonl!
    let agy_uuid = "11111111-2222-3333-4444-555555555555";
    let agy_logs = agy_home.join(format!("antigravity-cli/brain/{agy_uuid}/.system_generated/logs"));
    fs::create_dir_all(&agy_logs).unwrap();
    let agy_full = agy_logs.join("transcript_full.jsonl");
    let agy_fallback = agy_logs.join("transcript.jsonl");
    fs::write(
        &agy_full,
        "{\"type\":\"USER_INPUT\",\"content\":\"antigravity-quasar full transcript\",\"cwd\":\"/work/agy\",\"created_at\":\"2026-12-01 10:00:00Z\"}\n",
    )
    .unwrap();
    fs::write(
        &agy_fallback,
        "{\"type\":\"USER_INPUT\",\"content\":\"antigravity-quasar compact fallback\",\"cwd\":\"/work/agy\",\"created_at\":\"2026-12-01 10:00:00Z\"}\n",
    )
    .unwrap();
    let agy_meta = fs::symlink_metadata(&agy_full).unwrap();
    let agy_sz = agy_meta.len();
    let agy_mod = outpost_machine::stores::file_mtime_ns(&agy_meta);

    // DeepSeek: older generation + newer generation!
    let dsh_sess = dsh_home.join("sessions/proj-a/sess-dsh-1");
    fs::create_dir_all(&dsh_sess).unwrap();
    let dsh_old = dsh_sess.join("session.jsonl");
    let dsh_new = dsh_sess.join("session.v1.jsonl");
    fs::write(
        &dsh_old,
        "{\"type\":\"session\",\"id\":\"sess-dsh-1\",\"version\":1,\"cwd\":\"/work/dsh\"}\n",
    )
    .unwrap();
    fs::write(
        &dsh_new,
        "{\"type\":\"session\",\"id\":\"sess-dsh-1\",\"version\":2,\"cwd\":\"/work/dsh\"}\n{\"type\":\"user/message\",\"data\":{\"content\":\"deepseek v1 prompt\"}}\n",
    )
    .unwrap();

    // OpenCode SQLite DB with 2 sessions.
    make_opencode_db(&opencode_db);

    // 2. Seed a REAL Outpost `history.sqlite` via `HistoryStore`, including embeddings & a DB-only orphan!
    let history_db_path = data_dir.join("history.sqlite");
    let store = HistoryStore::open(&history_db_path, "test-secret").unwrap();
    let machine = HistoryMachine {
        id: "local-node-1".to_owned(),
        name: "This computer".to_owned(),
        host: "localhost".to_owned(),
    };

    let keep_src_id = machine_source_id(
        "codex",
        &codex_home.to_string_lossy(),
        &codex_keep_path.to_string_lossy(),
    );
    let drop_src_id = machine_source_id(
        "codex",
        &codex_home.to_string_lossy(),
        &codex_drop_path.to_string_lossy(),
    );
    let agy_src_id = machine_source_id(
        "antigravity",
        &agy_home.to_string_lossy(),
        &agy_full.to_string_lossy(),
    );
    let orphan_path = codex_home.join("sessions/2026/11/01/rollout-gone.jsonl");
    let orphan_src_id = machine_source_id(
        "codex",
        &codex_home.to_string_lossy(),
        &orphan_path.to_string_lossy(),
    );

    let shared_text = "shared-beacon common prompt duplicated across two conversations";

    store
        .ingest_batch(
            machine.clone(),
            HistoryBatch {
                files: vec![
                    HistoryBatchFile {
                        source: HistorySource {
                            id: keep_src_id.clone(),
                            tool: HarnessId::Codex,
                            native_id: "019d0000-0000-7000-8000-000000000001".to_owned(),
                            home: codex_home.to_string_lossy().into_owned(),
                            path: codex_keep_path.to_string_lossy().into_owned(),
                            title: "Keep Codex".to_owned(),
                            cwd: "/work/keep".to_owned(),
                            size: keep_sz,
                            modified: keep_mod.clone(),
                            forked_from: None,
                            managed_session_id: None,
                        },
                        checkpoint: make_checkpoint(keep_sz, &keep_mod, "g-keep"),
                        reset: true,
                        messages: vec![
                            hist_msg(0, "id-keep-1", HistoryRole::User, "glacier unique surviving message"),
                            hist_msg(100, "id-shared", HistoryRole::Assistant, shared_text),
                        ],
                        pending: false,
                    },
                    HistoryBatchFile {
                        source: HistorySource {
                            id: drop_src_id.clone(),
                            tool: HarnessId::Codex,
                            native_id: "019d0000-0000-7000-8000-000000000002".to_owned(),
                            home: codex_home.to_string_lossy().into_owned(),
                            path: codex_drop_path.to_string_lossy().into_owned(),
                            title: "Drop Codex".to_owned(),
                            cwd: "/work/drop".to_owned(),
                            size: drop_sz,
                            modified: drop_mod.clone(),
                            forked_from: None,
                            managed_session_id: None,
                        },
                        checkpoint: make_checkpoint(drop_sz, &drop_mod, "g-drop"),
                        reset: true,
                        messages: vec![
                            hist_msg(0, "id-drop-1", HistoryRole::User, "nebula disposable bloated message"),
                            hist_msg(100, "id-shared", HistoryRole::Assistant, shared_text),
                        ],
                        pending: false,
                    },
                    HistoryBatchFile {
                        source: HistorySource {
                            id: agy_src_id.clone(),
                            tool: HarnessId::Antigravity,
                            native_id: agy_uuid.to_owned(),
                            home: agy_home.to_string_lossy().into_owned(),
                            path: agy_full.to_string_lossy().into_owned(),
                            title: "Antigravity Session".to_owned(),
                            cwd: "/work/agy".to_owned(),
                            size: agy_sz,
                            modified: agy_mod.clone(),
                            forked_from: None,
                            managed_session_id: None,
                        },
                        checkpoint: make_checkpoint(agy_sz, &agy_mod, "g-agy"),
                        reset: true,
                        messages: vec![hist_msg(
                            0,
                            "id-agy-1",
                            HistoryRole::User,
                            "antigravity-quasar full transcript",
                        )],
                        pending: false,
                    },
                    HistoryBatchFile {
                        source: HistorySource {
                            id: orphan_src_id.clone(),
                            tool: HarnessId::Codex,
                            native_id: "019d0000-0000-7000-8000-000000000099".to_owned(),
                            home: codex_home.to_string_lossy().into_owned(),
                            path: orphan_path.to_string_lossy().into_owned(),
                            title: "Orphan Codex".to_owned(),
                            cwd: "/work/gone".to_owned(),
                            size: 123,
                            modified: "1000".to_owned(),
                            forked_from: None,
                            managed_session_id: None,
                        },
                        checkpoint: make_checkpoint(123, "1000", "g-orphan"),
                        reset: true,
                        messages: vec![hist_msg(
                            0,
                            "id-orphan-1",
                            HistoryRole::User,
                            "orphan-comet already deleted from disk",
                        )],
                        pending: false,
                    },
                ],
                warnings: Vec::new(),
            },
            true,
        )
        .await
        .unwrap();

    let embedder: Arc<dyn Embedder> = Arc::new(DeterministicEmbedder);
    let embedded = store
        .embed_pending(&embedder, vec![machine.id.clone()], 100)
        .await
        .unwrap();
    assert_eq!(embedded, 5, "5 unique chunks should be embedded");
    drop(store);

    // 3. Run scan and verify filesystem tree + semantic DB matching.
    let cfg = ManagerConfig {
        data_dir: data_dir.clone(),
        state_dir: data_dir.clone(),
        history_db: Some(history_db_path.clone()),
        machine_id: None,
    };
    let snap = run_scan(&cfg);
    assert!(snap.report.database.available);
    assert_eq!(snap.report.database.total_sources, 4);
    assert_eq!(snap.report.database.total_embeddings, 5);
    assert_eq!(snap.report.database.embedded_chunks, 5);
    assert_eq!(snap.report.summary.db_orphan_count, 1);

    // Ensure filesystem_tree and db_only_tree directory IDs never collide for the same store root!
    let fs_root_ids: std::collections::HashSet<&str> = snap
        .report
        .filesystem_tree
        .iter()
        .map(|n| n.id.as_str())
        .collect();
    let db_root_ids: std::collections::HashSet<&str> = snap
        .report
        .db_only_tree
        .iter()
        .map(|n| n.id.as_str())
        .collect();
    assert!(
        fs_root_ids.is_disjoint(&db_root_ids),
        "filesystem_tree and db_only_tree node IDs must not collide: fs={fs_root_ids:?} db={db_root_ids:?}"
    );

    let keep_item_id = format!("disk:{keep_src_id}");
    let drop_item_id = format!("disk:{drop_src_id}");
    let agy_item_id = format!("disk:{agy_src_id}");
    let unindexed_src_id = machine_source_id(
        "codex",
        &codex_home.to_string_lossy(),
        &codex_unindexed_path.to_string_lossy(),
    );
    let unindexed_item_id = format!("disk:{unindexed_src_id}");
    let dsh_src_id = machine_source_id(
        "deepseek",
        &dsh_home.to_string_lossy(),
        &dsh_new.to_string_lossy(),
    );
    let dsh_item_id = format!("disk:{dsh_src_id}");
    let oc_drop_vpath = opencode_db.join("ses_drop0002").to_string_lossy().into_owned();
    let oc_drop_item_id = format!(
        "disk:{}",
        machine_source_id("opencode", &opencode_db.to_string_lossy(), &oc_drop_vpath)
    );
    let orphan_item = snap
        .items_by_id
        .values()
        .find(|i| i.index_status == IndexStatus::DbOrphan)
        .expect("orphan item present")
        .clone();

    assert_eq!(snap.items_by_id[&keep_item_id].index_status, IndexStatus::Indexed);
    assert_eq!(snap.items_by_id[&drop_item_id].index_status, IndexStatus::Indexed);
    assert_eq!(snap.items_by_id[&agy_item_id].index_status, IndexStatus::Indexed);
    assert_eq!(snap.items_by_id[&unindexed_item_id].index_status, IndexStatus::NotIndexed);

    // Verify fallback detection for Antigravity & DeepSeek!
    assert_eq!(snap.items_by_id[&agy_item_id].fallback_files.len(), 1);
    assert_eq!(
        snap.items_by_id[&agy_item_id].fallback_files[0].path,
        agy_fallback.to_string_lossy()
    );
    assert_eq!(snap.items_by_id[&dsh_item_id].fallback_files.len(), 1);
    assert_eq!(
        snap.items_by_id[&dsh_item_id].fallback_files[0].path,
        dsh_old.to_string_lossy()
    );

    // Verify preview works for both DB-indexed and disk-only items.
    let p_db = preview_item(&snap, &drop_item_id).unwrap();
    assert_eq!(p_db.source, "history.sqlite");
    assert!(p_db.snippets.iter().any(|s| s.text.contains("nebula")));
    let p_disk = preview_item(&snap, &unindexed_item_id).unwrap();
    assert_eq!(p_disk.source, "filesystem");
    assert!(p_disk.snippets.iter().any(|s| s.text.contains("unindexed")));

    // Verify FTS5 content recall finds conversations by message body, not just path/title!
    let content_recall = outpost_history_manager::deleter::search_items_content(
        &snap,
        "nebula disposable",
        "conversation",
        true,
        true,
    )
    .unwrap();
    assert!(content_recall.db_searched);
    assert_eq!(content_recall.total_matched_items, 1);
    assert_eq!(content_recall.hits[0].item_id, drop_item_id);
    assert_eq!(content_recall.hits[0].user_hit_count, 1);
    assert!(content_recall.hits[0]
        .snippet
        .as_deref()
        .is_some_and(|s| s.contains("nebula")));

    // Verify Find Related works cleanly.
    let rel = outpost_history_manager::deleter::find_related_items(&snap, &keep_item_id).unwrap();
    assert_eq!(rel.anchor_item_id, keep_item_id);
    assert!(!rel.lineage_and_session.is_empty());

    // 4. Dry-run preview of deleting: drop Codex, Antigravity (+fallback), DeepSeek (+older gen),
    //    OpenCode ses_drop0002, and DB orphan.
    let del_req = DeleteRequest {
        item_ids: vec![
            drop_item_id.clone(),
            agy_item_id.clone(),
            dsh_item_id.clone(),
            oc_drop_item_id.clone(),
            orphan_item.id.clone(),
        ],
        delete_filesystem: true,
        delete_database: true,
        vacuum_db: true,
    };

    let preview = preview_delete(&snap, &del_req).unwrap();
    // 3 primary files (codex drop, agy full, dsh v1) + 2 fallback files (agy compact, dsh old) = 5 files
    assert_eq!(preview.files_to_delete.len(), 5);
    assert_eq!(preview.opencode_sessions.len(), 1);
    assert_eq!(preview.db_sources_to_delete, 3); // drop codex + agy + orphan
    assert_eq!(preview.db_exclusive_documents, 3); // nebula + agy + orphan
    assert_eq!(preview.db_shared_documents_preserved, 1); // shared-beacon preserved!
    assert_eq!(preview.db_exclusive_chunks, 3);
    assert_eq!(preview.db_shared_chunks_preserved, 1);
    assert_eq!(preview.db_exclusive_vectors, 3);

    // 5. Execute deletion!
    let report = execute_delete(&snap, &del_req).unwrap();
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);
    assert_eq!(report.deleted_files, 3);
    assert_eq!(report.deleted_fallback_files, 2);
    assert_eq!(report.opencode_sessions_deleted, 1);
    assert_eq!(report.db_sources_deleted, 3);
    assert_eq!(report.db_documents_deleted, 3);
    assert_eq!(report.db_chunks_deleted, 3);
    assert_eq!(report.db_vectors_deleted, 3);
    assert!(report.db_vacuumed);

    // Filesystem assertions: deleted + fallbacks are gone; kept files remain!
    assert!(!codex_drop_path.exists());
    assert!(!agy_full.exists());
    assert!(!agy_fallback.exists());
    assert!(!dsh_new.exists());
    assert!(!dsh_old.exists());
    assert!(codex_keep_path.exists());
    assert!(codex_unindexed_path.exists());

    // OpenCode SQLite assertions: ses_drop0002 & its messages/parts gone; ses_keep0001 intact!
    {
        let oc = Connection::open(&opencode_db).unwrap();
        let remaining_sessions: Vec<String> = oc
            .prepare("SELECT id FROM session")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(remaining_sessions, vec!["ses_keep0001"]);
        let remaining_parts: i64 = oc
            .query_row("SELECT COUNT(*) FROM part", [], |r| r.get(0))
            .unwrap();
        assert_eq!(remaining_parts, 1);
    }

    // 6. Verify SQLite FTS5 integrity & zero orphans directly in history.sqlite!
    {
        let conn = open_readwrite(&history_db_path).unwrap();
        conn.execute(
            "INSERT INTO chunks_fts(chunks_fts) VALUES('integrity-check')",
            [],
        )
        .expect("FTS5 integrity-check MUST pass after delete");
        let docs: i64 = conn
            .query_row("SELECT COUNT(*) FROM documents", [], |r| r.get(0))
            .unwrap();
        let chunks: i64 = conn
            .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))
            .unwrap();
        let windows: i64 = conn
            .query_row("SELECT COUNT(*) FROM embedding_windows", [], |r| r.get(0))
            .unwrap();
        let vecs: i64 = conn
            .query_row("SELECT COUNT(*) FROM embeddings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(docs, 2); // glacier + shared-beacon
        assert_eq!(chunks, 2);
        assert_eq!(windows, 2);
        assert_eq!(vecs, 2);
    }

    // 7. Re-open with REAL Outpost `HistoryStore` and verify keyword + semantic search!
    {
        let store2 = HistoryStore::open(&history_db_path, "test-secret").unwrap();
        let mids = vec![machine.id.clone()];

        // Deleted nebula text must NOT match in keyword OR semantic mode.
        let r_nebula = store2
            .search(
                &embedder,
                HistorySearchInput {
                    query: "nebula".into(),
                    mode: Some(HistoryMode::Mixed),
                    ..Default::default()
                },
                mids.clone(),
            )
            .await
            .unwrap();
        assert_eq!(r_nebula["results"].as_array().unwrap().len(), 0);

        // Surviving glacier text MUST match in semantic mode!
        let r_glacier = store2
            .search(
                &embedder,
                HistorySearchInput {
                    query: "glacier".into(),
                    mode: Some(HistoryMode::Semantic),
                    min_similarity: Some(0.5),
                    ..Default::default()
                },
                mids.clone(),
            )
            .await
            .unwrap();
        assert_eq!(r_glacier["results"].as_array().unwrap().len(), 1);
        assert_eq!(r_glacier["results"][0]["title"], "Keep Codex");

        // Shared beacon MUST still match ONLY the surviving session in both keyword & semantic!
        let r_shared = store2
            .search(
                &embedder,
                HistorySearchInput {
                    query: "shared-beacon".into(),
                    mode: Some(HistoryMode::Semantic),
                    min_similarity: Some(0.5),
                    ..Default::default()
                },
                mids,
            )
            .await
            .unwrap();
        assert_eq!(r_shared["results"].as_array().unwrap().len(), 1);
        assert_eq!(r_shared["results"][0]["title"], "Keep Codex");
    }

    // 8. Verify standalone GC + VACUUM works cleanly.
    let gc = gc_and_vacuum(&history_db_path).unwrap();
    assert_eq!(gc.orphan_documents_deleted, 0);
    assert_eq!(gc.orphan_chunks_deleted, 0);
    assert!(gc.db_vacuumed);

    // 9. Verify HTTP API server (CSRF protection + scan + delete of remaining unindexed file).
    let app_state = AppState::new(cfg.clone());
    let token = app_state.csrf_token.clone();
    let app = build_router(app_state);

    // GET / serves HTML containing CSRF token
    let res_idx = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(res_idx.status(), StatusCode::OK);
    let body_bytes = axum::body::to_bytes(res_idx.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let html = String::from_utf8(body_bytes.to_vec()).unwrap();
    assert!(html.contains(&token));

    // POST /api/delete without CSRF token -> 403 Forbidden
    let res_forbid = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/delete")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::to_string(&serde_json::json!({
                        "itemIds": [unindexed_item_id],
                        "deleteFilesystem": true,
                        "deleteDatabase": false,
                        "vacuumDb": false
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_forbid.status(), StatusCode::FORBIDDEN);
    assert!(codex_unindexed_path.exists());

    // POST /api/delete with valid CSRF token -> 200 OK and file deleted!
    let res_ok = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/delete")
                .header("content-type", "application/json")
                .header("x-history-manager-token", token)
                .body(Body::from(
                    serde_json::to_string(&serde_json::json!({
                        "itemIds": [unindexed_item_id],
                        "deleteFilesystem": true,
                        "deleteDatabase": false,
                        "vacuumDb": false
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_ok.status(), StatusCode::OK);
    assert!(!codex_unindexed_path.exists());

    // 10. Verify standalone stdio MCP server (`outpost-history-manager mcp`) end-to-end!
    {
        use outpost_history_manager::mcp::serve_mcp_stdio;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (mut c_write, s_read) = tokio::io::duplex(64 * 1024);
        let (s_write, c_read) = tokio::io::duplex(64 * 1024);
        let mcp_cfg = cfg.clone();
        let server_task = tokio::spawn(async move {
            serve_mcp_stdio(mcp_cfg, s_read, s_write).await.unwrap();
        });
        let mut reader = BufReader::new(c_read);
        let mut rpc = async |req: serde_json::Value| -> serde_json::Value {
            let mut raw = serde_json::to_string(&req).unwrap();
            raw.push('\n');
            c_write.write_all(raw.as_bytes()).await.unwrap();
            c_write.flush().await.unwrap();
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            serde_json::from_str(&line).unwrap()
        };

        let init = rpc(serde_json::json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } }
        })).await;
        assert_eq!(init["result"]["serverInfo"]["name"], "outpost-history-manager");

        let list = rpc(serde_json::json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}
        })).await;
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 9);

        let ov = rpc(serde_json::json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "get_overview", "arguments": {} }
        })).await;
        assert!(ov["result"]["structuredContent"]["database"]["available"].as_bool().unwrap());

        let searched = rpc(serde_json::json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": { "name": "search_entries", "arguments": { "query": "glacier", "wholeWord": true } }
        })).await;
        assert_eq!(searched["result"]["structuredContent"]["totalMatched"], 1);
        let matched_id = searched["result"]["structuredContent"]["results"][0]["itemId"]
            .as_str()
            .unwrap()
            .to_owned();

        let insp = rpc(serde_json::json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": { "name": "inspect_entry", "arguments": { "itemId": matched_id, "mode": "opening" } }
        })).await;
        assert!(!insp["result"]["structuredContent"]["messages"].as_array().unwrap().is_empty());

        // Attempting delete without valid confirmationToken MUST be rejected!
        let bad_del = rpc(serde_json::json!({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": { "name": "delete_entries", "arguments": { "itemIds": [matched_id], "confirmationToken": "bad-token-1234" } }
        })).await;
        assert_eq!(bad_del["result"]["isError"], true);
        assert!(codex_keep_path.exists());

        // Preview -> get confirmationToken -> delete_entries succeeds!
        let prev = rpc(serde_json::json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": { "name": "preview_delete", "arguments": { "itemIds": [matched_id] } }
        })).await;
        let tok = prev["result"]["structuredContent"]["confirmationToken"]
            .as_str()
            .unwrap()
            .to_owned();
        let good_del = rpc(serde_json::json!({
            "jsonrpc": "2.0", "id": 8, "method": "tools/call",
            "params": { "name": "delete_entries", "arguments": { "itemIds": [matched_id], "confirmationToken": tok, "vacuumDb": false } }
        })).await;
        assert!(good_del["result"]["isError"].is_null());
        assert_eq!(good_del["result"]["structuredContent"]["report"]["deletedFiles"], 1);
        assert_eq!(good_del["result"]["structuredContent"]["report"]["dbSourcesDeleted"], 1);
        assert!(!codex_keep_path.exists());

        drop(c_write);
        server_task.await.unwrap();
    }
}

#[test]
fn wsl_unc_root_discovery_remaps_linux_paths_and_hashes_identically() {
    use outpost_history_manager::db::WslTarget;
    use outpost_history_manager::scanner::{discover_wsl_roots, scan_roots};
    use std::collections::{HashMap, HashSet};

    let tmp = tempfile::tempdir().unwrap();
    let fake_unc = tmp.path(); // simulates \\wsl.localhost\Ubuntu
    let codex_file = fake_unc.join("root/.codex/sessions/2026/12/28/rollout-wsl.jsonl");
    make_codex_file(
        &codex_file,
        "019d0000-0000-7000-8000-000000000777",
        "/root/outpost",
        "WSL session accessed via Windows UNC",
    );
    let agy_logs = fake_unc.join(
        "root/.gemini/antigravity-cli/brain/22222222-3333-4444-5555-666666666666/.system_generated/logs",
    );
    fs::create_dir_all(&agy_logs).unwrap();
    fs::write(
        agy_logs.join("transcript_full.jsonl"),
        "{\"type\":\"USER_INPUT\",\"content\":\"wsl agy full\"}\n",
    )
    .unwrap();
    fs::write(
        agy_logs.join("transcript.jsonl"),
        "{\"type\":\"USER_INPUT\",\"content\":\"wsl agy fallback\"}\n",
    )
    .unwrap();

    let target = WslTarget {
        machine_id: "wsl-machine-1".to_owned(),
        name: "Ubuntu (WSL · root)".to_owned(),
        distro: "Ubuntu".to_owned(),
        user: "root".to_owned(),
    };
    let (roots, _state) = discover_wsl_roots(&target, fake_unc);
    let items = scan_roots(&roots, &HashMap::new(), &HashSet::new());

    let codex_item = items
        .iter()
        .find(|i| i.tool == "codex")
        .expect("found WSL codex item");
    assert_eq!(codex_item.home, "/root/.codex");
    assert_eq!(
        codex_item.path,
        "/root/.codex/sessions/2026/12/28/rollout-wsl.jsonl"
    );
    assert_eq!(codex_item.machine_id.as_deref(), Some("wsl-machine-1"));
    assert_eq!(codex_item.machine_label.as_deref(), Some("WSL: Ubuntu"));
    assert!(codex_item.fs_path.ends_with("rollout-wsl.jsonl"));

    let agy_item = items
        .iter()
        .find(|i| i.tool == "antigravity")
        .expect("found WSL antigravity item");
    assert_eq!(agy_item.home, "/root/.gemini");
    assert_eq!(agy_item.fallback_files.len(), 1);
    assert!(agy_item.fallback_files[0].path.starts_with("/root/.gemini/"));
    assert!(agy_item.fallback_files[0].fs_path.is_some());
}

#[test]
fn wsl_bridge_scan_and_confined_delete_roundtrip() {
    use outpost_history_manager::wsl_bridge::{
        run_bridge_delete, run_bridge_preview, run_bridge_scan, BridgeDeleteFile,
        BridgeDeleteRequest, BridgePreviewRequest, BridgeScanRequest,
    };

    let tmp = tempfile::tempdir().unwrap();
    let codex_home = tmp.path().join("codex-home");
    let state_dir = tmp.path().join("state");
    fs::create_dir_all(&state_dir).unwrap();
    let transcript = codex_home.join("sessions/2026/12/29/rollout-bridge.jsonl");
    make_codex_file(
        &transcript,
        "019d0000-0000-7000-8000-000000000999",
        "/work/sample-project",
        "WSL bridge test prompt",
    );
    let outside = tmp.path().join("outside.txt");
    fs::write(&outside, "do not delete").unwrap();

    // SAFETY: serialized via ENV_LOCK across tests in this binary.
    let _env_guard = ENV_LOCK.blocking_lock();
    let prev_codex = std::env::var("CODEX_HOME").ok();
    unsafe { std::env::set_var("CODEX_HOME", &codex_home) };

    let scan = run_bridge_scan(BridgeScanRequest {
        state_dir: Some(state_dir.to_string_lossy().into_owned()),
        machine_id: "wsl-1".into(),
        machine_label: "WSL: Ubuntu".into(),
        known_db_keys: Vec::new(),
    });
    let found = scan
        .items
        .iter()
        .find(|i| i.path.ends_with("rollout-bridge.jsonl"))
        .expect("bridge scan found codex transcript");
    assert_eq!(found.machine_id.as_deref(), Some("wsl-1"));
    assert_eq!(found.machine_label.as_deref(), Some("WSL: Ubuntu"));

    let prev = run_bridge_preview(BridgePreviewRequest {
        tool: found.tool.clone(),
        home: found.fs_home.clone(),
        path: found.fs_path.clone(),
        max_snippets: 4,
    });
    assert!(!prev.snippets.is_empty());

    // Delete both valid transcript and an out-of-root file (must reject out-of-root!).
    let del = run_bridge_delete(BridgeDeleteRequest {
        state_dir: Some(state_dir.to_string_lossy().into_owned()),
        files: vec![
            BridgeDeleteFile {
                home: found.fs_home.clone(),
                path: found.fs_path.clone(),
                is_fallback: false,
            },
            BridgeDeleteFile {
                home: tmp.path().to_string_lossy().into_owned(),
                path: outside.to_string_lossy().into_owned(),
                is_fallback: false,
            },
        ],
        opencode_sessions: Vec::new(),
        vacuum_opencode: false,
    });

    if let Some(v) = prev_codex {
        unsafe { std::env::set_var("CODEX_HOME", v) };
    } else {
        unsafe { std::env::remove_var("CODEX_HOME") };
    }

    assert_eq!(del.deleted_files, 1);
    assert_eq!(del.errors.len(), 1);
    assert!(!transcript.exists());
    assert!(outside.exists());
}
