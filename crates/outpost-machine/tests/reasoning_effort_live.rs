//! End-to-end live verification of reasoning effort overrides against all 8 real installed
//! harness binaries (`claude`, `codex`, `kimi`, `dsh`, `agy`, `pi`, `omp`, `opencode`).
//!
//! Run explicitly when the harness CLIs are installed on PATH:
//! `cargo test -p outpost-machine --test reasoning_effort_live -- --ignored --nocapture`

#![cfg(unix)]

use outpost_machine::db::StoredSession;
use outpost_machine::harnesses::{get_harness, pi, LaunchContext, StdioLaunchServer};
use outpost_machine::state::{home_dir, StateDir};
use outpost_protocol::harness::{DriverKind, HarnessId};
use outpost_protocol::provider::{Provider, ProviderApi};
use outpost_protocol::session::{
    parse_reasoning_effort, DeliveryMode, LaunchSettings, SessionConfig,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::process::Command;

fn make_ctx(
    tmp: &Path,
    tool: HarnessId,
    model: Option<&str>,
    reasoning_effort: Option<&str>,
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
            id: "sess-eff".into(),
            name: "eff-test".into(),
            tool,
            root_dir: tmp.to_string_lossy().into_owned(),
            created_at: "2026-12-28T00:00:00Z".into(),
            last_connected_at: None,
            storage,
            delivery: DeliveryMode::Auto,
            config: SessionConfig {
                revision: 1,
                launch: LaunchSettings {
                    model: model.map(str::to_owned),
                    reasoning_effort: reasoning_effort.map(|e| parse_reasoning_effort(e).unwrap()),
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

fn sample_provider(api: ProviderApi, base_url: &str, model: Option<&str>) -> Provider {
    Provider {
        id: "11111111111111111111111111111111".into(),
        name: "Gateway".into(),
        api,
        base_url: base_url.to_owned(),
        model: model.map(str::to_owned),
        skip_tls_verify: false,
        api_key: "sk-test-key-1234567890".into(),
    }
}

/// Read an HTTP/1.1 request with `Content-Length` (or chunked fallback) and return its JSON body.
async fn read_http_json(sock: &mut tokio::net::TcpStream) -> Option<Value> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 256 * 1024 {
            return None;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]);
    let content_len: usize = headers
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_len {
        let n = sock.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    serde_json::from_slice(&buf[header_end..buf.len().min(header_end + content_len)]).ok()
}

/// Drive an ACP stdio server through `initialize`, `session/new`, and optional `session/set_config_option`.
async fn acp_probe(
    program: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    cwd: &Path,
    set_thought_level: Option<&str>,
) -> (Value, Option<Value>) {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .env_clear()
        .envs(env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("spawn {program} {args:?}: {e}"));
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut stderr = child.stderr.take().unwrap();

    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": { "protocolVersion": 1, "clientCapabilities": {} }
    });
    stdin.write_all(format!("{init}\n").as_bytes()).await.unwrap();
    stdin.flush().await.unwrap();

    let mut new_resp: Option<Value> = None;
    let mut set_resp: Option<Value> = None;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(45);
    while tokio::time::Instant::now() < deadline {
        let Ok(Ok(Some(line))) =
            tokio::time::timeout(std::time::Duration::from_secs(30), stdout.next_line()).await
        else {
            break;
        };
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if v.get("id").and_then(Value::as_u64) == Some(1) {
            let new_req = json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "session/new",
                "params": { "cwd": cwd.to_string_lossy(), "mcpServers": [] }
            });
            stdin
                .write_all(format!("{new_req}\n").as_bytes())
                .await
                .unwrap();
            stdin.flush().await.unwrap();
        } else if v.get("id").and_then(Value::as_u64) == Some(2) {
            new_resp = Some(v.clone());
            if let Some(target_effort) = set_thought_level {
                let sid = v["result"]["sessionId"].as_str().unwrap_or("");
                let cfg_id = v["result"]["configOptions"]
                    .as_array()
                    .and_then(|arr| {
                        arr.iter()
                            .find(|o| o.get("category").and_then(Value::as_str) == Some("thought_level"))
                            .and_then(|o| o.get("id").and_then(Value::as_str))
                    })
                    .unwrap_or("thought_level");
                let set_req = json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "session/set_config_option",
                    "params": { "sessionId": sid, "configId": cfg_id, "value": target_effort }
                });
                stdin
                    .write_all(format!("{set_req}\n").as_bytes())
                    .await
                    .unwrap();
                stdin.flush().await.unwrap();
            } else {
                break;
            }
        } else if v.get("id").and_then(Value::as_u64) == Some(3) {
            set_resp = Some(v);
            break;
        }
    }
    let _ = child.kill().await;
    let _ = child.wait().await;
    if new_resp.is_none() || (set_thought_level.is_some() && set_resp.is_none()) {
        let mut err_buf = Vec::new();
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), stderr.read_to_end(&mut err_buf)).await;
        eprintln!("[WARN] acp_probe({program} {args:?}) stderr: {}", String::from_utf8_lossy(&err_buf));
    }
    (new_resp.unwrap_or(Value::Null), set_resp)
}

fn find_thought_level_current(resp: &Value) -> Option<String> {
    resp.get("result")
        .and_then(|r| r.get("configOptions"))
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|o| o.get("category").and_then(Value::as_str) == Some("thought_level"))
                .and_then(|o| o.get("currentValue").and_then(Value::as_str))
                .map(str::to_owned)
        })
}

#[tokio::test]
#[ignore]
async fn live_verify_all_eight_harnesses_reasoning_effort() {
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

    // Tiny local HTTP mock server recording incoming JSON bodies for Anthropic & OpenAI SSE calls.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_port = listener.local_addr().unwrap().port();
    let captured = Arc::new(tokio::sync::Mutex::new(Vec::<Value>::new()));
    let mock_mode = Arc::new(tokio::sync::Mutex::new(String::from("anthropic")));
    let cap_bg = captured.clone();
    let mode_bg = mock_mode.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let cap = cap_bg.clone();
            let mode = mode_bg.clone();
            tokio::spawn(async move {
                if let Some(body) = read_http_json(&mut sock).await {
                    cap.lock().await.push(body);
                }
                let cur_mode = mode.lock().await.clone();
                let sse = match cur_mode.as_str() {
                    "anthropic" => concat!(
                        "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-opus-5-5\",\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":1}}}\n\n",
                        "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                        "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
                        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
                        "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":2}}\n\n",
                        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
                    ),
                    _ => concat!(
                        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"my-model\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"ok\"},\"finish_reason\":null}]}\n\n",
                        "data: {\"id\":\"c1\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"my-model\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2,\"total_tokens\":12}}\n\n",
                        "data: [DONE]\n\n"
                    ),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    sse.len(),
                    sse
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    let tmp = tempfile::tempdir().unwrap();

    // =========================================================================
    // 1. CLAUDE CODE: Terminal `--effort <level>` + Chat `claude-agent-acp` `thought_level`
    // =========================================================================
    *mock_mode.lock().await = "anthropic".into();
    let claude = get_harness(HarnessId::Claude);
    for raw in ["low", "Max"] {
        captured.lock().await.clear();
        let expected = parse_reasoning_effort(raw).unwrap();
        let ctx = make_ctx(tmp.path(), HarnessId::Claude, Some("claude-opus-5-5"), Some(raw), None);
        let settings_args = claude.settings(&ctx);
        let mut env = base_env();
        env.insert("CLAUDE_CONFIG_DIR".into(), tmp.path().join("claude-cfg").to_string_lossy().into_owned());
        env.insert("ANTHROPIC_BASE_URL".into(), format!("http://127.0.0.1:{mock_port}"));
        env.insert("ANTHROPIC_API_KEY".into(), "sk-test-key-1234567890".into());
        env.remove("CLAUDE_CODE_EFFORT_LEVEL");
        env.remove("ANTHROPIC_AUTH_TOKEN");
        env.remove("CLAUDE_CODE_OAUTH_TOKEN");

        let mut args = settings_args;
        args.extend([
            "--print".into(),
            "--output-format".into(),
            "stream-json".into(),
            "--verbose".into(),
            "hi".into(),
        ]);
        let out = Command::new("claude")
            .args(&args)
            .env_clear()
            .envs(&env)
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "claude ({raw}) failed: {}", String::from_utf8_lossy(&out.stderr));
        let reqs = captured.lock().await;
        let sent_effort = reqs
            .iter()
            .find_map(|b| b.get("output_config")?.get("effort")?.as_str().map(str::to_owned));
        assert_eq!(sent_effort.as_deref(), Some(expected.as_str()), "claude ({raw}) body: {reqs:?}");
        eprintln!("[PASS] Claude Terminal ({raw}) -> HTTP output_config.effort = {expected}");
    }
    let acp_bin = home.join(".outpost/bin/claude-agent-acp");
    if acp_bin.is_file() {
        let mut env = base_env();
        env.insert(
            "CLAUDE_CODE_EXECUTABLE".into(),
            which_in_path("claude", &path_env).expect("claude on PATH"),
        );
        env.insert("CLAUDE_AGENT_ACP_PROTOCOL".into(), "v1".into());
        env.remove("CLAUDE_CODE_EFFORT_LEVEL");
        let (_, set_resp) = acp_probe(
            acp_bin.to_str().unwrap(),
            &[],
            &env,
            tmp.path(),
            Some("low"),
        )
        .await;
        assert_eq!(
            find_thought_level_current(set_resp.as_ref().unwrap()).as_deref(),
            Some("low"),
            "claude-agent-acp set_config_option failed: {set_resp:?}"
        );
        eprintln!("[PASS] Claude Chat (claude-agent-acp) -> thought_level = low");
    }

    // =========================================================================
    // 2. CODEX: Terminal `-c model_reasoning_effort=...` & Chat `CODEX_CONFIG`
    // =========================================================================
    let codex = get_harness(HarnessId::Codex);
    for (raw, expected) in [("low", "low"), ("XHigh", "xhigh"), ("off", "none")] {
        let mut ctx = make_ctx(tmp.path(), HarnessId::Codex, None, Some(raw), None);
        let settings_args = codex.settings(&ctx);
        codex.configure_launch(&mut ctx, DriverKind::Chat).unwrap();
        let chat_cfg: Value = serde_json::from_str(&ctx.environment["CODEX_CONFIG"]).unwrap();
        assert_eq!(chat_cfg["model_reasoning_effort"].as_str(), Some(expected));

        let mut args = vec!["app-server".to_owned()];
        args.extend(settings_args);
        let mut child = Command::new("codex")
            .args(&args)
            .env_clear()
            .envs(base_env())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        stdin
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"clientInfo\":{\"name\":\"test\",\"version\":\"1\"},\"capabilities\":{\"experimentalApi\":true}}}\n",
            )
            .await
            .unwrap();
        stdin.flush().await.unwrap();
        let mut seen: Option<String> = None;
        while let Ok(Ok(Some(line))) =
            tokio::time::timeout(std::time::Duration::from_secs(10), stdout.next_line()).await
        {
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if v.get("id").and_then(Value::as_u64) == Some(1) {
                stdin
                    .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"initialized\"}\n")
                    .await
                    .unwrap();
                stdin
                    .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"config/read\",\"params\":{}}\n")
                    .await
                    .unwrap();
                stdin.flush().await.unwrap();
            } else if v.get("id").and_then(Value::as_u64) == Some(2) {
                seen = v["result"]["config"]["model_reasoning_effort"]
                    .as_str()
                    .map(str::to_owned);
                break;
            }
        }
        let _ = child.kill().await;
        let _ = child.wait().await;
        assert_eq!(seen.as_deref(), Some(expected), "codex ({raw}) model_reasoning_effort mismatch");
        eprintln!("[PASS] Codex ({raw}) -> config/read model_reasoning_effort = {expected}");
    }

    // =========================================================================
    // 3. KIMI CODE: `KIMI_MODEL_THINKING_EFFORT` verified live on `kimi acp`
    // =========================================================================
    let kimi = get_harness(HarnessId::Kimi);
    for raw in ["low", "Max"] {
        let expected = parse_reasoning_effort(raw).unwrap();
        let mut ctx = make_ctx(tmp.path(), HarnessId::Kimi, None, Some(raw), None);
        kimi.configure_launch(&mut ctx, DriverKind::Chat).unwrap();
        let mut env = base_env();
        env.extend(ctx.environment.clone());
        let (new_resp, _) = acp_probe("kimi", &["acp".into()], &env, tmp.path(), None).await;
        assert_eq!(
            find_thought_level_current(&new_resp).as_deref(),
            Some(expected.as_str()),
            "kimi ({raw}) thought_level mismatch: {new_resp}"
        );
        eprintln!("[PASS] Kimi ({raw}) -> kimi acp thought_level = {expected}");
    }

    // =========================================================================
    // 4. DEEPSEEK HARNESS (`dsh`): Default provider patch + 3rd-party provider patch & ACP
    // =========================================================================
    let dsh = get_harness(HarnessId::Deepseek);
    for (raw, expected) in [("low", "low"), ("none", "off")] {
        let mut ctx = make_ctx(tmp.path(), HarnessId::Deepseek, None, Some(raw), None);
        dsh.configure_launch(&mut ctx, DriverKind::Chat).unwrap();
        let patch = ctx.environment["OUTPOST_DSH_PATCH"].clone();
        let (new_resp, _) = acp_probe(
            "dsh",
            &["--profile".into(), "acp".into(), "--patch".into(), patch],
            &base_env(),
            tmp.path(),
            None,
        )
        .await;
        assert_eq!(
            find_thought_level_current(&new_resp).as_deref(),
            Some(expected),
            "dsh default ({raw}) thought_level mismatch: {new_resp}"
        );
        eprintln!("[PASS] DeepSeek default ({raw}) -> dsh acp thought_level = {expected}");
    }
    let dsh_prov = sample_provider(
        ProviderApi::OpenAiCompletions,
        &format!("http://127.0.0.1:{mock_port}/v1"),
        Some("my-model"),
    );
    let ctx_dsh_prov = make_ctx(
        tmp.path(),
        HarnessId::Deepseek,
        None,
        Some("xhigh"),
        Some(dsh_prov.clone()),
    );
    let dsh_prov_launch = dsh.provider(&ctx_dsh_prov, &dsh_prov).await.unwrap();
    let dsh_patch = dsh_prov_launch.chat_env["OUTPOST_DSH_PATCH"].clone();
    let mut dsh_env = base_env();
    dsh_env.extend(dsh_prov_launch.env.clone());
    let (_, set_resp) = acp_probe(
        "dsh",
        &["--profile".into(), "acp".into(), "--patch".into(), dsh_patch],
        &dsh_env,
        tmp.path(),
        Some("xhigh"),
    )
    .await;
    assert_eq!(
        find_thought_level_current(set_resp.as_ref().unwrap()).as_deref(),
        Some("xhigh"),
        "dsh 3rd-party set_config_option(xhigh) failed: {set_resp:?}"
    );
    eprintln!("[PASS] DeepSeek 3rd-party (xhigh) -> dsh acp thought_level = xhigh");

    // =========================================================================
    // 5. ANTIGRAVITY CLI (`agy`): Terminal `--effort` + Chat `agy acp` `thought_level`
    // =========================================================================
    let agy = get_harness(HarnessId::Antigravity);
    for (raw, expected) in [("low", "low"), ("off", "none")] {
        let ctx = make_ctx(tmp.path(), HarnessId::Antigravity, None, Some(raw), None);
        let mut args = agy.settings(&ctx);
        assert!(args.windows(2).any(|w| w == ["--effort", expected]), "{args:?}");
        args.push("--version".into());
        let out = Command::new("agy")
            .args(&args)
            .env_clear()
            .envs(base_env())
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "agy --effort {expected} failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    let (_, set_resp) = acp_probe("agy", &["acp".into()], &base_env(), tmp.path(), Some("low")).await;
    assert_eq!(
        find_thought_level_current(set_resp.as_ref().unwrap()).as_deref(),
        Some("low"),
        "agy acp set_config_option(low) failed: {set_resp:?}"
    );
    eprintln!("[PASS] Antigravity CLI -> Terminal --effort & agy acp thought_level = low");

    // =========================================================================
    // 6. PI (`pi`): `--thinking <level>` verified live via `pi --mode rpc` `get_state`
    // =========================================================================
    let pi_h = get_harness(HarnessId::Pi);
    let ext_path = pi::pi_extension_path(&StateDir::from_path(tmp.path().join("pi-state"))).unwrap();
    let pi_prov = sample_provider(
        ProviderApi::Anthropic,
        &format!("http://127.0.0.1:{mock_port}"),
        Some("my-claude"),
    );
    for (raw, expected) in [("low", "low"), ("xhigh", "xhigh"), ("none", "off")] {
        let mut ctx = make_ctx(tmp.path(), HarnessId::Pi, None, Some(raw), Some(pi_prov.clone()));
        let prov_launch = pi_h.provider(&ctx, &pi_prov).await.unwrap();
        pi_h.configure_launch(&mut ctx, DriverKind::Chat).unwrap();
        assert_eq!(ctx.environment.get("OUTPOST_PI_THINKING").map(String::as_str), Some(expected));
        let mut env = base_env();
        env.extend(prov_launch.env.clone());
        env.extend(ctx.environment.clone());
        let mut args = vec![
            "--mode".into(),
            "rpc".into(),
            "--no-session".into(),
            "-e".into(),
            ext_path.to_string_lossy().into_owned(),
            "--provider".into(),
            "outpost".into(),
            "--model".into(),
            "my-claude".into(),
        ];
        args.extend(pi_h.settings(&ctx));
        let mut child = Command::new("pi")
            .args(&args)
            .env_clear()
            .envs(&env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap()).lines();
        stdin
            .write_all(b"{\"id\":\"s1\",\"type\":\"get_state\"}\n")
            .await
            .unwrap();
        stdin.flush().await.unwrap();
        let mut seen: Option<String> = None;
        while let Ok(Ok(Some(line))) =
            tokio::time::timeout(std::time::Duration::from_secs(10), stdout.next_line()).await
        {
            if let Ok(v) = serde_json::from_str::<Value>(&line)
                && v.get("id").and_then(Value::as_str) == Some("s1")
            {
                seen = v["data"]["thinkingLevel"].as_str().map(str::to_owned);
                break;
            }
        }
        let _ = child.kill().await;
        let _ = child.wait().await;
        assert_eq!(seen.as_deref(), Some(expected), "pi ({raw}) thinkingLevel mismatch");
        eprintln!("[PASS] Pi ({raw}) -> get_state thinkingLevel = {expected}");
    }

    // =========================================================================
    // 7. OMP (`omp`): Chat `OmpHarness::chat()` (`--mode acp --thinking=...`) verified live
    // =========================================================================
    let omp = get_harness(HarnessId::Omp);
    let omp_prov = sample_provider(
        ProviderApi::OpenAiCompletions,
        &format!("http://127.0.0.1:{mock_port}/v1"),
        Some("my-model"),
    );
    for (raw, expected) in [("low", "low"), ("high", "high"), ("none", "off")] {
        let mut ctx = make_ctx(tmp.path(), HarnessId::Omp, None, Some(raw), Some(omp_prov.clone()));
        ctx.executable = PathBuf::from("omp");
        let prov_launch = omp.provider(&ctx, &omp_prov).await.unwrap();
        let chat = omp.chat(&ctx.state, &ctx.executable, Some(&ctx)).unwrap();
        let mut env = base_env();
        env.extend(prov_launch.env.clone());
        let mut cmd_args = chat.command[1..].to_vec();
        cmd_args.push("--model=outpost/my-model".into());
        let (new_resp, _) = acp_probe(&chat.command[0], &cmd_args, &env, tmp.path(), None).await;
        assert_eq!(
            find_thought_level_current(&new_resp).as_deref(),
            Some(expected),
            "omp ({raw}) thought_level mismatch: {new_resp}"
        );
        eprintln!("[PASS] omp ({raw}) -> omp --mode acp thought_level = {expected}");
    }

    // =========================================================================
    // 8. OPENCODE (`opencode`): Real HTTP `reasoning_effort` + `opencode acp` `thought_level`
    // =========================================================================
    *mock_mode.lock().await = "openai".into();
    let oc = get_harness(HarnessId::Opencode);
    let oc_prov = sample_provider(
        ProviderApi::OpenAiCompletions,
        &format!("http://127.0.0.1:{mock_port}/v1"),
        Some("my-model"),
    );
    for raw in ["low", "high"] {
        captured.lock().await.clear();
        let ctx = make_ctx(tmp.path(), HarnessId::Opencode, None, Some(raw), Some(oc_prov.clone()));
        let prov_launch = oc.provider(&ctx, &oc_prov).await.unwrap();
        let mut env = base_env();
        env.extend(prov_launch.env.clone());
        let out = Command::new("opencode")
            .args(["run", "--model", "outpost/my-model", "hi"])
            .env_clear()
            .envs(&env)
            .output()
            .await
            .unwrap();
        assert!(out.status.success(), "opencode ({raw}) failed: {}", String::from_utf8_lossy(&out.stderr));
        let reqs = captured.lock().await;
        let sent_effort = reqs
            .iter()
            .find_map(|b| b.get("reasoning_effort")?.as_str().map(str::to_owned));
        assert_eq!(sent_effort.as_deref(), Some(raw), "opencode ({raw}) HTTP bodies: {reqs:?}");
        eprintln!("[PASS] OpenCode ({raw}) -> HTTP reasoning_effort = {raw}");
    }
    let ctx_oc_acp = make_ctx(tmp.path(), HarnessId::Opencode, None, Some("high"), Some(oc_prov.clone()));
    let prov_launch_acp = oc.provider(&ctx_oc_acp, &oc_prov).await.unwrap();
    let mut oc_acp_env = base_env();
    oc_acp_env.extend(prov_launch_acp.env.clone());
    let (_, set_resp) = acp_probe(
        "opencode",
        &["acp".into()],
        &oc_acp_env,
        tmp.path(),
        Some("high"),
    )
    .await;
    assert_eq!(
        find_thought_level_current(set_resp.as_ref().unwrap()).as_deref(),
        Some("high"),
        "opencode acp set_config_option(high) failed: {set_resp:?}"
    );
    eprintln!("[PASS] OpenCode Chat (opencode acp) -> thought_level = high");
}

fn which_in_path(cmd: &str, path: &str) -> Option<String> {
    for dir in path.split(':') {
        let candidate = Path::new(dir).join(cmd);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}
