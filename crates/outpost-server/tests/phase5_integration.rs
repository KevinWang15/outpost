//! Phase 5 End-to-End Integration Suite:
//! 1. Request guard (Host/Origin/CSRF `X-Outpost-Request: 1`), 6-target installers, SPA fallback.
//! 2. Hosted deployment: signup, email verification, scrypt login, in-process Ed25519 SSH keygen,
//!    PKCE Desktop login, native Axum SSE `/api/desktop/events`, and revocation.
//! 3. Live Rust `outpost-server` <-> live Rust `outpost-terminal` over outbound WSS `/api/machine/connect`:
//!    enrollment, RPC software inspection, session CRUD, zero-copy `/api/terminal` WebSocket
//!    (hello + Checkpoint v1 restore + ready + PTY I/O), streaming 12 MiB upload/download
//!    (bypassing 128 KiB JSON limit), and sandboxed `/api/file-views/:token` HTML preview.
//! 4. `--supervise-local` native `File::try_lock()` exit-75 contention check.

use axum::http::StatusCode;
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use outpost_protocol::harness::HarnessId;
use outpost_protocol::terminal::TERMINAL_PROTOCOL_VERSION;
use outpost_protocol::logs::{LogDetailValue, LogKind};
use outpost_server::activity_bus::LogInput;
use outpost_server::app::{AppOptions, AppState};
use outpost_server::auth::{Deployment, Owner};
use outpost_server::db::{random_token_b64url, sha256_b64url, sha256_hex};
use outpost_server::loopback::TrustProxy;
use outpost_server::supervisor::{run_supervise_local, SuperviseOptions, LOCK_HELD_EXIT_CODE};
use reqwest::header::{COOKIE, ORIGIN};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio_tungstenite::tungstenite::Message as WsMessage;

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

fn machine_bin() -> PathBuf {
    if let Ok(p) = std::env::var("OUTPOST_TEST_TERMINAL_BIN") {
        let exe = PathBuf::from(p);
        assert!(exe.is_file(), "OUTPOST_TEST_TERMINAL_BIN does not exist: {}", exe.display());
        return exe;
    }
    let name = if cfg!(windows) { "outpost-terminal.exe" } else { "outpost-terminal" };
    if let Ok(cur) = std::env::current_exe()
        && let Some(profile_dir) = cur.parent().and_then(|p| p.parent())
    {
        let sibling = profile_dir.join(name);
        if sibling.is_file() {
            return sibling;
        }
    }
    let exe = workspace_root().join("target").join("debug").join(name);
    assert!(
        exe.is_file(),
        "build outpost-machine first (expected {})",
        exe.display()
    );
    exe
}

async fn spawn_server(state: AppState) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = outpost_server::build_router(state.clone());
    let cancel = state.shutdown.clone();
    let handle = tokio::spawn(async move {
        let _ = outpost_server::serve_with_nodelay(listener, router, cancel.cancelled_owned()).await;
    });
    (addr, handle)
}

#[tokio::test]
async fn request_guard_installers_spa_and_supervisor_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let client_dir = tmp.path().join("client");
    std::fs::create_dir_all(client_dir.join("assets")).unwrap();
    std::fs::write(client_dir.join("index.html"), "<!doctype html><html>SPA</html>").unwrap();
    std::fs::write(client_dir.join("assets/app.js"), "console.log('ok')").unwrap();

    let deployment = Arc::new(
        Deployment::open_local(tmp.path().join("data"), None, true, Some("test-host")).unwrap(),
    );
    let state = AppState::new(AppOptions {
        deployment,
        env: std::env::vars().collect(),
        trust_proxy: TrustProxy::default(),
        multiplex: false,
        client_dir: Some(client_dir),
        start_initial_local_setup: false,
    })
    .await
    .unwrap();
    let (addr, handle) = spawn_server(state.clone()).await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1) Health + security headers + SPA pages.json fallback + 404 for unknown path.
    let health = http.get(format!("{base}/health")).send().await.unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    assert_eq!(health.headers().get("x-content-type-options").unwrap(), "nosniff");
    assert_eq!(health.headers().get("x-frame-options").unwrap(), "DENY");
    assert_eq!(health.json::<Value>().await.unwrap()["status"], "ok");

    let spa = http.get(format!("{base}/terminal")).send().await.unwrap();
    assert_eq!(spa.status(), StatusCode::OK);
    assert!(spa.text().await.unwrap().contains("SPA"));

    let guide = http.get(format!("{base}/guide/01-intro")).send().await.unwrap();
    assert_eq!(guide.status(), StatusCode::OK);

    let asset = http.get(format!("{base}/assets/app.js")).send().await.unwrap();
    assert_eq!(asset.status(), StatusCode::OK);
    assert!(asset
        .headers()
        .get("cache-control")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("immutable"));

    let not_found = http.get(format!("{base}/no-such-page")).send().await.unwrap();
    assert_eq!(not_found.status(), StatusCode::NOT_FOUND);

    // Deleted legacy desktop form helper route returns 404.
    let legacy = http
        .post(format!("{base}/api/desktop/session-form/start-command"))
        .header("x-outpost-request", "1")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(legacy.status(), StatusCode::NOT_FOUND);

    // 2) CSRF header required on mutating methods; cross-origin blocked.
    let no_csrf = http
        .post(format!("{base}/api/targets"))
        .json(&json!({ "kind": "outbound", "name": "box" }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);

    let bad_origin = http
        .get(format!("{base}/api/targets"))
        .header(ORIGIN, "https://evil.example.com")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

    // 3) Simplified 6-target installer script has zero glibc/musl detection.
    let sh = http
        .get(format!("{base}/api/install/machine.sh"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(sh.contains("platform=\"$os-$arch\""));
    assert!(!sh.contains("glibc"));
    assert!(!sh.contains("musl"));

    // 4) Local workspace seeded "test-host" target.
    let targets: Value = http
        .get(format!("{base}/api/targets"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(targets.as_array().unwrap().len(), 1);
    assert_eq!(targets[0]["name"], "test-host");
    assert_eq!(targets[0]["kind"], "local");

    // 5) `--supervise-local` exits 75 immediately when `server.lock` is held.
    let sup_data = tmp.path().join("sup");
    let lock_dir = sup_data.join("all-in-one");
    std::fs::create_dir_all(&lock_dir).unwrap();
    let held = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(lock_dir.join("server.lock"))
        .unwrap();
    held.try_lock().unwrap();
    let code = run_supervise_local(SuperviseOptions {
        data_dir: sup_data,
        port: 0,
        machine_assets_dir: None,
        client_dir: None,
    })
    .unwrap();
    assert_eq!(code, LOCK_HELD_EXIT_CODE);
    drop(held);

    state.close().await;
    let _ = handle.await;
}

#[tokio::test]
async fn recovery_acknowledges_requests_while_the_mail_provider_is_blocked() {
    use axum::{Json, Router, routing::post};
    use outpost_server::auth::AccountMailer;
    use tokio::sync::{Notify, mpsc};
    use tokio::time::timeout;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let webhook = format!("http://{}/mail", listener.local_addr().unwrap());
    let (sent, mut mail) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let gate = release.clone();
    let router = Router::new().route(
        "/mail",
        post(move |Json(message): Json<Value>| {
            let gate = gate.clone();
            let sent = sent.clone();
            async move {
                sent.send(message).unwrap();
                gate.notified().await;
                StatusCode::NO_CONTENT
            }
        }),
    );
    let provider = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let env = HashMap::new();
    let deployment = Arc::new(
        Deployment::open_hosted(
            tmp.path().join("data"),
            "http://127.0.0.1:6620",
            Some(false),
            Some(Some(AccountMailer::Webhook {
                client: http.clone(),
                url: webhook,
                secret: None,
                from: None,
            })),
            &env,
        )
        .await
        .unwrap(),
    );
    let known = "registered@example.invalid";
    let pending = "pending@example.invalid";
    let missing = "missing@example.invalid";
    for email in [known, pending] {
        deployment
            .db
            .create_user(email.into(), "Test".into(), "unused".into())
            .await
            .unwrap();
    }
    // Simulate a request persisted before a server restart.
    deployment.db.write(move |db| {
        db.execute("UPDATE users SET verified_at=created_at WHERE email=?1", [known])?;
        db.execute("INSERT INTO account_mail_requests(email,purpose,requested_at) VALUES (?1,'reset',?2)",
            rusqlite::params![known, outpost_server::signed::now_ms()])?;
        Ok(())
    }).await.unwrap();
    let state = AppState::new(AppOptions {
        deployment,
        env,
        trust_proxy: TrustProxy::default(),
        multiplex: false,
        client_dir: None,
        start_initial_local_setup: false,
    })
    .await
    .unwrap();
    let (addr, server) = spawn_server(state.clone()).await;
    let url = format!("http://{addr}/api/auth");
    let post = |path: &str, body: Value| {
        http.post(format!("{url}/{path}"))
            .header("x-outpost-request", "1")
            .json(&body)
            .send()
    };
    let guard = Duration::from_secs(5);
    let first = timeout(guard, mail.recv()).await.unwrap().unwrap();
    assert_eq!(first["to"], known);
    assert_eq!(first["purpose"], "reset");

    for (path, addresses) in [
        ("forgot-password", vec![known, missing]),
        ("resend-verification", vec![pending, missing, known]),
    ] {
        let mut replies = Vec::new();
        for email in addresses {
            let reply = timeout(guard, post(path, json!({"email": email})))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(reply.status(), StatusCode::OK);
            let body: Value = reply.json().await.unwrap();
            assert_eq!(body.as_object().unwrap().len(), 1);
            assert!(body["message"].is_string());
            replies.push(body);
        }
        assert!(replies.windows(2).all(|pair| pair[0] == pair[1]));
    }

    for (recipient, purpose, path) in [
        (known, "reset", "reset-password"),
        (pending, "verify", "verify-email"),
    ] {
        release.notify_one();
        let msg = timeout(guard, mail.recv()).await.unwrap().unwrap();
        assert_eq!(msg["purpose"], purpose);
        assert_eq!(msg["to"], recipient);
        let link = url::Url::parse(msg["link"].as_str().unwrap()).unwrap();
        let token = link
            .query_pairs()
            .find(|(k, _)| k == "token")
            .unwrap()
            .1
            .into_owned();
        let body = if purpose == "reset" {
            json!({"token":token,"password":"new-test-password"})
        } else {
            json!({"token":token})
        };
        assert_eq!(post(path, body).await.unwrap().status(), StatusCode::OK);
    }
    release.notify_one();
    timeout(guard, async {
        loop {
            let count: i64 = state
                .deployment
                .db
                .read(|db| {
                    Ok(
                        db.query_row("SELECT count(*) FROM account_mail_requests", [], |r| {
                            r.get(0)
                        })?,
                    )
                })
                .await
                .unwrap();
            if count == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(mail.try_recv().is_err());
    state.close().await;
    server.await.unwrap();
    provider.abort();
}

#[tokio::test]
async fn hosted_auth_ssh_keygen_pkce_and_desktop_sse_work() {
    let tmp = tempfile::tempdir().unwrap();
    let mut env: HashMap<String, String> = std::env::vars().collect();
    env.remove("OUTPOST_EMAIL");

    let deployment = Arc::new(
        Deployment::open_hosted(
            tmp.path().join("hosted-data"),
            "http://127.0.0.1:6620",
            Some(false),
            Some(None),
            &env,
        )
        .await
        .unwrap(),
    );
    let state = AppState::new(AppOptions {
        deployment,
        env,
        trust_proxy: TrustProxy::default(),
        multiplex: false,
        client_dir: None,
        start_initial_local_setup: false,
    })
    .await
    .unwrap();
    let (addr, handle) = spawn_server(state.clone()).await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1) Sign up -> returns devUrl for verification.
    let signup_resp = http
        .post(format!("{base}/api/auth/signup"))
        .header("x-outpost-request", "1")
        .json(&json!({
            "email": "Alice@Example.com",
            "name": "Alice",
            "password": "super-secret-password"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(signup_resp.status(), StatusCode::CREATED);
    let signup_body: Value = signup_resp.json().await.unwrap();
    let dev_url = signup_body["devUrl"].as_str().expect("devUrl in dev mode");
    let token = dev_url.split("token=").nth(1).unwrap().to_owned();

    // 2) Login before verification fails with 403 email-not-verified.
    let unverified = http
        .post(format!("{base}/api/auth/login"))
        .header("x-outpost-request", "1")
        .json(&json!({ "email": "alice@example.com", "password": "super-secret-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(unverified.status(), StatusCode::FORBIDDEN);
    assert_eq!(unverified.json::<Value>().await.unwrap()["code"], "email-not-verified");

    // 3) Verify email -> issues session cookie.
    let verify_resp = http
        .post(format!("{base}/api/auth/verify-email"))
        .header("x-outpost-request", "1")
        .json(&json!({ "token": token }))
        .send()
        .await
        .unwrap();
    assert_eq!(verify_resp.status(), StatusCode::OK);
    let cookie_hdr = verify_resp
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let verify_body: Value = verify_resp.json().await.unwrap();
    let user_id = verify_body["user"]["id"].as_str().unwrap().to_owned();

    // 4) In-process Ed25519 SSH key generation + Hosted policy blocks local targets.
    let ssh_key: Value = http
        .get(format!("{base}/api/account/ssh-key"))
        .header(COOKIE, &cookie_hdr)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(ssh_key["publicKey"].as_str().unwrap().starts_with("ssh-ed25519 "));
    assert!(ssh_key["fingerprint"].as_str().unwrap().starts_with("SHA256:"));

    let blocked_local = http
        .post(format!("{base}/api/targets"))
        .header("x-outpost-request", "1")
        .header(COOKIE, &cookie_hdr)
        .json(&json!({ "kind": "local", "name": "nope" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_local.status(), StatusCode::BAD_REQUEST);

    // 5) Desktop PKCE S256 login + native Axum SSE `/api/desktop/events`!
    let verifier = random_token_b64url();
    let challenge = sha256_b64url(verifier.as_bytes());
    let pkce_state = random_token_b64url();
    let start_auth: Value = http
        .post(format!("{base}/api/desktop/authorizations"))
        .header("x-outpost-request", "1")
        .json(&json!({ "challenge": challenge, "state": pkce_state }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let req_id = start_auth["requestId"].as_str().unwrap();

    let approve: Value = http
        .post(format!("{base}/api/desktop/authorizations/{req_id}"))
        .header("x-outpost-request", "1")
        .header(COOKIE, &cookie_hdr)
        .json(&json!({ "allow": true, "accountId": user_id }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cb = approve["callback"].as_str().unwrap();
    let auth_code = cb.strip_prefix(&format!("outpost://login/{pkce_state}/")).unwrap();

    let cred: Value = http
        .post(format!("{base}/api/desktop/token"))
        .header("x-outpost-request", "1")
        .json(&json!({ "code": auth_code, "verifier": verifier }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bearer = format!("Bearer {}", cred["token"].as_str().unwrap());

    // Open `/api/desktop/events` SSE stream and push an `agent/status` activity event!
    let sse_resp = http
        .get(format!("{base}/api/desktop/events"))
        .header("authorization", &bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), StatusCode::OK);
    let mut sse_stream = sse_resp.bytes_stream();

    // Wait briefly for subscription to register, then emit an agent status event.
    let first_chunk = tokio::time::timeout(Duration::from_secs(3), sse_stream.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(String::from_utf8_lossy(&first_chunk).contains("connected"));

    let owner = Owner { user_id: user_id.clone(), login_id: "background".into() };
    let event = LogInput::info(LogKind::Agent, "status", "Agent finished")
            .time("2026-12-14T00:00:00.123456Z")
            .machine("m1", "Box")
            .session("s1", "Demo")
            .detail("state", LogDetailValue::String("finished".into()));
    state.activity.record(&owner, event.clone());

    let mut received = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline && !received.contains("event: activity") {
        if let Ok(Some(Ok(chunk))) = tokio::time::timeout(Duration::from_secs(1), sse_stream.next()).await {
            received.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    assert!(received.contains("event: activity"), "SSE did not emit activity: {received}");
    assert!(received.contains("\"finished\""), "SSE payload missing state: {received}");

    let payload: serde_json::Value = serde_json::from_str(
        received.lines().find_map(|line| line.strip_prefix("data: ")).unwrap()
    ).unwrap();
    let id = payload["occurrenceId"].as_str().unwrap();
    assert!(outpost_protocol::validate::is_base64url_43(id));
    // Replaying the same machine transition cannot generate a second alert.
    state.activity.record(&owner, event);
    assert!(tokio::time::timeout(Duration::from_millis(250), sse_stream.next()).await.is_err());
    let receipt = format!("{base}/api/desktop/events/{id}/presented");
    let present = || http.post(&receipt).header("x-outpost-request", "1").header("authorization", &bearer);
    for _ in 0..2 {
        assert_eq!(present().send().await.unwrap().status(), StatusCode::NO_CONTENT);
    }
    let count = || state.deployment.db.read_sync(|db| Ok(db.query_row(
        "SELECT COUNT(*) FROM desktop_presentations WHERE event_id = ?1", [id],
        |row| row.get::<_, i64>(0),
    )?)).unwrap();
    assert_eq!(count(), 1);
    assert_eq!(http.post(format!("{base}/api/desktop/events/{}/presented", random_token_b64url()))
        .header("x-outpost-request", "1").header("authorization",&bearer).send().await.unwrap().status(),
        StatusCode::NOT_FOUND);

    // Revoke desktop login -> subsequent call returns 401.
    let lo = http
        .post(format!("{base}/api/desktop/logout"))
        .header("x-outpost-request", "1")
        .header("authorization", &bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(lo.status(), StatusCode::NO_CONTENT);
    assert_eq!(count(), 0);
    assert_eq!(present().send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    let after_lo = http
        .get(format!("{base}/api/desktop/account"))
        .header("authorization", &bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(after_lo.status(), StatusCode::UNAUTHORIZED);

    state.close().await;
    let _ = handle.await;
}

#[tokio::test]
async fn live_rust_server_and_machine_outbound_terminal_streaming_files_and_preview() {
    let tmp = tempfile::tempdir().unwrap();
    let server_data = tmp.path().join("server-data");
    let machine_home = tmp.path().join("machine-home");
    let work_dir = tmp.path().join("work");
    let fake_bin = tmp.path().join("fake-bin");
    std::fs::create_dir_all(&machine_home).unwrap();
    std::fs::create_dir_all(&work_dir).unwrap();
    std::fs::create_dir_all(&fake_bin).unwrap();

    // Install a fast interactive shell stub pretending to be `claude` so `sessions.create` + PTY attach work!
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
    let (addr, server_handle) = spawn_server(state.clone()).await;
    let base = format!("http://{addr}");
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // 1) Add an outbound target and issue an enrollment code.
    let target: Value = http
        .post(format!("{base}/api/targets"))
        .header("x-outpost-request", "1")
        .json(&json!({ "kind": "outbound", "name": "Live Rust Box" }))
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
    let enroll_code = issued["code"].as_str().unwrap().to_owned();

    // 2) Enroll REAL `outpost-terminal` against our live Axum `outpost-server`!
    let mut enroll_child = Command::new(machine_bin())
        .args(["enroll", "outbound", &base, &target_id])
        .env("HOME", &machine_home)
        .env("PATH", &test_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = enroll_child.stdin.take().unwrap();
        stdin.write_all(format!("{enroll_code}\n").as_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
    }
    let enroll_out = enroll_child.wait_with_output().await.unwrap();
    assert!(
        enroll_out.status.success(),
        "outpost-terminal enroll failed: {}",
        String::from_utf8_lossy(&enroll_out.stderr)
    );

    // 3) Launch REAL `outpost-terminal connect` daemon!
    let mut connect_child = Command::new(machine_bin())
        .arg("connect")
        .env("HOME", &machine_home)
        .env("PATH", &test_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    // Poll `/api/targets/:id/enrollment` until connected == true.
    let mut connected = false;
    for _ in 0..80 {
        let st: Value = http
            .get(format!("{base}/api/targets/{target_id}/enrollment"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if st["enrolled"] == true && st["connected"] == true {
            connected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(connected, "outbound Rust machine did not connect to Rust server");

    // 4) Create a session on the connected machine and issue a terminal launch ticket!
    let created_sess: Value = http
        .post(format!("{base}/api/targets/{target_id}/sessions"))
        .header("x-outpost-request", "1")
        .json(&json!({
            "name": "e2e-term",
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

    let ticket: Value = http
        .post(format!("{base}/api/targets/{target_id}/sessions/{session_id}/connect"))
        .header("x-outpost-request", "1")
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let term_token = ticket["token"].as_str().unwrap();

    // 5) Only a well-formed attachment can redeem the ticket.
    let endpoint = format!("ws://{addr}/api/terminal");
    let protocol = TERMINAL_PROTOCOL_VERSION;
    for (query, reason) in [
        ("protocol=1".to_owned(), "outdated"),
        (format!("protocol={protocol}"), "unavailable"),
        (format!("protocol={protocol}&mode=control&cols=0&rows=0"), "unavailable"),
        (format!("protocol={protocol}&mode=follow&cols=42&rows=10"), "unavailable"),
    ] {
        let url = format!("{endpoint}?{query}&token={term_token}");
        let (mut rejected, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let message = tokio::time::timeout(Duration::from_secs(5), rejected.next())
            .await.unwrap().unwrap().unwrap();
        let reply: Value = serde_json::from_str(message.to_text().unwrap()).unwrap();
        assert_eq!(reply["reason"], reason);
    }
    let ws_url = format!("{endpoint}?protocol={protocol}&mode=control&token={term_token}&cols=117&rows=31&start=1");
    let (ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (mut ws_tx, mut ws_rx) = ws.split();

    let mut saw_hello = false;
    let mut saw_restore = false;
    let mut saw_ready = false;
    let mut received_frames: Vec<String> = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline && !saw_ready {
        match tokio::time::timeout(Duration::from_secs(2), ws_rx.next()).await {
            Ok(Some(Ok(WsMessage::Text(txt)))) => {
                received_frames.push(format!("Text({})", &txt[..txt.len().min(200)]));
                let v: Value = serde_json::from_str(&txt).unwrap();
                match v["type"].as_str() {
                    Some("hello") => saw_hello = true,
                    Some("restore") => saw_restore = true,
                    Some("ready") => saw_ready = true,
                    Some("closed") => break,
                    _ => {}
                }
            }
            Ok(Some(Ok(other))) => {
                received_frames.push(format!("{other:?}"));
                if matches!(other, WsMessage::Close(_)) {
                    break;
                }
            }
            Ok(Some(Err(e))) => {
                received_frames.push(format!("Err({e})"));
                break;
            }
            Ok(None) => {
                received_frames.push("None".into());
                break;
            }
            Err(_) => {
                received_frames.push("Timeout".into());
            }
        }
    }
    assert!(
        saw_hello && saw_restore && saw_ready,
        "terminal WS handshake incomplete (hello={saw_hello}, restore={saw_restore}, ready={saw_ready}): {received_frames:?}"
    );

    // Send PTY command and confirm output arrives over binary WS frames!
    ws_tx
        .send(WsMessage::Binary(Bytes::from_static(b"echo RUST_PHASE5_OK\n")))
        .await
        .unwrap();
    let mut term_out = String::new();
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline2 && !term_out.contains("RUST_PHASE5_OK") {
        if let Ok(Some(Ok(WsMessage::Binary(b)))) =
            tokio::time::timeout(Duration::from_secs(1), ws_rx.next()).await
        {
            term_out.push_str(&String::from_utf8_lossy(&b));
        }
    }
    assert!(term_out.contains("RUST_PHASE5_OK"), "PTY output missing marker: {term_out}");
    let _ = ws_tx.close().await;

    // Use a non-default grid so a reset to 80x24 cannot accidentally pass.
    let follow = async |windowed: bool| {
        let ticket: Value = http
            .post(format!("{base}/api/targets/{target_id}/sessions/{session_id}/connect"))
            .header("x-outpost-request", "1")
            .json(&json!({}))
            .send().await.unwrap().json().await.unwrap();
        let token = ticket["token"].as_str().unwrap();
        let extra = if windowed { "&windowed=1" } else { "" };
        let url = format!("{endpoint}?protocol={protocol}&mode=follow&token={token}&start=0{extra}");
        let (mut viewer, _) = tokio_tungstenite::connect_async(url).await.unwrap();
        let mut restored = false;
        while let Some(Ok(frame)) = viewer.next().await {
            if let WsMessage::Text(txt) = frame {
                let event: Value = serde_json::from_str(&txt).unwrap();
                if event["type"] == "restore" {
                    if event["checkpoint"]["phase"] == "begin" {
                        assert_eq!(event["checkpoint"]["cols"], 117);
                        assert_eq!(event["checkpoint"]["rows"], 31);
                        restored = true;
                    }
                    viewer.send(WsMessage::text(json!({"type":"ack","bytes":txt.len()}).to_string())).await.unwrap();
                } else if event["type"] == "ready" {
                    assert!(restored);
                    return viewer;
                }
            }
        }
        panic!("The viewer did not attach to the existing PTY");
    };
    let mut phone = tokio::time::timeout(Duration::from_secs(10), follow(true)).await.unwrap();
    // Wait for the actual PTY to answer after the two messages. This also
    // checks that a follower can still type, even when no desktop is present.
    for message in [
        json!({"type":"focus","active":true}),
        json!({"type":"resize","cols":53,"rows":15}),
    ] {
        phone.send(WsMessage::Text(message.to_string().into())).await.unwrap();
    }
    phone.send(WsMessage::Binary(Bytes::from_static(b"stty size\n"))).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut output = String::new();
        while let Some(Ok(frame)) = phone.next().await {
            match frame {
                WsMessage::Text(txt) => {
                    let event: Value = serde_json::from_str(&txt).unwrap();
                    assert_ne!(event["type"], "geometry", "a follower changed the shared grid");
                }
                WsMessage::Binary(bytes) => {
                    output.push_str(&String::from_utf8_lossy(&bytes));
                    if output.contains("31 117") {
                        return;
                    }
                }
                _ => {}
            }
        }
        panic!("The follower disconnected before reporting the terminal size");
    }).await.expect("The PTY did not retain its 117x31 size");
    tokio::time::timeout(Duration::from_secs(30), async {
        // Hold phone acknowledgements until a regular viewer on the same PTY
        // receives every line. The phone should catch up without reconnecting.
        let mut observer = follow(false).await;
        phone.send(WsMessage::binary(
            b"awk 'BEGIN {for (n=1;n<=100000;n++) printf \"ROW-%06d output from a long conversation\\n\",n}'\n".as_slice(),
        )).await.unwrap();
        let mut full = String::new();
        let mut pending = 0;
        while !full[full.len().saturating_sub(100)..].contains("ROW-100000 output from a long conversation") {
            if let WsMessage::Binary(data) = observer.next().await.unwrap().unwrap() {
                full.push_str(std::str::from_utf8(&data).unwrap());
                pending += data.len();
                if pending >= 65536 {
                    observer.send(WsMessage::text(json!({"type":"ack","bytes":pending}).to_string())).await.unwrap();
                    pending = 0;
                }
            }
        }
        assert_eq!(full.lines().filter(|line| line.starts_with("ROW-")).count(), 100_000);
        let _ = observer.close(None).await;
        let mut live_bytes = 0;
        for lines in [500, 2000] {
            if lines > 500 {
                phone.send(WsMessage::text(json!({"type":"history", "lines":lines}).to_string())).await.unwrap();
            }
            let mut redraw = String::new();
            let mut checkpoint_bytes = 0;
            let mut pending = 0;
            loop {
                let done = match phone.next().await.unwrap().unwrap() {
                    WsMessage::Binary(data) => {
                        pending += data.len();
                        live_bytes += data.len();
                        false
                    }
                    WsMessage::Text(text) => {
                        let event: Value = serde_json::from_str(&text).unwrap();
                        assert_ne!(event["type"], "closed", "{event}");
                        if event["type"] != "restore" { continue; }
                        pending += text.len();
                        checkpoint_bytes += text.len();
                        let part = &event["checkpoint"];
                        match part["phase"].as_str() {
                            Some("begin") => assert!(part["earlierRows"].as_u64().unwrap() > 0),
                            Some("data") => redraw.push_str(part["data"].as_str().unwrap()),
                            _ => {}
                        }
                        part["phase"] == "end"
                    }
                    _ => continue,
                };
                if pending >= 65536 || done {
                    phone.send(WsMessage::text(json!({"type":"ack","bytes":pending}).to_string())).await.unwrap();
                    pending = 0;
                }
                if done { break; }
            }
            assert!(redraw.contains("ROW-100000"));
            if lines == 500 {
                eprintln!("100k rows: {} bytes full, {live_bytes} live + {checkpoint_bytes} checkpoint", full.len());
                assert!(live_bytes + checkpoint_bytes < full.len() / 4);
            }
            assert_eq!(redraw.contains("ROW-099000"), lines == 2000);
            assert!(!redraw.contains("ROW-097000"));
        }
        assert!(live_bytes <= 512 * 1024, "received {live_bytes} bytes before catching up");
        phone.send(WsMessage::binary(b"echo still-$(echo interactive)\n".as_slice())).await.unwrap();
        let mut output = String::new();
        while !output.contains("still-interactive") {
            if let WsMessage::Binary(bytes) = phone.next().await.unwrap().unwrap() {
                output.push_str(&String::from_utf8_lossy(&bytes));
            }
        }
    }).await.expect("slow terminal did not catch up");
    let _ = phone.close(None).await;

    // 6) Streaming 12 MiB file upload (> 128 KiB JSON limit!) + streaming download hash parity!
    let payload_size = 12 * 1024 * 1024usize;
    let mut big = vec![0u8; payload_size];
    for (i, byte) in big.iter_mut().enumerate() {
        *byte = ((i * 31 + 7) & 0xff) as u8;
    }
    let expected_hash = sha256_hex(&big);

    let upload_resp = http
        .post(format!("{base}/api/targets/{target_id}/sessions/{session_id}/files?name=blob.bin"))
        .header("x-outpost-request", "1")
        .header("content-length", payload_size.to_string())
        .body(big)
        .send()
        .await
        .unwrap();
    assert_eq!(upload_resp.status(), StatusCode::CREATED);
    let uploaded: Value = upload_resp.json().await.unwrap();
    let file_id = uploaded["id"].as_str().unwrap().to_owned();
    assert_eq!(uploaded["size"].as_u64(), Some(payload_size as u64));

    let dl_resp = http
        .get(format!("{base}/api/targets/{target_id}/sessions/{session_id}/files/{file_id}"))
        .send()
        .await
        .unwrap();
    assert_eq!(dl_resp.status(), StatusCode::OK);
    let dl_bytes = dl_resp.bytes().await.unwrap();
    assert_eq!(dl_bytes.len(), payload_size);
    assert_eq!(sha256_hex(&dl_bytes), expected_hash);

    // 7) HTML file upload + signed `/api/file-views/:token` sandboxed preview with `<base target="_blank">`!
    let html_src = b"<!DOCTYPE html><html><body>Hello Preview</body></html>";
    let html_up: Value = http
        .post(format!("{base}/api/targets/{target_id}/sessions/{session_id}/files?name=report.html"))
        .header("x-outpost-request", "1")
        .header("content-length", html_src.len().to_string())
        .body(html_src.to_vec())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let html_id = html_up["id"].as_str().unwrap();

    let view_info: Value = http
        .post(format!("{base}/api/targets/{target_id}/sessions/{session_id}/files/{html_id}/view"))
        .header("x-outpost-request", "1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let view_url = view_info["url"].as_str().unwrap();
    let preview = http.get(format!("{base}{view_url}")).send().await.unwrap();
    assert_eq!(preview.status(), StatusCode::OK);
    let csp = preview.headers().get("content-security-policy").unwrap().to_str().unwrap();
    assert!(csp.contains("sandbox ") && csp.contains("frame-ancestors 'self'"));
    let preview_body = preview.text().await.unwrap();
    assert!(preview_body.contains("<base target=\"_blank\">"));
    assert!(preview_body.contains("Hello Preview"));

    // Cleanly terminate session, stop outbound machine, and shut down server.
    let _ = http
        .post(format!("{base}/api/targets/{target_id}/sessions/{session_id}/terminate"))
        .header("x-outpost-request", "1")
        .send()
        .await;
    let _ = connect_child.kill().await;
    let _ = connect_child.wait().await;
    state.close().await;
    let _ = server_handle.await;
}

#[tokio::test]
async fn session_todo_web_and_desktop_routes_work() {
    let tmp = tempfile::tempdir().unwrap();
    let deployment = Arc::new(
        Deployment::open_local(tmp.path().join("data"), None, true, Some("todo-box")).unwrap(),
    );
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

    // Local deployment seeds a target; fetch its ID.
    let targets: Value = http
        .get(format!("{base}/api/targets"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let target_id = targets[0]["id"].as_str().unwrap().to_owned();
    let session_id = "22222222-2222-4222-8222-222222222222";

    // Invalid session ID is rejected cleanly.
    let bad = http
        .get(format!("{base}/api/targets/{target_id}/sessions/not-a-uuid/todo"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // Initial GET returns empty scratchpad & prompts.
    let initial: Value = http
        .get(format!("{base}/api/targets/{target_id}/sessions/{session_id}/todo"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(initial["scratchpad"], "");
    assert_eq!(initial["prompts"], json!([]));

    // PUT via Web route validates & persists.
    let dup_err = http
        .put(format!("{base}/api/targets/{target_id}/sessions/{session_id}/todo"))
        .header("x-outpost-request", "1")
        .json(&json!({
            "scratchpad": "",
            "prompts": [
                { "id": "dup", "text": "one" },
                { "id": "dup", "text": "two" }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup_err.status(), StatusCode::BAD_REQUEST);

    let saved: Value = http
        .put(format!("{base}/api/targets/{target_id}/sessions/{session_id}/todo"))
        .header("x-outpost-request", "1")
        .json(&json!({
            "scratchpad": "Keep migrations idempotent",
            "prompts": [
                { "id": "p-1", "text": "Run tests" },
                { "id": "p-2", "text": "Check diff\nSummarize" }
            ]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(saved["scratchpad"], "Keep migrations idempotent");
    assert_eq!(saved["prompts"].as_array().unwrap().len(), 2);
    assert!(saved["updatedAt"].as_str().is_some());

    // Exchange Desktop PKCE token and read/write the same session TODO via /api/desktop/*.
    let verifier = random_token_b64url();
    let challenge = sha256_b64url(verifier.as_bytes());
    let auth_state = random_token_b64url();
    let started: Value = http
        .post(format!("{base}/api/desktop/authorizations"))
        .header("x-outpost-request", "1")
        .json(&json!({ "challenge": challenge, "state": auth_state }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let req_id = started["requestId"].as_str().unwrap();
    let approved: Value = http
        .post(format!("{base}/api/desktop/authorizations/{req_id}"))
        .header("x-outpost-request", "1")
        .json(&json!({ "allow": true, "accountId": "local" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let callback = approved["callback"].as_str().unwrap();
    let code = callback
        .strip_prefix(&format!("outpost://login/{auth_state}/"))
        .unwrap();
    let token_resp: Value = http
        .post(format!("{base}/api/desktop/token"))
        .header("x-outpost-request", "1")
        .json(&json!({ "code": code, "verifier": verifier }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bearer = token_resp["token"].as_str().unwrap();

    let desktop_get: Value = http
        .get(format!("{base}/api/desktop/targets/{target_id}/sessions/{session_id}/todo"))
        .bearer_auth(bearer)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(desktop_get["scratchpad"], "Keep migrations idempotent");
    assert_eq!(desktop_get["prompts"][1]["text"], "Check diff\nSummarize");

    let desktop_put: Value = http
        .put(format!("{base}/api/desktop/targets/{target_id}/sessions/{session_id}/todo"))
        .bearer_auth(bearer)
        .header("x-outpost-request", "1")
        .json(&json!({
            "scratchpad": "Updated from Desktop",
            "prompts": [{ "id": "p-2", "text": "Check diff\nSummarize" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(desktop_put["scratchpad"], "Updated from Desktop");
    assert_eq!(desktop_put["prompts"].as_array().unwrap().len(), 1);

    // Web sees the Desktop update immediately.
    let web_after: Value = http
        .get(format!("{base}/api/targets/{target_id}/sessions/{session_id}/todo"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(web_after["scratchpad"], "Updated from Desktop");
    assert_eq!(web_after["prompts"].as_array().unwrap().len(), 1);

    state.close().await;
    let _ = server_handle.await;
}
