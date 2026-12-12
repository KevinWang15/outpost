//! Phase 4 end-to-end integration tests:
//! 1. Coding harnesses + parallel history catalog, incremental checkpointing & pagination (including DeepSeek Zstd).
//! 2. `chat-serve` persistent ACP v1 host against `acp-agent-fixture.py` + `ChatTerminal` cross-interface view.
//! 3. `outpost-terminal agent pi` against `pi-rpc-fixture.py`.
//! 4. Native Rust `outpost-terminal agent codex` against real `codex app-server` (when `codex` is installed).
//! 5. `outpost-terminal mcp` (managed 16 tools + `publish_file` + standalone SSH 7-tool filter + `jiff` localTimes).
//! 6. Software inspection (zero Python/GTK check on Linux) & CLI (`outpost new/ls/attach` + OSC 7770).

use bytes::Bytes;
use futures_util::StreamExt;
use outpost_machine::chat::serve_chat_with_config;
use outpost_machine::chat_terminal::spawn_chat_terminal;
use outpost_machine::db::{MachineDb, StoredConversation, StoredSession};
use outpost_machine::harnesses::deepseek::{decode_zstd_frames, DeepSeekHarness};
use outpost_machine::harnesses::{get_harness, Harness};
use outpost_machine::history::{
    catalog, read_batch, read_message, HistoryBatchItemRequest, HistoryReadMessageRequest,
    HistorySourceRef,
};
use outpost_machine::ipc::{self, FrameCodec};
use outpost_machine::launch::{ChatServeConfig, TerminalServeConfig};
use outpost_machine::terminal::serve_terminal_with_config;
use outpost_machine::terminal_chat::spawn_terminal_chat;
use outpost_machine::mcp::{local_day_bound, local_history_dates, local_instant, with_local_times};
use outpost_machine::software::inspection_script;
use outpost_machine::state::{now_iso, which, StateDir};
use outpost_protocol::chat::{
    ChatEntryBody, ChatHostMessage, ChatHostState, CHAT_HOST_PROTOCOL_VERSION,
};
use outpost_protocol::frame::{Frame, FrameKind};
use outpost_protocol::harness::HarnessId;
use outpost_protocol::osc::parse_open_session_osc_data;
use outpost_protocol::session::{DeliveryMode, LaunchSettings, SessionConfig};
use outpost_protocol::target::SoftwareId;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio_util::codec::FramedRead;
use uuid::Uuid;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn fixture(name: &str) -> PathBuf {
    repo_root().join("tests").join("fixtures").join(name)
}

fn bin_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_outpost-terminal"))
}

fn sample_session(id: &str, tool: HarnessId, root_dir: &Path, storage: BTreeMap<String, String>) -> StoredSession {
    StoredSession {
        id: id.to_owned(),
        name: format!("test-{}", tool.as_str()),
        tool,
        root_dir: root_dir.to_string_lossy().into_owned(),
        created_at: now_iso(),
        last_connected_at: None,
        storage,
        delivery: DeliveryMode::Auto,
        config: SessionConfig { revision: 1, launch: LaunchSettings::default() },
        conversation: None,
        conversations: vec![],
    }
}

#[tokio::test]
async fn chat_keeps_the_selected_provider_when_the_model_is_also_builtin() {
    use outpost_machine::harnesses::{LaunchContext, StdioLaunchServer};
    use outpost_protocol::provider::{Provider, ProviderApi};

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let state = StateDir::from_path(home.join(".outpost"));
    state.ensure_private().unwrap();
    for tool in [HarnessId::Pi, HarnessId::Omp, HarnessId::Antigravity, HarnessId::Opencode] {
        let adapter = get_harness(tool);
        let storage = adapter.storage(home.to_string_lossy().into_owned());
        let provider = Provider {
            id: "a".repeat(32),
            name: "custom".into(),
            api: if tool == HarnessId::Antigravity {
                ProviderApi::Gemini
            } else {
                ProviderApi::OpenAiCompletions
            },
            model: Some("gpt-4o".into()),
            base_url: "http://localhost:9876".into(),
            api_key: "test-key".into(),
            skip_tls_verify: false,
        };
        let launch = LaunchContext {
            state: state.clone(),
            session: sample_session("peer", tool, home, storage),
            conversation: String::new(),
            executable: PathBuf::from(adapter.command()),
            environment: BTreeMap::new(),
            outpost: StdioLaunchServer {
                name: "outpost".into(),
                command: "outpost-terminal".into(),
                args: vec!["mcp".into()],
                env: BTreeMap::new(),
            },
            servers: vec![],
            hook: vec![],
            provider: Some(provider.clone()),
        };
        if tool == HarnessId::Antigravity {
            let chat = adapter.chat(&state, &launch.executable, Some(&launch)).unwrap();
            let args = &chat.command;
            assert_eq!(args[args.len() - 2], "--cli_dir_name");
            let cli = home.join("antigravity-cli");
            let path = cli.join(args.last().unwrap()).join("settings.json");
            let settings: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
            assert_eq!(settings, json!({"modelProvider": "gemini"}));
            assert!(!cli.join("settings.json").exists());
        } else {
            let config = adapter.provider(&launch, &provider).await.unwrap();
            assert_eq!(config.chat_model, Some(Some("outpost/gpt-4o".into())));
            if tool == HarnessId::Opencode {
                use outpost_protocol::harness::DriverKind;
                let mut chat = launch;
                chat.environment.extend(config.env);
                chat.session.config.launch.instructions = Some("Be concise.".into());
                let mut terminal = chat.clone();
                adapter.configure_launch(&mut chat, DriverKind::Chat).unwrap();
                adapter.configure_launch(&mut terminal, DriverKind::Terminal).unwrap();
                let config = |ctx: &LaunchContext| {
                    let raw = &ctx.environment["OPENCODE_CONFIG_CONTENT"];
                    assert!(!raw.contains(&provider.api_key));
                    serde_json::from_str::<Value>(raw).unwrap()
                };
                let native = config(&terminal);
                assert_eq!(native["mcp"]["outpost"]["command"], json!(["outpost-terminal", "mcp"]));
                assert_eq!(native["model"], "outpost/gpt-4o");
                assert_eq!(
                    native["provider"]["outpost"]["models"]["gpt-4o"],
                    json!({
                        "name": "gpt-4o",
                        "attachment": true,
                        "modalities": { "input": ["text", "image"], "output": ["text"] }
                    })
                );
                assert!(native["plugin"][0].as_str().unwrap().starts_with("file:"));
                let acp = config(&chat);
                assert_eq!(native["instructions"], acp["instructions"]);
                assert!(acp.get("plugin").is_none() && acp.get("mcp").is_none());
                assert_eq!(adapter.chat_servers(&chat).await.unwrap()[0]["name"], "outpost");
            }
        }
    }
}

#[test]
fn opencode_history_and_live_replies_share_committed_sqlite_messages() {
    let tmp = tempfile::tempdir().unwrap();
    let adapter = get_harness(HarnessId::Opencode);
    let env = BTreeMap::from([
        ("XDG_DATA_HOME".into(), tmp.path().to_string_lossy().into_owned()),
        ("OPENCODE_DB".into(), "alternate.db".into()),
    ]);
    let home = adapter.home(&env, None);
    let db = tmp.path().join("opencode/alternate.db");
    assert_eq!(Path::new(&home), db);
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(r#"
        PRAGMA journal_mode=WAL;
        CREATE TABLE session (id TEXT PRIMARY KEY, directory, parent_id, time_created, time_updated);
        CREATE TABLE message (id TEXT PRIMARY KEY, session_id, time_created, time_updated, data);
        CREATE TABLE part (id TEXT PRIMARY KEY, session_id, message_id, data);
        INSERT INTO session VALUES ('ses_test','/work',NULL,1700000000000,1700000000001),
            ('ses_child','/work','ses_test',1700000000001,1700000000001);
        INSERT INTO message VALUES
            ('msg_1','ses_test',1,1,'{"role":"user"}'),
            ('msg_2','ses_test',2,2,'{"role":"assistant","parentID":"msg_1","finish":"tool-calls","time":{"completed":2}}'),
            ('msg_3','ses_test',3,3,'{"role":"assistant","parentID":"msg_1","time":{}}');
        INSERT INTO part VALUES
            ('b','ses_test','msg_1','{"type":"text","text":" word-b 中文"}'),
            ('a','ses_test','msg_1','{"type":"text","text":"word-a"}'),
            ('c','ses_test','msg_1','{"type":"text","synthetic":true,"text":"injected"}'),
            ('d','ses_test','msg_2','{"type":"reasoning","text":"hidden"}'),
            ('e','ses_test','msg_2','{"type":"tool","state":{"status":"completed","output":"工具结果"}}'),
            ('f','ses_test','msg_3','{"type":"text","text":"answer"}');
    "#).unwrap();
    let record = sample_session("test", adapter.id(), tmp.path(), adapter.storage(home.clone()));
    let paths = adapter.history_paths(&db);
    assert_eq!(paths.len(), 2);
    let source = HistorySourceRef {
        tool: adapter.id(),
        home: home.clone(),
        path: db.join("ses_test").to_string_lossy().into_owned(),
    };
    let batch = |checkpoint| {
        let item = HistoryBatchItemRequest { source: source.clone(), checkpoint };
        let mut result = read_batch(std::slice::from_ref(&record), &[item]).unwrap();
        assert!(result.warnings.is_empty(), "{:?}", result.warnings);
        result.files.pop().unwrap()
    };
    let before = batch(None);
    assert_eq!(before.source.cwd, "/work");
    assert_eq!(before.messages.len(), 2);
    assert_eq!(before.messages[0].text, "word-a word-b 中文");
    let tool = &before.messages[1];
    assert_eq!(tool.kind, "tool_result");
    assert_eq!(tool.turn_id.as_deref(), Some("msg_1"));
    let request = HistoryReadMessageRequest {
        source: source.clone(), position: tool.position, offset: 2, limit: 20,
        content_hash: tool.content_hash.clone(),
    };
    assert_eq!(read_message(std::slice::from_ref(&record), &request).unwrap().text, "结果");
    let live = |offset| adapter.transcript_records(&record, "ses_test", offset).unwrap();
    assert!(live(0).iter().all(|(_, r)| !adapter.ends_turn(r, "")));
    conn.execute_batch(r#"UPDATE message SET time_updated=1700000000002,
        data='{"role":"assistant","parentID":"msg_1","finish":"stop","time":{"completed":4}}' WHERE id='msg_3';"#).unwrap();
    let after = batch(Some(before.checkpoint));
    assert!(!after.reset);
    assert_eq!(after.messages.len(), 1);
    assert_eq!(after.messages[0].text, "answer");
    assert!(adapter.ends_turn(&live(0).last().unwrap().1, ""));
    let offset = adapter.transcript_offset(&record, "ses_test");
    assert!(live(offset).is_empty());
    assert!(adapter.history_stat(&db.join("../ses_test"), &db, &Default::default()).is_err());
    assert!(adapter.history_stat(&tmp.path().join("ses_test"), &db, &Default::default()).is_err());
}

#[test]
fn harnesses_and_parallel_history_catalog_checkpoint_and_pagination() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("project");
    fs::create_dir_all(&work).unwrap();

    // 1) Seed real Claude & Codex golden history fixtures into temp homes.
    let claude_home = tmp.path().join("claude-home");
    let claude_proj = claude_home.join("projects").join("fixture-proj");
    fs::create_dir_all(&claude_proj).unwrap();
    let claude_orig = fs::read_to_string(fixture("history/claude-original.jsonl")).unwrap();
    let claude_id = "11111111-1111-4111-8111-111111111111";
    let claude_path = claude_proj.join(format!("{claude_id}.jsonl"));
    fs::write(&claude_path, &claude_orig).unwrap();

    let codex_home = tmp.path().join("codex-home");
    let codex_sess_dir = codex_home.join("sessions").join("2026").join("11").join("27");
    fs::create_dir_all(&codex_sess_dir).unwrap();
    let codex_root = fs::read_to_string(fixture("history/codex-root.jsonl")).unwrap();
    let codex_fork = fs::read_to_string(fixture("history/codex-fork.jsonl")).unwrap();
    let codex_root_path = codex_sess_dir.join("rollout-2026-11-27-root.jsonl");
    let codex_fork_path = codex_sess_dir.join("rollout-2026-11-27-fork.jsonl");
    fs::write(&codex_root_path, &codex_root).unwrap();
    fs::write(&codex_fork_path, &codex_fork).unwrap();

    // 2) Seed Nex session with clear/undo semantics.
    let nex_home = tmp.path().join("nex-home");
    let nex_dir = nex_home.join(".config").join("nex").join("sessions");
    fs::create_dir_all(&nex_dir).unwrap();
    let nex_id = "a1b2c3d4";
    let nex_path = nex_dir.join(format!("{nex_id}.jsonl"));
    fs::write(
        &nex_path,
        concat!(
            "{\"type\":\"session\",\"cwd\":\"/tmp/nex\"}\n",
            "{\"type\":\"message\",\"msg\":{\"role\":\"user\",\"content\":\"hello nex\"}}\n",
            "{\"type\":\"message\",\"msg\":{\"role\":\"assistant\",\"content\":\"hi from nex\"}}\n",
        ),
    )
    .unwrap();

    // 3) Seed Pi session with parentSession fork metadata.
    let pi_home = tmp.path().join("pi-home");
    let pi_dir = pi_home.join("sessions").join("--tmp-pi--");
    fs::create_dir_all(&pi_dir).unwrap();
    let pi_id = "33333333-3333-4333-8333-333333333333";
    let pi_path = pi_dir.join(format!("2026-11-27T00-00-00-000Z_{pi_id}.jsonl"));
    fs::write(
        &pi_path,
        format!(
            "{{\"type\":\"session\",\"version\":3,\"id\":\"{pi_id}\",\"cwd\":\"/tmp/pi\",\"timestamp\":\"2026-11-27T00:00:00Z\"}}\n\
             {{\"type\":\"message\",\"id\":\"m1\",\"timestamp\":\"2026-11-27T00:00:01Z\",\"message\":{{\"role\":\"user\",\"content\":\"pi prompt\"}}}}\n\
             {{\"type\":\"message\",\"id\":\"m2\",\"timestamp\":\"2026-11-27T00:00:02Z\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"pi answer\"}}]}}}}\n"
        ),
    )
    .unwrap();

    // Register sessions pointing at each temp store.
    let sessions = vec![
        sample_session(
            &Uuid::new_v4().to_string(),
            HarnessId::Claude,
            &work,
            get_harness(HarnessId::Claude).storage(claude_home.to_string_lossy().into_owned()),
        ),
        sample_session(
            &Uuid::new_v4().to_string(),
            HarnessId::Codex,
            &work,
            get_harness(HarnessId::Codex).storage(codex_home.to_string_lossy().into_owned()),
        ),
        sample_session(
            &Uuid::new_v4().to_string(),
            HarnessId::Nex,
            &work,
            get_harness(HarnessId::Nex).storage(nex_home.to_string_lossy().into_owned()),
        ),
        sample_session(
            &Uuid::new_v4().to_string(),
            HarnessId::Pi,
            &work,
            get_harness(HarnessId::Pi).storage(pi_home.to_string_lossy().into_owned()),
        ),
    ];

    // Paginate through catalog (in case host HOME has >200 native transcripts before our temp stores).
    let mut all_sources = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..50 {
        let cat = catalog(&sessions, after.as_deref(), 200).unwrap();
        all_sources.extend(cat.sources);
        if cat.next.is_none() {
            break;
        }
        after = cat.next;
    }
    let claude_src = all_sources
        .iter()
        .find(|s| s.path == claude_path.to_string_lossy())
        .expect("claude history source found");
    let codex_fork_src = all_sources
        .iter()
        .find(|s| s.path == codex_fork_path.to_string_lossy())
        .expect("codex fork source found");
    assert!(
        codex_fork_src.forked_from.is_some(),
        "codex fork metadata should preserve forkedFrom"
    );
    let nex_src = all_sources
        .iter()
        .find(|s| s.path == nex_path.to_string_lossy())
        .expect("nex source found");
    let pi_src = all_sources
        .iter()
        .find(|s| s.path == pi_path.to_string_lossy())
        .expect("pi source found");

    // Initial full batch read.
    let batch1 = read_batch(
        &sessions,
        &[
            HistoryBatchItemRequest {
                source: HistorySourceRef {
                    tool: claude_src.tool,
                    home: claude_src.home.clone(),
                    path: claude_src.path.clone(),
                },
                checkpoint: None,
            },
            HistoryBatchItemRequest {
                source: HistorySourceRef {
                    tool: nex_src.tool,
                    home: nex_src.home.clone(),
                    path: nex_src.path.clone(),
                },
                checkpoint: None,
            },
            HistoryBatchItemRequest {
                source: HistorySourceRef {
                    tool: pi_src.tool,
                    home: pi_src.home.clone(),
                    path: pi_src.path.clone(),
                },
                checkpoint: None,
            },
        ],
    )
    .unwrap();
    assert_eq!(batch1.files.len(), 3);
    assert!(batch1.files[0].reset);
    assert!(!batch1.files[0].messages.is_empty());
    assert_eq!(batch1.files[1].messages.len(), 2);
    assert_eq!(batch1.files[2].messages.len(), 2);

    // Append one line to Nex and verify incremental read (reset == false, only 1 new message).
    let nex_cp = batch1.files[1].checkpoint.clone();
    let mut nex_append = fs::read_to_string(&nex_path).unwrap();
    nex_append.push_str(
        "{\"type\":\"message\",\"msg\":{\"role\":\"user\",\"content\":\"incremental followup\"}}\n",
    );
    fs::write(&nex_path, nex_append).unwrap();

    let batch2 = read_batch(
        &sessions,
        &[HistoryBatchItemRequest {
            source: HistorySourceRef {
                tool: nex_src.tool,
                home: nex_src.home.clone(),
                path: nex_src.path.clone(),
            },
            checkpoint: Some(nex_cp),
        }],
    )
    .unwrap();
    assert!(!batch2.files[0].reset, "append must keep checkpoint without reset");
    assert_eq!(batch2.files[0].messages.len(), 1);
    assert_eq!(batch2.files[0].messages[0].text, "incremental followup");

    // Paginate that message with `read_message` + contentHash verification.
    let msg = &batch2.files[0].messages[0];
    let page = read_message(
        &sessions,
        &HistoryReadMessageRequest {
            source: HistorySourceRef {
                tool: nex_src.tool,
                home: nex_src.home.clone(),
                path: nex_src.path.clone(),
            },
            position: msg.position,
            offset: 0,
            limit: 11,
            content_hash: msg.content_hash.clone(),
        },
    )
    .unwrap();
    assert_eq!(page.text, "incremental");
    assert_eq!(page.next_offset, Some(11));

    // Verify pure-Rust multi-frame Zstd decoder (used by DeepSeekHarness).
    let empty_zstd = decode_zstd_frames(&[], false).unwrap();
    assert!(empty_zstd.0.is_empty() && !empty_zstd.1);
    assert_eq!(DeepSeekHarness.id(), HarnessId::Deepseek);
}

#[test]
fn large_history_records_keep_neighboring_prompts_and_page_each_part() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("claude");
    let project = home.join("projects/fixture");
    fs::create_dir_all(&project).unwrap();
    let path = project.join("11111111-1111-4111-8111-111111111111.jsonl");
    let sessions = vec![sample_session(
        &Uuid::new_v4().to_string(),
        HarnessId::Claude,
        temp.path(),
        get_harness(HarnessId::Claude).storage(home.to_string_lossy().into_owned()),
    )];
    let source = HistorySourceRef {
        tool: HarnessId::Claude,
        home: home.to_string_lossy().into_owned(),
        path: path.to_string_lossy().into_owned(),
    };
    let prefix = fs::read_to_string(fixture("history/claude-original.jsonl")).unwrap();
    let record = json!({
        "type":"user", "uuid":"combined", "message":{"role":"user","content":[
            {"type":"tool_result","content":format!("{}終", "x".repeat(2 * 1024 * 1024))},
            {"type":"text","text":"keep this follow-up"}
        ]}
    });
    let trailing = r#"{"type":"user","message":{"content":"later"}}"#;
    let data = format!("{prefix}\n{record}\n{trailing}");
    fs::write(&path, &data).unwrap();
    let read = |checkpoint| {
        read_batch(&sessions, &[HistoryBatchItemRequest { source: source.clone(), checkpoint }])
            .unwrap()
            .files
            .remove(0)
    };
    let file = read(None);
    assert!(file.pending);
    assert_eq!(file.checkpoint.offset, (data.len() - trailing.len()) as u64);
    let [tool, prompt] = &file.messages[file.messages.len() - 2..] else { unreachable!() };
    assert!(tool.truncated);
    assert!(tool.position < prompt.position);
    assert_eq!(prompt.text, "keep this follow-up");
    for (part, text) in [(tool, "終"), (prompt, "p")] {
        let page = read_message(
            &sessions,
            &HistoryReadMessageRequest {
                source: source.clone(),
                position: part.position,
                content_hash: part.content_hash.clone(),
                offset: part.total_chars as usize - 1,
                limit: 20,
            },
        )
        .unwrap();
        assert_eq!(page.text, text);
        assert_eq!(page.next_offset, None);
    }
    fs::write(&path, format!("{data}\n")).unwrap();
    let next = read(Some(file.checkpoint));
    assert!(!next.reset && !next.pending);
    assert_eq!(next.messages.len(), 1);
    assert_eq!(next.messages[0].text, "later");

    let oversized = format!("{data}\n{}", "z".repeat(8 * 1024 * 1024 + 5));
    fs::write(&path, &oversized).unwrap();
    let checkpoint = next.checkpoint;
    let unfinished = read(Some(checkpoint.clone()));
    assert_eq!(unfinished.checkpoint.offset, checkpoint.offset);
    fs::write(&path, format!("{oversized}\n{trailing}\n")).unwrap();
    let skipped = read(Some(unfinished.checkpoint));
    assert!(skipped.pending && skipped.messages.is_empty());
    let after = read(Some(skipped.checkpoint));
    assert_eq!(after.messages[0].text, "later");
    assert!(!after.pending);
}

#[tokio::test]
async fn chat_serve_acp_and_chat_terminal_cross_interface_view() {
    let tmp = tempfile::tempdir().unwrap();
    let state = StateDir::from_path(tmp.path().join(".outpost"));
    state.ensure_private().unwrap();
    let work = tmp.path().join("work");
    let claude_dir = tmp.path().join("claude");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&claude_dir).unwrap();

    let sid = Uuid::new_v4().to_string();
    let mut db = MachineDb::open(&state).unwrap();
    db.insert_session(
        &sample_session(
            &sid,
            HarnessId::Claude,
            &work,
            get_harness(HarnessId::Claude).storage(claude_dir.to_string_lossy().into_owned()),
        ),
        None,
    )
    .unwrap();
    drop(db);

    let sock_rel = StateDir::chat_socket_rel(&sid);
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    env.insert("CLAUDE_CONFIG_DIR".into(), claude_dir.to_string_lossy().into_owned());
    env.insert("FIXTURE_ACP_VARIANT".into(), "claude".into());

    let config = ChatServeConfig {
        socket: sock_rel.clone(),
        session: sid.clone(),
        revision: 1,
        command: vec![
            "python3".into(),
            fixture("acp-agent-fixture.py").to_string_lossy().into_owned(),
        ],
        cwd: work.to_string_lossy().into_owned(),
        env,
        resume: None,
        mcp_servers: vec![],
        instructions: Some("Be concise.".into()),
        instructions_configured: false,
        model: None,
        reasoning_effort: None,
        mode: None,
        proxy: None,
    };

    let st_bg = state.clone();
    let server_task = tokio::spawn(async move {
        serve_chat_with_config(st_bg, config, Duration::from_secs(60)).await
    });

    // Wait for chat-serve to report Ready.
    let mut ready = false;
    for _ in 0..80 {
        if let Ok(Some(st)) =
            ipc::request(&state, &sock_rel, &json!({ "type": "status" }), Duration::from_secs(2))
                .await
            && st.get("state").and_then(Value::as_str) == Some("ready")
        {
            ready = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "chat-serve should reach ready state");

    // 1) Direct Chat viewer: hello -> welcome -> prompt -> streamed reply -> permission -> stop.
    let stream = ipc::connect(&state, &sock_rel).await.unwrap().unwrap();
    let (rd, mut wr) = tokio::io::split(stream);
    let mut frames = FramedRead::new(rd, FrameCodec::new());

    let hello = Frame::control(Bytes::from(
        serde_json::to_vec(&json!({ "type": "hello", "protocol": CHAT_HOST_PROTOCOL_VERSION })).unwrap(),
    ))
    .encode();
    wr.write_all(&hello).await.unwrap();
    wr.flush().await.unwrap();

    let first = frames.next().await.unwrap().unwrap();
    let welcome: ChatHostMessage = serde_json::from_slice(&first.payload).unwrap();
    match welcome {
        ChatHostMessage::Welcome { info, .. } => {
            assert_eq!(info.state, ChatHostState::Ready);
            assert!(info.native_id.is_some());
        }
        other => panic!("expected welcome, got {other:?}"),
    }

    // Send a normal prompt and wait for streamed reply + ended.
    let prompt_req = Frame::control(Bytes::from(
        serde_json::to_vec(&json!({
            "type": "prompt",
            "id": "req-1",
            "key": "turn-key-1",
            "origin": { "kind": "user" },
            "prompt": [{ "type": "text", "text": "hello rust chat" }],
            "files": [],
        }))
        .unwrap(),
    ))
    .encode();
    wr.write_all(&prompt_req).await.unwrap();
    wr.flush().await.unwrap();

    let mut collected_reply = String::new();
    let mut saw_ended = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline && !saw_ended {
        if let Ok(Some(Ok(f))) =
            tokio::time::timeout(Duration::from_secs(2), frames.next()).await
            && let Ok(ChatHostMessage::Entry { entry }) =
                serde_json::from_slice::<ChatHostMessage>(&f.payload)
        {
            match entry.body {
                ChatEntryBody::Update { update, .. }
                    if update.get("sessionUpdate").and_then(Value::as_str)
                        == Some("agent_message_chunk") =>
                {
                    if let Some(t) = update
                        .get("content")
                        .and_then(|c| c.get("text"))
                        .and_then(Value::as_str)
                    {
                        collected_reply.push_str(t);
                    }
                }
                ChatEntryBody::Ended { stop_reason, .. } => {
                    assert_eq!(stop_reason, "end_turn");
                    saw_ended = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_ended, "chat turn should finish");
    assert!(
        collected_reply.contains("hello rust chat"),
        "expected echo reply, got: {collected_reply}"
    );

    // 2) Cross-interface ChatTerminal view onto the SAME live chat-serve daemon!
    let ct = spawn_chat_terminal(state.clone(), sid.clone(), 80, 24)
        .await
        .unwrap();
    let (ct_rd, mut ct_wr) = tokio::io::split(ct);
    let mut ct_frames = FramedRead::new(ct_rd, FrameCodec::new());

    let mut saw_restore = false;
    let mut saw_ready = false;
    let mut saw_output = String::new();
    let ct_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < ct_deadline && !saw_ready {
        if let Ok(Some(Ok(f))) =
            tokio::time::timeout(Duration::from_secs(1), ct_frames.next()).await
        {
            if f.kind == FrameKind::Control {
                let v: Value = serde_json::from_slice(&f.payload).unwrap();
                match v.get("type").and_then(Value::as_str) {
                    Some("restore") => saw_restore = true,
                    Some("ready") => saw_ready = true,
                    _ => {}
                }
            } else if f.kind == FrameKind::Output {
                saw_output.push_str(&String::from_utf8_lossy(&f.payload));
            }
        }
    }
    assert!(saw_restore, "ChatTerminal must emit Checkpoint v1 restore");
    assert!(saw_ready, "ChatTerminal must emit ready");
    assert!(
        saw_output.contains("hello rust chat"),
        "ChatTerminal replay should show prior chat message, got: {saw_output}"
    );

    // Type a prompt into ChatTerminal and verify the chat host executes it!
    let typed = Frame::input(Bytes::from_static(b"from terminal view\r")).encode();
    ct_wr.write_all(&typed).await.unwrap();
    ct_wr.flush().await.unwrap();

    let mut saw_term_echo = false;
    let ct_deadline2 = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < ct_deadline2 && !saw_term_echo {
        if let Ok(Some(Ok(f))) =
            tokio::time::timeout(Duration::from_secs(1), ct_frames.next()).await
            && f.kind == FrameKind::Output
        {
            let s = String::from_utf8_lossy(&f.payload);
            if s.contains("from terminal view") {
                saw_term_echo = true;
            }
        }
    }
    assert!(saw_term_echo, "ChatTerminal should echo submitted prompt reply");

    // Cleanly stop chat-serve via one-shot stop.
    let stop_res = ipc::request(&state, &sock_rel, &json!({ "type": "stop" }), Duration::from_secs(3))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stop_res.get("ok").and_then(Value::as_bool), Some(true));
    let _ = tokio::time::timeout(Duration::from_secs(5), server_task).await;
}

async fn send_json_line(stdin: &mut tokio::process::ChildStdin, val: Value) {
    let mut s = serde_json::to_string(&val).unwrap();
    s.push('\n');
    stdin.write_all(s.as_bytes()).await.unwrap();
    stdin.flush().await.unwrap();
}

async fn recv_json_line(stdout: &mut BufReader<tokio::process::ChildStdout>) -> Value {
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(10), stdout.read_line(&mut line))
        .await
        .unwrap()
        .unwrap();
    serde_json::from_str::<Value>(line.trim()).unwrap()
}

async fn recv_json_resp(stdout: &mut BufReader<tokio::process::ChildStdout>, want_id: u64) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while tokio::time::Instant::now() < deadline {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(15), stdout.read_line(&mut line))
            .await
            .expect("timed out reading agent")
            .unwrap();
        assert!(n > 0, "agent closed stdout early");
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        if v.get("id") == Some(&json!(want_id)) {
            return v;
        }
    }
    panic!("did not receive response id {want_id}");
}

#[tokio::test]
async fn agent_pi_bridges_pi_rpc_fixture_to_acp() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("pi-work");
    let pi_home = tmp.path().join("pi-home");
    let state_dir = tmp.path().join(".outpost");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&pi_home).unwrap();

    // Create tiny executable python wrapper for pi-rpc-fixture.py.
    let pi_bin = tmp.path().join("pi-fixture");
    fs::write(
        &pi_bin,
        format!(
            "#!/bin/sh\nexec python3 '{}' \"$@\"\n",
            fixture("pi-rpc-fixture.py").display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&pi_bin, fs::Permissions::from_mode(0o755)).unwrap();
    }

    let mut child = Command::new(bin_path())
        .args(["agent", "pi", &pi_bin.to_string_lossy()])
        .env("OUTPOST_STATE_DIRECTORY", &state_dir)
        .env("PI_CODING_AGENT_DIR", &pi_home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    send_json_line(&mut stdin, json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": 1 } })).await;
    let init = recv_json_line(&mut stdout).await;
    assert_eq!(init["result"]["agentInfo"]["name"], "pi");

    send_json_line(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": { "cwd": work.to_string_lossy(), "mcpServers": [] }
        }),
    )
    .await;
    let created = recv_json_line(&mut stdout).await;
    let sid = created["result"]["sessionId"].as_str().unwrap().to_owned();
    assert!(!sid.is_empty());

    send_json_line(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/prompt",
            "params": {
                "sessionId": sid,
                "prompt": [{ "type": "text", "text": "run a tool test" }]
            }
        }),
    )
    .await;

    let mut text = String::new();
    let mut saw_tool = false;
    let mut stop_reason = String::new();
    for _ in 0..32 {
        let msg = recv_json_line(&mut stdout).await;
        if msg.get("id") == Some(&json!(3)) {
            stop_reason = msg["result"]["stopReason"].as_str().unwrap().to_owned();
            break;
        }
        if msg.get("method") == Some(&json!("session/update")) {
            let u = &msg["params"]["update"];
            match u["sessionUpdate"].as_str() {
                Some("agent_message_chunk") => {
                    text.push_str(u["content"]["text"].as_str().unwrap_or(""));
                }
                Some("tool_call") => saw_tool = true,
                _ => {}
            }
        }
    }
    assert_eq!(stop_reason, "end_turn");
    assert!(saw_tool, "Pi RPC tool_execution_start should map to ACP tool_call");
    assert!(text.contains("Fixture reply to: run a tool test"), "got: {text}");

    drop(stdin);
    let _ = child.kill().await;
    let _ = child.wait().await;
}

#[tokio::test]
async fn native_rust_agent_codex_talks_to_real_codex_app_server() {
    let Some(codex_bin) = which("codex", None) else {
        eprintln!("skipping live codex app-server test: codex not on PATH");
        return;
    };
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("codex-work");
    let codex_home = tmp.path().join("codex-home");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&codex_home).unwrap();

    let mut child = Command::new(bin_path())
        .args(["agent", "codex"])
        .env("CODEX_PATH", &codex_bin)
        .env("CODEX_HOME", &codex_home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    // 1) ACP initialize
    send_json_line(&mut stdin, json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": 1 } })).await;
    let init = recv_json_resp(&mut stdout, 1).await;
    assert_eq!(init["result"]["agentInfo"]["name"], "codex");
    assert_eq!(init["result"]["agentCapabilities"]["loadSession"], true);
    assert_eq!(init["result"]["agentCapabilities"]["promptCapabilities"]["image"], true);

    // 2) ACP session/new -> real `codex app-server` `thread/start` + `model/list`
    send_json_line(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "session/new",
            "params": { "cwd": work.to_string_lossy(), "mcpServers": [] }
        }),
    )
    .await;
    let created = recv_json_resp(&mut stdout, 2).await;
    let sid = created["result"]["sessionId"]
        .as_str()
        .expect("codex app-server returned real thread id")
        .to_owned();
    assert!(!sid.is_empty());
    assert_eq!(created["result"]["modes"]["currentModeId"], "agent");

    // 3) ACP session/set_mode -> read-only
    send_json_line(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/set_mode",
            "params": { "sessionId": sid, "modeId": "read-only" }
        }),
    )
    .await;
    let mode_resp = recv_json_resp(&mut stdout, 3).await;
    assert!(mode_resp.get("result").is_some());

    // 4) ACP session/close
    send_json_line(
        &mut stdin,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session/close",
            "params": { "sessionId": sid }
        }),
    )
    .await;
    let _ = recv_json_resp(&mut stdout, 4).await;

    drop(stdin);
    let _ = child.wait().await;
}

#[tokio::test]
async fn mcp_server_managed_and_standalone_plus_local_times_and_cli() {
    // 1) Pure-Rust `jiff` local time helpers.
    let tokyo = jiff::tz::TimeZone::get("Asia/Tokyo").unwrap();
    assert_eq!(
        local_instant("2026-11-30T05:04:05Z", &tokyo),
        "2026-11-30T14:04:05+09:00"
    );
    let localized = with_local_times(
        json!({ "at": "2026-11-30T05:04:05Z", "text": "keep 2026-11-30T05:04:05Z untouched" }),
        "Asia/Tokyo",
        &tokyo,
    );
    assert_eq!(localized["timeZone"], "Asia/Tokyo");
    assert_eq!(localized["at"], "2026-11-30T14:04:05+09:00");
    assert_eq!(localized["text"], "keep 2026-11-30T05:04:05Z untouched");

    let start = local_day_bound("2026-11-30", &tokyo, false);
    assert_eq!(start, "2026-11-29T15:00:00Z");
    assert_eq!(local_day_bound("2026-11-30", &tokyo, true), "2026-11-30T14:59:59.999999999Z");
    let mut filter = Map::new();
    filter.insert("after".into(), Value::String("2026-11-30".into()));
    let expanded = local_history_dates(filter, &tokyo);
    assert_eq!(expanded["after"], "2026-11-29T15:00:00Z");

    // 2) Verify Linux inspection script no longer requires python3-gi / GTK.
    let script = inspection_script(&[SoftwareId::Bash, SoftwareId::OutpostTerminal], "MARK", None);
    assert!(script.contains("Xvfb"));
    assert!(!script.contains("python3-gi"));
    assert!(!script.contains("gir1.2-gtk"));

    // 3) Spawn `outpost-terminal mcp` in managed mode -> 16 tools + `publish_file` works locally!
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join(".outpost");
    let state = StateDir::from_path(&state_dir);
    state.ensure_private().unwrap();
    let work = tmp.path().join("proj");
    fs::create_dir_all(&work).unwrap();
    let sample_file = work.join("report.txt");
    fs::write(&sample_file, b"rust mcp publish works!").unwrap();

    let sid = Uuid::new_v4().to_string();
    MachineDb::open(&state)
        .unwrap()
        .insert_session(&sample_session(&sid, HarnessId::Claude, &work, BTreeMap::new()), None)
        .unwrap();

    let mut mcp_managed = Command::new(bin_path())
        .arg("mcp")
        .env("OUTPOST_SESSION_ID", &sid)
        .env("OUTPOST_DRIVER", "terminal")
        .env("OUTPOST_STATE_DIRECTORY", &state_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = mcp_managed.stdin.take().unwrap();
        let reqs = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "publish_file", "arguments": { "path": sample_file.to_string_lossy() } } }),
        ];
        for r in reqs {
            stdin.write_all(format!("{r}\n").as_bytes()).await.unwrap();
        }
        stdin.flush().await.unwrap();
    }
    let out = mcp_managed.wait_with_output().await.unwrap();
    let replies: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[0]["result"]["protocolVersion"], "2025-06-18");
    let managed_tools = replies[1]["result"]["tools"].as_array().unwrap();
    let managed_names: Vec<&str> = managed_tools
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(managed_names.contains(&"publish_file"));
    assert!(managed_names.contains(&"list_session_options"));
    assert!(managed_names.contains(&"start_session"));
    assert!(managed_names.contains(&"update_session"));
    assert!(managed_names.contains(&"stop_session"));
    assert!(managed_names.contains(&"new_conversation"));
    assert!(managed_names.contains(&"delete_session"));
    let start_schema = managed_tools
        .iter()
        .find(|t| t["name"] == "start_session")
        .unwrap()["inputSchema"]["properties"]
        .as_object()
        .unwrap();
    for key in [
        "name",
        "message",
        "machine",
        "tool",
        "directory",
        "create_directory",
        "template",
        "template_variables",
        "fork_from",
        "fork_branch",
        "copy_from",
        "instructions",
        "model",
        "context_window",
        "reasoning_effort",
        "mode",
        "args",
        "env",
        "mcp_servers",
        "provider",
        "proxy",
        "delivery",
    ] {
        assert!(start_schema.contains_key(key), "start_session missing schema field {key}");
    }
    assert_eq!(replies[2]["result"]["structuredContent"]["stored"], true);
    assert_eq!(replies[2]["result"]["structuredContent"]["file"]["name"], "report.txt");

    // 4) Spawn `outpost-terminal mcp` in standalone SSH mode -> read-only tools only!
    let mut mcp_ssh = Command::new(bin_path())
        .arg("mcp")
        .env_remove("OUTPOST_SESSION_ID")
        .env("OUTPOST_DRIVER", "ssh")
        .env("OUTPOST_STATE_DIRECTORY", &state_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = mcp_ssh.stdin.take().unwrap();
        let reqs = [
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } }),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
        ];
        for r in reqs {
            stdin.write_all(format!("{r}\n").as_bytes()).await.unwrap();
        }
        stdin.flush().await.unwrap();
    }
    let out_ssh = mcp_ssh.wait_with_output().await.unwrap();
    let ssh_replies: Vec<Value> = String::from_utf8_lossy(&out_ssh.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let ssh_tools: Vec<&str> = ssh_replies[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(ssh_tools.len(), 7);
    assert!(!ssh_tools.contains(&"publish_file"));
    assert!(!ssh_tools.contains(&"message_session"));
    assert!(!ssh_tools.contains(&"list_session_options"));
    assert!(!ssh_tools.contains(&"start_session"));
    assert!(!ssh_tools.contains(&"update_session"));
    assert!(!ssh_tools.contains(&"stop_session"));
    assert!(!ssh_tools.contains(&"new_conversation"));
    assert!(!ssh_tools.contains(&"delete_session"));
    assert!(ssh_tools.contains(&"search_history"));
    assert!(ssh_tools.contains(&"list_machines"));
    assert!(ssh_tools.contains(&"list_sessions"));

    // 5) CLI: `outpost new --yes --json`, `outpost ls --json`, and `outpost attach` OSC 7770!
    let fake_bin = tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).unwrap();
    let fake_claude = fake_bin.join("claude");
    fs::write(&fake_claude, "#!/bin/sh\necho '1.0.0'\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&fake_claude, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path_env = format!("{}:{}", fake_bin.display(), std::env::var("PATH").unwrap_or_default());

    let new_out = Command::new(bin_path())
        .args(["new", &work.to_string_lossy(), "-n", "cli-test", "-t", "claude", "--yes", "--no-open", "--json"])
        .env("HOME", tmp.path())
        .env("PATH", &path_env)
        .output()
        .await
        .unwrap();
    assert!(
        new_out.status.success(),
        "outpost new failed: {}",
        String::from_utf8_lossy(&new_out.stderr)
    );
    let created_sess: Value = serde_json::from_slice(&new_out.stdout).unwrap();
    let created_id = created_sess["id"].as_str().unwrap().to_owned();
    assert_eq!(created_sess["name"], "cli-test");

    let attach_out = Command::new(bin_path())
        .args(["attach", "cli-test"])
        .env("HOME", tmp.path())
        .env("OUTPOST_FORCE_OSC", "1")
        .output()
        .await
        .unwrap();
    assert!(attach_out.status.success());
    let stdout_str = String::from_utf8_lossy(&attach_out.stdout);
    let osc_start = stdout_str.find("\x1b]7770;").expect("OSC 7770 emitted");
    let osc_end = stdout_str[osc_start..].find('\x07').unwrap() + osc_start;
    let payload = &stdout_str[osc_start + "\x1b]7770;".len()..osc_end];
    let parsed_req = parse_open_session_osc_data(payload).expect("valid OSC 7770 payload");
    assert_eq!(parsed_req.session_id, created_id);
    assert_eq!(parsed_req.name.as_deref(), Some("cli-test"));

    // 5b) Directory shorthand `outpost .` behaves like `outpost new .`, and `--help` exits 0.
    let dot_work = tmp.path().join("dot-project");
    fs::create_dir_all(&dot_work).unwrap();
    let dot_out = Command::new(bin_path())
        .current_dir(&dot_work)
        .args([".", "-t", "claude", "--yes", "--no-open", "--json"])
        .env("HOME", tmp.path())
        .env("PATH", &path_env)
        .output()
        .await
        .unwrap();
    assert!(
        dot_out.status.success(),
        "outpost . failed: {}",
        String::from_utf8_lossy(&dot_out.stderr)
    );
    let dot_sess: Value = serde_json::from_slice(&dot_out.stdout).unwrap();
    assert_eq!(dot_sess["name"], "dot-project");
    assert_eq!(dot_sess["rootDir"], dot_work.to_string_lossy().as_ref());

    let help_out = Command::new(bin_path())
        .args(["--help"])
        .env("HOME", tmp.path())
        .output()
        .await
        .unwrap();
    assert!(help_out.status.success());
    assert!(String::from_utf8_lossy(&help_out.stdout).contains(". | DIR [OPTIONS]"));

    let bad_out = Command::new(bin_path())
        .current_dir(&dot_work)
        .args(["definitely-not-a-command"])
        .env("HOME", tmp.path())
        .output()
        .await
        .unwrap();
    assert!(!bad_out.status.success());
}

#[tokio::test]
async fn terminal_chat_cross_interface_view_tails_live_terminal_and_transcript() {
    let tmp = tempfile::tempdir().unwrap();
    let state = StateDir::from_path(tmp.path().join(".outpost"));
    state.ensure_private().unwrap();
    let work = tmp.path().join("term-work");
    let claude_dir = tmp.path().join("claude-home");
    let proj_dir = claude_dir.join("projects").join("demo");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&proj_dir).unwrap();

    let sid = Uuid::new_v4().to_string();
    let conv_id = Uuid::new_v4().to_string();
    let transcript = proj_dir.join(format!("{conv_id}.jsonl"));
    fs::write(
        &transcript,
        format!(
            "{{\"type\":\"user\",\"uuid\":\"u1\",\"sessionId\":\"{conv_id}\",\"cwd\":\"{}\",\"timestamp\":\"2026-12-09T00:00:01Z\",\"message\":{{\"role\":\"user\",\"content\":\"hello from transcript\"}}}}\n\
             {{\"type\":\"assistant\",\"uuid\":\"a1\",\"sessionId\":\"{conv_id}\",\"cwd\":\"{}\",\"timestamp\":\"2026-12-09T00:00:02Z\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"answer from transcript\"}}]}}}}\n",
            work.display(),
            work.display(),
        ),
    )
    .unwrap();

    let mut sess = sample_session(
        &sid,
        HarnessId::Claude,
        &work,
        get_harness(HarnessId::Claude).storage(claude_dir.to_string_lossy().into_owned()),
    );
    sess.conversation = Some(conv_id.clone());
    sess.conversations.push(StoredConversation {
        id: conv_id.clone(),
        tool: HarnessId::Claude,
        started_at: now_iso(),
        moved_to: None,
    });
    MachineDb::open(&state).unwrap().insert_session(&sess, None).unwrap();

    let sock_rel = StateDir::terminal_socket_rel(&sid);
    let cfg = TerminalServeConfig {
        socket: sock_rel.clone(),
        session: sid.clone(),
        revision: 1,
        command: vec!["/bin/sh".into(), "-c".into(), "cat".into()],
        cwd: work.to_string_lossy().into_owned(),
        env: std::env::vars().collect(),
        cols: 80,
        rows: 24,
        scrollback: None,
        conversation: conv_id.clone(),
        proxy: None,
    };

    let st_bg = state.clone();
    let term_task = tokio::spawn(async move { serve_terminal_with_config(st_bg, cfg).await });

    let mut child_pid = None;
    for _ in 0..60 {
        if let Ok(Some(st)) =
            ipc::request(&state, &sock_rel, &json!({ "type": "status" }), Duration::from_secs(2))
                .await
            && let Some(pid) = st.get("pid").and_then(Value::as_u64)
        {
            child_pid = Some(pid as u32);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let pid = child_pid.expect("terminal daemon should start and report pid");

    let tc = spawn_terminal_chat(state.clone(), sess, pid);
    let (rd, mut wr) = tokio::io::split(tc);
    let mut frames = FramedRead::new(rd, FrameCodec::new());

    let hello = Frame::control(Bytes::from(
        serde_json::to_vec(&json!({ "type": "hello", "protocol": CHAT_HOST_PROTOCOL_VERSION }))
            .unwrap(),
    ))
    .encode();
    wr.write_all(&hello).await.unwrap();
    wr.flush().await.unwrap();

    let mut saw_welcome = false;
    let mut collected = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        if let Ok(Some(Ok(f))) =
            tokio::time::timeout(Duration::from_secs(1), frames.next()).await
            && let Ok(msg) = serde_json::from_slice::<ChatHostMessage>(&f.payload)
        {
            match msg {
                ChatHostMessage::Welcome { info, journal, .. } => {
                    assert_eq!(info.state, ChatHostState::Ready);
                    saw_welcome = true;
                    collected.push_str(&serde_json::to_string(&journal.entries).unwrap());
                    if collected.contains("answer from transcript") {
                        break;
                    }
                }
                ChatHostMessage::Entry { entry } => {
                    collected.push_str(&serde_json::to_string(&entry).unwrap());
                    if collected.contains("answer from transcript") {
                        break;
                    }
                }
                _ => {}
            }
        }
    }
    assert!(saw_welcome, "TerminalChat should emit welcome");
    assert!(
        collected.contains("hello from transcript") && collected.contains("answer from transcript"),
        "TerminalChat should surface transcript messages, got: {collected}"
    );

    let _ = ipc::request(&state, &sock_rel, &json!({ "type": "stop" }), Duration::from_secs(3)).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), term_task).await;
}

#[tokio::test]
async fn codex_stop_publishes_a_sandboxed_snapshot_only_for_the_current_thread() {
    use outpost_machine::files::{content_path, list_files};
    use outpost_protocol::files::SessionFileSource;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let state = StateDir::from_path(root.join(".outpost"));
    let id = Uuid::new_v4().to_string();
    let thread = "018cc251-f400-7000-8000-000000000001";
    let mut session = sample_session(&id, HarnessId::Codex, root, BTreeMap::new());
    session.conversation = Some(thread.to_owned());
    MachineDb::open(&state).unwrap().insert_session(&session, None).unwrap();
    fs::create_dir(root.join("work")).unwrap();
    let path = root.join("work/plot.html");
    fs::write(&path, r#"<script>window.example = "</iframe>"</script>"#).unwrap();
    let data = json!({ "path": path, "title": "Test</title><script>attack()</script>", "mode": "wide" });
    let reference = format!("\u{e200}visualize\u{e202}{data}\u{e201}");
    for current in ["018cc251-f400-7000-8000-000000000002", thread] {
        let input = json!({
            "session_id":current, "hook_event_name":"Stop",
            "last_assistant_message":format!("Result\n\n{reference}\n{reference}"),
        });
        let mut child = Command::new(bin_path())
            .arg("hook")
            .env("OUTPOST_DRIVER", "terminal")
            .env("OUTPOST_SESSION_ID", &id)
            .env("OUTPOST_STATE_DIRECTORY", state.root())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).await.unwrap();
        let result = child.wait_with_output().await.unwrap();
        assert!(result.status.success());
        if current != thread {
            assert!(result.stdout.is_empty() && list_files(&state, &id).is_empty());
        } else {
            let message: Value = serde_json::from_slice(&result.stdout).unwrap();
            assert!(message["systemMessage"].as_str().unwrap().contains("Session files"));
        }
    }
    fs::remove_file(path).unwrap();
    let files = list_files(&state, &id);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].name, "plot.viz.html");
    assert_eq!(files[0].source, SessionFileSource::Published);
    let html = fs::read_to_string(content_path(&state, &id, &files[0])).unwrap();
    assert!(html.contains("window.example") && html.contains("--viz-series-1"));
    assert!(html.contains("max-width:none") && html.contains("default-src 'none'"));
    assert!(html.contains(r#"<iframe sandbox="allow-scripts""#));
    assert_eq!(html.matches("</iframe>").count(), 1);
    assert!(!html.contains("<script>"));
    assert!(!html.contains("__INLINE_VISUALIZATION_FRAGMENT__"));
}
