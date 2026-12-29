//! End-to-end live verification of max context window overrides against all 8 real installed
//! harness binaries (`claude`, `codex`, `kimi`, `dsh`, `agy`, `pi`, `omp`, `opencode`).
//!
//! Run explicitly when the harness CLIs are installed on PATH:
//! `cargo test -p outpost-machine --test context_window_live -- --ignored --nocapture`

#![cfg(unix)]

use outpost_machine::db::StoredSession;
use outpost_machine::harnesses::{
    get_harness, pi, LaunchContext, StdioLaunchServer,
};
use outpost_machine::state::{home_dir, StateDir};
use outpost_protocol::harness::{DriverKind, HarnessId};
use outpost_protocol::provider::{Provider, ProviderApi};
use outpost_protocol::session::{
    parse_context_window, DeliveryMode, LaunchSettings, SessionConfig,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;

fn make_ctx(
    tmp: &Path,
    tool: HarnessId,
    model: Option<&str>,
    context_window: Option<u64>,
    provider: Option<Provider>,
) -> LaunchContext {
    let mut storage = BTreeMap::new();
    storage.insert(
        tool.storage_key().to_owned(),
        tmp.join("store").to_string_lossy().into_owned(),
    );
    LaunchContext {
        state: StateDir::from_path(tmp.join("state")),
        session: StoredSession {
            id: "sess-ctx".into(),
            name: "ctx-test".into(),
            tool,
            root_dir: tmp.to_string_lossy().into_owned(),
            created_at: "2026-12-25T00:00:00Z".into(),
            last_connected_at: None,
            storage,
            delivery: DeliveryMode::Auto,
            config: SessionConfig {
                revision: 1,
                launch: LaunchSettings {
                    model: model.map(str::to_owned),
                    context_window,
                    ..Default::default()
                },
            },
            conversation: None,
            conversations: Vec::new(),
        },
        conversation: String::new(),
        executable: PathBuf::from(format!("/usr/bin/{}", tool.definition().command)),
        environment: BTreeMap::new(),
        outpost: StdioLaunchServer {
            name: "outpost".into(),
            command: "/usr/bin/outpost-terminal".into(),
            args: vec!["mcp".into()],
            env: BTreeMap::new(),
        },
        servers: Vec::new(),
        hook: vec!["/usr/bin/outpost-terminal".into(), "hook".into()],
        provider,
    }
}

fn sample_provider(api: ProviderApi, model: Option<&str>) -> Provider {
    Provider {
        id: "11111111111111111111111111111111".into(),
        name: "Gateway".into(),
        api,
        base_url: "https://gw.example.com/v1".into(),
        model: model.map(str::to_owned),
        skip_tls_verify: false,
        api_key: "sk-test-key-1234567890".into(),
    }
}

#[tokio::test]
#[ignore]
async fn live_verify_codex_context_window_override() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let body = concat!(
            "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"status\":\"in_progress\"}}\n\n",
            "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"id\":\"msg_1\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}}\n\n",
            "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"usage\":{\"input_tokens\":1000,\"output_tokens\":5,\"total_tokens\":1005}}}\n\n"
        );
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let resp = resp.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let _ = sock.read(&mut buf).await;
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();
    let codex = get_harness(HarnessId::Codex);
    let base_env: BTreeMap<String, String> = std::env::vars().collect();

    for (raw, expected_cfg, expected_usable, expect_catalog) in [
        ("200K", 200_000u64, 190_000u64, false),
        ("800K", 800_000u64, 760_000u64, true),
    ] {
        let tokens = parse_context_window(raw).unwrap();
        let mut prov = sample_provider(ProviderApi::OpenAiResponses, Some("DeepSeek-V4.1-Flash-1214"));
        prov.base_url = format!("http://127.0.0.1:{mock_port}/v1");
        let mut ctx = make_ctx(
            tmp.path(),
            HarnessId::Codex,
            Some("DeepSeek-V4.1-Flash-1214"),
            Some(tokens),
            Some(prov.clone()),
        );
        ctx.environment = base_env.clone();
        let codex_home = tmp.path().join(format!("codex_only_{raw}"));
        std::fs::create_dir_all(&codex_home).unwrap();
        ctx.environment.insert("CODEX_HOME".into(), codex_home.to_string_lossy().into_owned());
        let pl = codex.provider(&ctx, &prov).await.unwrap();
        ctx.environment.extend(pl.env);
        let settings_args = codex.settings(&ctx);
        assert_eq!(
            settings_args.iter().any(|a| a.starts_with("model_catalog_json=")),
            expect_catalog,
            "codex ({raw}) model_catalog_json presence mismatch: {settings_args:?}"
        );
        let mut args = vec!["app-server".to_owned()];
        args.extend(settings_args);
        args.extend(pl.args);

        let mut child = Command::new("codex")
            .args(&args)
            .current_dir(tmp.path())
            .env_clear()
            .envs(&ctx.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"clientInfo\":{\"name\":\"outpost-test\",\"version\":\"1.0\"},\"capabilities\":{\"experimentalApi\":true}}}\n")
            .await
            .unwrap();
        stdin.flush().await.unwrap();
        for _ in 0..20 {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 { break; }
            if let Ok(v) = serde_json::from_str::<Value>(&line) && v.get("id").and_then(Value::as_u64) == Some(1) {
                break;
            }
        }
        stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"initialized\",\"params\":{}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"config/read\",\"params\":{}}\n")
            .await
            .unwrap();
        stdin.flush().await.unwrap();
        let mut seen_cfg = None;
        for _ in 0..20 {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 { break; }
            if let Ok(v) = serde_json::from_str::<Value>(&line) && v.get("id").and_then(Value::as_u64) == Some(2) {
                seen_cfg = v["result"]["config"]["model_context_window"].as_u64();
                break;
            }
        }
        assert_eq!(seen_cfg, Some(expected_cfg));

        let start_req = json!({"jsonrpc":"2.0","id":3,"method":"thread/start","params":{"cwd":tmp.path()}});
        stdin.write_all(format!("{start_req}\n").as_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
        let mut tid = None;
        for _ in 0..30 {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 { break; }
            if let Ok(v) = serde_json::from_str::<Value>(&line) && v.get("id").and_then(Value::as_u64) == Some(3) {
                tid = v["result"]["thread"]["id"].as_str().map(str::to_owned);
                break;
            }
        }
        let tid = tid.expect("thread/start returned thread id");
        let turn_req = json!({"jsonrpc":"2.0","id":4,"method":"turn/start","params":{"threadId":tid,"input":[{"type":"text","text":"hi"}]}});
        stdin.write_all(format!("{turn_req}\n").as_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
        let mut seen_usable = None;
        for _ in 0..60 {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 { break; }
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && v.get("method").and_then(Value::as_str) == Some("thread/tokenUsage/updated")
            {
                seen_usable = v["params"]["tokenUsage"]["modelContextWindow"].as_u64();
                break;
            }
        }
        let _ = child.kill().await;
        assert_eq!(seen_usable, Some(expected_usable), "codex ({raw}) effective modelContextWindow mismatch");
        eprintln!("[PASS] Codex ({raw}) -> config={expected_cfg}, modelContextWindow={expected_usable}");
    }
}

#[tokio::test]
#[ignore]
async fn live_verify_all_eight_harnesses_context_window() {
    let home = home_dir();
    let path_env = format!(
        "{}:{}:{}",
        home.join(".kimi-code/bin").display(),
        home.join(".local/bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let base_env = || -> BTreeMap<String, String> {
        let mut env: BTreeMap<String, String> = std::env::vars().collect();
        env.insert("PATH".into(), path_env.clone());
        env
    };

    // Tiny local HTTP mock server supporting Anthropic SSE (Claude) and OpenAI SSE (Kimi / AGY).
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_port = listener.local_addr().unwrap().port();
    let mock_hits = Arc::new(AtomicUsize::new(0));
    let mock_mode = Arc::new(tokio::sync::Mutex::new(String::from("anthropic")));
    let hits_bg = mock_hits.clone();
    let mode_bg = mock_mode.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let hits = hits_bg.clone();
            let mode = mode_bg.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 65536];
                let _ = sock.read(&mut buf).await;
                let n = hits.fetch_add(1, Ordering::SeqCst) + 1;
                let cur_mode = mode.lock().await.clone();
                let body = match cur_mode.as_str() {
                    "codex_responses" => concat!(
                        "event: response.created\ndata: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\",\"status\":\"in_progress\"}}\n\n",
                        "event: response.output_item.done\ndata: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"message\",\"id\":\"msg_1\",\"role\":\"assistant\",\"content\":[{\"type\":\"output_text\",\"text\":\"ok\"}]}}\n\n",
                        "event: response.completed\ndata: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\",\"status\":\"completed\",\"usage\":{\"input_tokens\":1000,\"output_tokens\":5,\"total_tokens\":1005}}}\n\n"
                    )
                    .to_string(),
                    "anthropic" => concat!(
                        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"my-custom-model\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n",
                        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
                        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":2}}\n\n",
                        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
                    )
                    .to_string(),
                    "kimi_tool_then_stop" => {
                        if n == 1 {
                            concat!(
                                "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"test-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":null,\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"ReadFile\",\"arguments\":\"{\\\"path\\\":\\\"/nonexistent_probe\\\"}\"}}]},\"finish_reason\":null}]}\n\n",
                                "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"test-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":45000,\"completion_tokens\":10,\"total_tokens\":45010}}\n\n",
                                "data: [DONE]\n\n"
                            )
                            .to_string()
                        } else {
                            concat!(
                                "data: {\"id\":\"c2\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"test-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"done\"},\"finish_reason\":null}]}\n\n",
                                "data: {\"id\":\"c2\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"test-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":2,\"total_tokens\":102}}\n\n",
                                "data: [DONE]\n\n"
                            )
                            .to_string()
                        }
                    }
                    _ => concat!(
                        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gemini-2.5-pro\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"gemini-2.5-pro\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":150000,\"completion_tokens\":10,\"total_tokens\":150010}}\n\n",
                        "data: [DONE]\n\n"
                    )
                    .to_string(),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
                let _ = sock.shutdown().await;
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();

    // === 1. CLAUDE CODE ===
    *mock_mode.lock().await = "anthropic".into();
    let claude = get_harness(HarnessId::Claude);
    for (raw, expected) in [("500K", 500_000u64), ("1M", 1_000_000u64)] {
        let tokens = parse_context_window(raw).unwrap();
        let mut prov = sample_provider(ProviderApi::Anthropic, Some("my-custom-model"));
        prov.base_url = format!("http://127.0.0.1:{mock_port}");
        let mut ctx = make_ctx(tmp.path(), HarnessId::Claude, Some("my-custom-model"), Some(tokens), Some(prov.clone()));
        ctx.environment = base_env();
        ctx.environment.insert(
            "CLAUDE_CONFIG_DIR".into(),
            tmp.path().join(format!("claude_{raw}")).to_string_lossy().into_owned(),
        );
        let pl = claude.provider(&ctx, &prov).await.unwrap();
        for k in &pl.unset {
            ctx.environment.remove(k);
        }
        ctx.environment.extend(pl.env);
        claude.configure_launch(&mut ctx, DriverKind::Terminal).unwrap();

        let mut args = vec!["--print".into(), "--output-format".into(), "stream-json".into(), "--verbose".into()];
        args.extend(claude.settings(&ctx));
        args.push("hi".into());
        let out = Command::new("claude")
            .args(&args)
            .current_dir(tmp.path())
            .env_clear()
            .envs(&ctx.environment)
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "claude ({raw}) failed: {}", String::from_utf8_lossy(&out.stderr));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let ctx_win = stdout
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .find(|v| v.get("type").and_then(Value::as_str) == Some("result"))
            .and_then(|v| v["modelUsage"]["my-custom-model"]["contextWindow"].as_u64());
        assert_eq!(ctx_win, Some(expected), "claude ({raw}) contextWindow mismatch: {stdout}");
        eprintln!("[PASS] Claude ({raw}) -> modelUsage.contextWindow = {expected}");
    }

    // === 2. CODEX (custom model > 272k via model_catalog_json + live tokenUsage.modelContextWindow) ===
    *mock_mode.lock().await = "codex_responses".into();
    let codex = get_harness(HarnessId::Codex);
    for (raw, expected_cfg, expected_usable) in [
        ("200K", 200_000u64, 190_000u64),
        ("800K", 800_000u64, 760_000u64),
    ] {
        let tokens = parse_context_window(raw).unwrap();
        let mut prov = sample_provider(ProviderApi::OpenAiResponses, Some("DeepSeek-V4.1-Flash-1214"));
        prov.base_url = format!("http://127.0.0.1:{mock_port}/v1");
        let mut ctx = make_ctx(
            tmp.path(),
            HarnessId::Codex,
            Some("DeepSeek-V4.1-Flash-1214"),
            Some(tokens),
            Some(prov.clone()),
        );
        ctx.environment = base_env();
        let codex_home = tmp.path().join(format!("codex_{raw}"));
        std::fs::create_dir_all(&codex_home).unwrap();
        ctx.environment.insert("CODEX_HOME".into(), codex_home.to_string_lossy().into_owned());
        let pl = codex.provider(&ctx, &prov).await.unwrap();
        ctx.environment.extend(pl.env);
        let mut args = vec!["app-server".to_owned()];
        args.extend(codex.settings(&ctx));
        args.extend(pl.args);

        let mut child = Command::new("codex")
            .args(&args)
            .current_dir(tmp.path())
            .env_clear()
            .envs(&ctx.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"clientInfo\":{\"name\":\"outpost-test\",\"version\":\"1.0\"},\"capabilities\":{\"experimentalApi\":true}}}\n")
            .await
            .unwrap();
        stdin.flush().await.unwrap();
        for _ in 0..20 {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 { break; }
            if let Ok(v) = serde_json::from_str::<Value>(&line) && v.get("id").and_then(Value::as_u64) == Some(1) {
                break;
            }
        }
        stdin
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"initialized\",\"params\":{}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"config/read\",\"params\":{}}\n")
            .await
            .unwrap();
        stdin.flush().await.unwrap();
        let mut seen_cfg = None;
        for _ in 0..20 {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 { break; }
            if let Ok(v) = serde_json::from_str::<Value>(&line) && v.get("id").and_then(Value::as_u64) == Some(2) {
                seen_cfg = v["result"]["config"]["model_context_window"].as_u64();
                break;
            }
        }
        assert_eq!(seen_cfg, Some(expected_cfg), "codex ({raw}) config/read mismatch");

        let start_req = json!({"jsonrpc":"2.0","id":3,"method":"thread/start","params":{"cwd":tmp.path()}});
        stdin.write_all(format!("{start_req}\n").as_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
        let mut thread_id = None;
        for _ in 0..30 {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 { break; }
            if let Ok(v) = serde_json::from_str::<Value>(&line) && v.get("id").and_then(Value::as_u64) == Some(3) {
                thread_id = v["result"]["thread"]["id"].as_str().map(str::to_owned);
                break;
            }
        }
        let tid = thread_id.expect("codex thread/start returned thread id");
        let turn_req = json!({"jsonrpc":"2.0","id":4,"method":"turn/start","params":{"threadId":tid,"input":[{"type":"text","text":"hi"}]}});
        stdin.write_all(format!("{turn_req}\n").as_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
        let mut seen_usable = None;
        for _ in 0..60 {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 { break; }
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && v.get("method").and_then(Value::as_str) == Some("thread/tokenUsage/updated")
            {
                seen_usable = v["params"]["tokenUsage"]["modelContextWindow"].as_u64();
                break;
            }
        }
        let _ = child.kill().await;
        assert_eq!(
            seen_usable,
            Some(expected_usable),
            "codex ({raw}) effective modelContextWindow mismatch"
        );
        eprintln!("[PASS] Codex ({raw}) -> config={expected_cfg}, effective modelContextWindow={expected_usable}");
    }

    // === 3. KIMI CODE ===
    *mock_mode.lock().await = "kimi_tool_then_stop".into();
    let kimi = get_harness(HarnessId::Kimi);
    let mut kimi_counts = Vec::new();
    for raw in ["50k", "500K"] {
        mock_hits.store(0, Ordering::SeqCst);
        let tokens = parse_context_window(raw).unwrap();
        let mut prov = sample_provider(ProviderApi::OpenAiCompletions, Some("test-model"));
        prov.base_url = format!("http://127.0.0.1:{mock_port}/v1");
        let mut ctx = make_ctx(tmp.path(), HarnessId::Kimi, None, Some(tokens), Some(prov.clone()));
        ctx.environment = base_env();
        ctx.environment.insert(
            "KIMI_CODE_HOME".into(),
            tmp.path().join(format!("kimi_{raw}")).to_string_lossy().into_owned(),
        );
        let pl = kimi.provider(&ctx, &prov).await.unwrap();
        ctx.environment.extend(pl.env);
        kimi.configure_launch(&mut ctx, DriverKind::Terminal).unwrap();
        let out = Command::new("kimi")
            .args(["-p", "hi", "--output-format", "stream-json"])
            .current_dir(tmp.path())
            .env_clear()
            .envs(&ctx.environment)
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "kimi ({raw}) failed: {}", String::from_utf8_lossy(&out.stderr));
        kimi_counts.push((raw, mock_hits.load(Ordering::SeqCst)));
    }
    assert!(
        kimi_counts[0].1 > kimi_counts[1].1,
        "expected kimi 50k to trigger extra compaction call vs 500K: {kimi_counts:?}"
    );
    eprintln!(
        "[PASS] Kimi (50k vs 500K) -> compaction triggered at 50k ({} calls) and skipped at 500K ({} calls)",
        kimi_counts[0].1, kimi_counts[1].1
    );

    // === 4. DEEPSEEK HARNESS (dsh) — default provider + 3rd-party OpenAI + 3rd-party Gemini ===
    let dsh = get_harness(HarnessId::Deepseek);
    let mut dsh_default = make_ctx(tmp.path(), HarnessId::Deepseek, None, Some(parse_context_window("200k").unwrap()), None);
    dsh_default.environment = base_env();
    dsh.configure_launch(&mut dsh_default, DriverKind::Chat).unwrap();
    let out_def = Command::new("dsh")
        .args(["--profile", "acp", "--patch", &dsh_default.environment["OUTPOST_DSH_PATCH"], "--dump-config"])
        .env_clear()
        .envs(&dsh_default.environment)
        .output()
        .await
        .unwrap();
    assert!(out_def.status.success(), "dsh default failed: {}", String::from_utf8_lossy(&out_def.stderr));
    let dump_def = String::from_utf8_lossy(&out_def.stdout);
    assert!(
        dump_def.contains("defaultContextWindow: 200000") || dump_def.contains("\"defaultContextWindow\": 200000"),
        "{dump_def}"
    );

    for (api, raw, expected) in [
        (ProviderApi::OpenAiCompletions, "500K", 500_000u64),
        (ProviderApi::Gemini, "1M", 1_000_000u64),
    ] {
        let prov = sample_provider(api, Some("custom-dsh-model"));
        let mut ctx = make_ctx(tmp.path(), HarnessId::Deepseek, None, Some(parse_context_window(raw).unwrap()), Some(prov.clone()));
        ctx.environment = base_env();
        let pl = dsh.provider(&ctx, &prov).await.unwrap();
        ctx.environment.extend(pl.env);
        ctx.environment.extend(pl.chat_env);
        let out = Command::new("dsh")
            .args(["--profile", "acp", "--patch", &ctx.environment["OUTPOST_DSH_PATCH"], "--dump-config"])
            .env_clear()
            .envs(&ctx.environment)
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "dsh ({raw}) failed: {}", String::from_utf8_lossy(&out.stderr));
        let dump = String::from_utf8_lossy(&out.stdout);
        assert!(
            dump.contains(&format!("contextWindow: {expected}")) || dump.contains(&format!("\"contextWindow\": {expected}")),
            "{dump}"
        );
        eprintln!("[PASS] DeepSeek ({api:?}, {raw}) -> dsh --dump-config has contextWindow={expected}");
    }
    eprintln!("[PASS] DeepSeek (default provider, 200k) -> dsh --dump-config has defaultContextWindow=200000");

    // === 5. ANTIGRAVITY CLI (agy) ===
    *mock_mode.lock().await = "agy".into();
    let agy = get_harness(HarnessId::Antigravity);
    let mut agy_counts = Vec::new();
    for raw in ["100k", "500K"] {
        mock_hits.store(0, Ordering::SeqCst);
        let tokens = parse_context_window(raw).unwrap();
        let mut prov = sample_provider(ProviderApi::OpenAiCompletions, Some("gemini-2.5-pro"));
        prov.base_url = format!("http://127.0.0.1:{mock_port}/v1");
        let mut ctx = make_ctx(tmp.path(), HarnessId::Antigravity, Some("gemini-2.5-pro"), Some(tokens), Some(prov.clone()));
        ctx.environment = base_env();
        ctx.environment.insert(
            "ANTIGRAVITY_GEMINI_DIR".into(),
            tmp.path().join(format!("agy_{raw}")).to_string_lossy().into_owned(),
        );
        let pl = agy.provider(&ctx, &prov).await.unwrap();
        ctx.environment.extend(pl.env);
        agy.configure_launch(&mut ctx, DriverKind::Chat).unwrap();

        let mut child = Command::new("agy")
            .args(["acp"])
            .current_dir(tmp.path())
            .env_clear()
            .envs(&ctx.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        async fn send_json(stdin: &mut tokio::process::ChildStdin, msg: Value) {
            let s = format!("{}\n", serde_json::to_string(&msg).unwrap());
            stdin.write_all(s.as_bytes()).await.unwrap();
            stdin.flush().await.unwrap();
        }
        send_json(&mut stdin, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":1,"clientCapabilities":{}}})).await;
        reader.read_line(&mut line).await.unwrap();
        send_json(&mut stdin, json!({"jsonrpc":"2.0","id":2,"method":"session/new","params":{"cwd":tmp.path().to_string_lossy(),"mcpServers":[]}})).await;
        let mut sid = String::new();
        for _ in 0..50 {
            line.clear();
            reader.read_line(&mut line).await.unwrap();
            if let Ok(v) = serde_json::from_str::<Value>(&line) && v.get("id").and_then(Value::as_u64) == Some(2) {
                sid = v["result"]["sessionId"].as_str().unwrap().to_owned();
                break;
            }
        }
        for (req_id, prompt) in [(3u64, "turn 1"), (4u64, "turn 2")] {
            send_json(&mut stdin, json!({"jsonrpc":"2.0","id":req_id,"method":"session/prompt","params":{"sessionId":sid,"prompt":[{"type":"text","text":prompt}]}})).await;
            for _ in 0..150 {
                line.clear();
                if reader.read_line(&mut line).await.unwrap() == 0 { break; }
                if let Ok(v) = serde_json::from_str::<Value>(&line) && v.get("id").and_then(Value::as_u64) == Some(req_id) {
                    break;
                }
            }
        }
        let _ = child.kill().await;
        agy_counts.push((raw, mock_hits.load(Ordering::SeqCst)));
    }
    assert!(
        agy_counts[0].1 > agy_counts[1].1,
        "expected agy 100k to trigger compaction vs 500K: {agy_counts:?}"
    );
    eprintln!(
        "[PASS] Antigravity (100k vs 500K) -> auto-compact triggered at 100k ({} calls) and skipped at 500K ({} calls)",
        agy_counts[0].1, agy_counts[1].1
    );

    // === 6. PI (custom provider 500K + built-in model 1M) ===
    let pi_h = get_harness(HarnessId::Pi);
    let ext = pi::pi_extension_path(&StateDir::from_path(tmp.path().join("state"))).unwrap();
    for (with_prov, raw, expected) in [(true, "500K", 500_000u64), (false, "1M", 1_000_000u64)] {
        let tokens = parse_context_window(raw).unwrap();
        let prov = with_prov.then(|| sample_provider(ProviderApi::Anthropic, Some("my-pi-model")));
        let model_opt = if with_prov { None } else { Some("anthropic/claude-sonnet-4-5") };
        let mut ctx = make_ctx(tmp.path(), HarnessId::Pi, model_opt, Some(tokens), prov.clone());
        ctx.environment = base_env();
        ctx.environment.insert(
            "PI_CODING_AGENT_DIR".into(),
            tmp.path().join(format!("pi_{raw}")).to_string_lossy().into_owned(),
        );
        let mut args = vec!["--no-session".into(), "--mode".into(), "rpc".into(), "-e".into(), ext.to_string_lossy().into_owned()];
        if let Some(ref p) = prov {
            let pl = pi_h.provider(&ctx, p).await.unwrap();
            ctx.environment.extend(pl.env);
            args.extend(pl.args);
        } else {
            args.extend(pi_h.settings(&ctx));
        }
        pi_h.configure_launch(&mut ctx, DriverKind::Terminal).unwrap();
        let mut child = Command::new("pi")
            .args(&args)
            .current_dir(tmp.path())
            .env_clear()
            .envs(&ctx.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        stdin.write_all(b"{\"id\":\"1\",\"type\":\"get_state\"}\n").await.unwrap();
        stdin.flush().await.unwrap();
        let mut seen = None;
        let mut line = String::new();
        for _ in 0..30 {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 { break; }
            if let Ok(v) = serde_json::from_str::<Value>(&line) && v.get("id").and_then(Value::as_str) == Some("1") {
                seen = v["data"]["model"]["contextWindow"].as_u64();
                break;
            }
        }
        let _ = child.kill().await;
        assert_eq!(seen, Some(expected), "pi (prov={with_prov}, {raw}) contextWindow mismatch");
        eprintln!("[PASS] Pi (provider={with_prov}, {raw}) -> get_state model.contextWindow = {expected}");
    }

    // === 7. OMP (custom provider 500K + built-in model 200k + Chat ACP -e wiring) ===
    let omp = get_harness(HarnessId::Omp);
    {
        let tokens = parse_context_window("500K").unwrap();
        let prov = sample_provider(ProviderApi::Anthropic, Some("my-omp-model"));
        let mut ctx = make_ctx(tmp.path(), HarnessId::Omp, None, Some(tokens), Some(prov.clone()));
        ctx.environment = base_env();
        ctx.environment.insert(
            "PI_CODING_AGENT_DIR".into(),
            tmp.path().join("omp_prov").to_string_lossy().into_owned(),
        );
        let pl = omp.provider(&ctx, &prov).await.unwrap();
        ctx.environment.extend(pl.env);
        omp.configure_launch(&mut ctx, DriverKind::Terminal).unwrap();
        let mut child = Command::new("omp")
            .args(["--no-session", "--mode", "rpc", "-e", &ext.to_string_lossy()])
            .current_dir(tmp.path())
            .env_clear()
            .envs(&ctx.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        stdin.write_all(b"{\"id\":\"1\",\"type\":\"get_available_models\"}\n").await.unwrap();
        stdin.flush().await.unwrap();
        let mut seen = None;
        let mut line = String::new();
        for _ in 0..40 {
            line.clear();
            if reader.read_line(&mut line).await.unwrap() == 0 { break; }
            if let Ok(v) = serde_json::from_str::<Value>(&line) && v.get("id").and_then(Value::as_str) == Some("1") {
                seen = v["data"]["models"]
                    .as_array()
                    .and_then(|arr| arr.iter().find(|m| m["provider"] == "outpost" && m["id"] == "my-omp-model"))
                    .and_then(|m| m["contextWindow"].as_u64());
                break;
            }
        }
        let _ = child.kill().await;
        assert_eq!(seen, Some(500_000), "omp custom provider contextWindow mismatch");
        eprintln!("[PASS] omp (provider=true, 500K) -> get_available_models contextWindow = 500000");

        let tokens2 = parse_context_window("200k").unwrap();
        let mut ctx2 = make_ctx(tmp.path(), HarnessId::Omp, Some("anthropic/claude-sonnet-4-5"), Some(tokens2), None);
        ctx2.environment = base_env();
        ctx2.environment.insert(
            "PI_CODING_AGENT_DIR".into(),
            tmp.path().join("omp_builtin").to_string_lossy().into_owned(),
        );
        ctx2.environment.insert("ANTHROPIC_API_KEY".into(), "sk-ant-test".into());
        omp.configure_launch(&mut ctx2, DriverKind::Chat).unwrap();
        let mut omp_args2 = vec!["--no-session".into(), "--mode".into(), "rpc".into(), "-e".into(), ext.to_string_lossy().into_owned()];
        omp_args2.extend(omp.settings(&ctx2));
        let mut child2 = Command::new("omp")
            .args(&omp_args2)
            .current_dir(tmp.path())
            .env_clear()
            .envs(&ctx2.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin2 = child2.stdin.take().unwrap();
        let mut reader2 = BufReader::new(child2.stdout.take().unwrap());
        let mut seen2 = None;
        let mut seen2_usage = None;
        for _ in 0..40 {
            line.clear();
            if reader2.read_line(&mut line).await.unwrap() == 0 { break; }
            if let Ok(v) = serde_json::from_str::<Value>(&line) {
                if v.get("type").and_then(Value::as_str) == Some("ready") {
                    stdin2.write_all(b"{\"id\":\"2\",\"type\":\"get_state\"}\n").await.unwrap();
                    stdin2.flush().await.unwrap();
                }
                if v.get("id").and_then(Value::as_str) == Some("2") {
                    seen2 = v["data"]["model"]["contextWindow"].as_u64();
                    seen2_usage = v["data"]["contextUsage"]["contextWindow"].as_u64();
                    break;
                }
            }
        }
        let _ = child2.kill().await;
        assert_eq!(seen2, Some(200_000), "omp built-in model contextWindow mismatch");
        assert_eq!(seen2_usage, Some(200_000), "omp built-in contextUsage.contextWindow mismatch");
        eprintln!("[PASS] omp (provider=false, 200k) -> get_state model & contextUsage contextWindow = 200000");

        let chat_cmd = omp.chat(&ctx2.state, Path::new("omp"), Some(&ctx2)).unwrap();
        let mut child3 = Command::new(&chat_cmd.command[0])
            .args(&chat_cmd.command[1..])
            .current_dir(tmp.path())
            .env_clear()
            .envs(&ctx2.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin3 = child3.stdin.take().unwrap();
        let mut reader3 = BufReader::new(child3.stdout.take().unwrap());
        stdin3
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1,\"clientCapabilities\":{}}}\n")
            .await
            .unwrap();
        stdin3.flush().await.unwrap();
        let mut ok_init = false;
        for _ in 0..20 {
            line.clear();
            if reader3.read_line(&mut line).await.unwrap() == 0 { break; }
            if let Ok(v) = serde_json::from_str::<Value>(&line) && v.get("id").and_then(Value::as_u64) == Some(1) && v.get("result").is_some() {
                ok_init = true;
                break;
            }
        }
        let _ = child3.kill().await;
        assert!(ok_init, "omp --mode acp -e outpost.js failed initialize");
        eprintln!("[PASS] omp Chat (ACP -e outpost.js) -> initialize succeeded");
    }

    // === 8. OPENCODE (custom provider 500K/1M + built-in provider/model 200k) ===
    let oc = get_harness(HarnessId::Opencode);
    for (raw, expected) in [("500K", 500_000u64), ("1M", 1_000_000u64)] {
        let tokens = parse_context_window(raw).unwrap();
        let prov = sample_provider(ProviderApi::Anthropic, Some("my-oc-model"));
        let mut ctx = make_ctx(tmp.path(), HarnessId::Opencode, None, Some(tokens), Some(prov.clone()));
        ctx.environment = base_env();
        ctx.environment.insert(
            "XDG_DATA_HOME".into(),
            tmp.path().join(format!("oc_data_{raw}")).to_string_lossy().into_owned(),
        );
        let pl = oc.provider(&ctx, &prov).await.unwrap();
        ctx.environment.extend(pl.env);
        oc.configure_launch(&mut ctx, DriverKind::Terminal).unwrap();

        let out = Command::new("opencode")
            .args(["models", "outpost", "--verbose"])
            .current_dir(tmp.path())
            .env_clear()
            .envs(&ctx.environment)
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "opencode ({raw}) failed: {}", String::from_utf8_lossy(&out.stderr));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let start = stdout.find('{').expect("expected JSON object from opencode models --verbose");
        let model_json: Value = serde_json::from_str(&stdout[start..]).unwrap();
        assert_eq!(model_json["limit"]["context"].as_u64(), Some(expected), "{stdout}");
        assert_eq!(model_json["limit"]["output"].as_u64(), Some(65_536), "{stdout}");
        eprintln!("[PASS] OpenCode (provider=true, {raw}) -> models outpost limit.context = {expected}");
    }
    {
        let tokens = parse_context_window("200k").unwrap();
        let mut ctx = make_ctx(tmp.path(), HarnessId::Opencode, Some("anthropic/claude-sonnet-4-6"), Some(tokens), None);
        ctx.environment = base_env();
        ctx.environment.insert("ANTHROPIC_API_KEY".into(), "sk-ant-test".into());
        ctx.environment.insert(
            "XDG_DATA_HOME".into(),
            tmp.path().join("oc_data_builtin").to_string_lossy().into_owned(),
        );
        oc.configure_launch(&mut ctx, DriverKind::Terminal).unwrap();
        let out = Command::new("opencode")
            .args(["models", "anthropic", "--verbose"])
            .current_dir(tmp.path())
            .env_clear()
            .envs(&ctx.environment)
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "opencode builtin failed: {}", String::from_utf8_lossy(&out.stderr));
        let stdout = String::from_utf8_lossy(&out.stdout);
        let idx = stdout.find("anthropic/claude-sonnet-4-6\n").expect("missing claude-sonnet-4-6 in opencode models output");
        let rest = &stdout[idx..];
        let open = rest.find('{').unwrap();
        let mut depth = 0usize;
        let mut end = open;
        for (i, ch) in rest[open..].char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = open + i + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        let model_json: Value = serde_json::from_str(&rest[open..end]).unwrap();
        assert_eq!(model_json["limit"]["context"].as_u64(), Some(200_000));
        assert_eq!(model_json["limit"]["output"].as_u64(), Some(50_000));
        assert_eq!(model_json["capabilities"]["reasoning"].as_bool(), Some(true));
        assert_eq!(model_json["capabilities"]["attachment"].as_bool(), Some(true));
        eprintln!("[PASS] OpenCode (built-in anthropic/claude-sonnet-4-6, 200k) -> limit.context = 200000, reasoning = true, attachment = true");
    }
}
