//! Real Gateway TLS, token exchange, WebSocket and HTTP/2 handshakes on loopback.
use super::{
    audit::JournalConfig,
    policy::{Link, Policy, REVISION_HEADER, SERVER_HEADER, Status},
    tls::{Client, ServerTls},
    transport::{Connection, ConnectionState, Connector, Destination, Listener, READY},
};
use crate::db::{ServerDb, sha256_b64url, sha256_hex};
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    http::{Request, StatusCode},
    routing::{any, get},
};
use futures_util::{SinkExt, StreamExt};
use hyper_util::rt::TokioIo;
use outpost_protocol::WORKSPACE_VERSION;
use rcgen::{BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, KeyPair};
use std::{fs, path::Path, sync::Arc, time::Duration};
use tokio::{
    net::TcpListener,
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::Role},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(5);

struct Lab {
    server: ServerTls,
    destination: Destination,
    tls: Client,
    tcp: TcpListener,
}

async fn lab(dir: &Path) -> Lab {
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut root = CertificateParams::new(Vec::new()).unwrap();
    root.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().unwrap();
    let ca = root.self_signed(&key).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca.der().clone()).unwrap();
    let tls = Client::with_roots(roots);
    let mut p = CertificateParams::new(vec!["127.0.0.1".into()]).unwrap();
    p.extended_key_usages.push(ExtendedKeyUsagePurpose::ServerAuth);
    let k = KeyPair::generate().unwrap();
    let c = p.signed_by(&k, &ca, &key).unwrap();
    let certificate = dir.join("gateway.crt");
    let private_key = dir.join("gateway.key");
    fs::write(&certificate, c.pem()).unwrap();
    fs::write(&private_key, k.serialize_pem()).unwrap();
    let destination = Destination {
        address: tcp.local_addr().unwrap().to_string(),
        pins: vec![sha256_b64url(&k.public_key_der())],
    };
    Lab { server: ServerTls { certificate, private_key }, destination, tls, tcp }
}

async fn paired(
    dir: &Path,
    minimum: &str,
) -> (Arc<Policy>, Client, Vec<Connection>, CancellationToken) {
    let Lab { server, tcp, tls, destination } = lab(dir).await;
    let db = ServerDb::open(dir).unwrap();
    let (owner, _) = login(&db, "employee").await;
    let policy = Arc::new(Policy::open(minimum, db, None).unwrap());
    let stop = CancellationToken::new();
    let (acceptor, expires, _) = server.acceptor().unwrap();
    tokio::spawn(
        Listener { tcp, tls: acceptor, expires, policy: policy.clone() }.run(stop.clone()),
    );
    let mut clients = Vec::new();
    for i in 0..2 {
        let token = policy.invite(owner.clone(), "employee@example.org".into()).unwrap();
        let name = format!("PC {i}");
        let preview = destination.preview(&tls, &token).await.unwrap();
        assert_eq!(preview.email, "employee@example.org");
        clients.push(destination.register(&tls, &token, &preview, name).await.unwrap());
    }
    assert_eq!(policy.servers(&owner.user_id).len(), 2);
    (policy, tls, clients, stop)
}

fn connector(c: &Connection, tls: &Client) -> Connector {
    Connector::new(
        c.clone(),
        tls.clone(),
        tokio::sync::watch::channel(ConnectionState::Connecting).0,
    )
    .unwrap()
}

async fn attach(policy: &Policy, tls: &Client, c: &Connection, router: Router) -> Arc<Link> {
    let connector = connector(c, tls);
    let ws = policy.authenticate(&c.id, &c.secret).unwrap();
    let prev = match &ws.state.lock().status {
        Status::Connected(link) => Some(link.clone()),
        _ => None,
    };
    let mut task = tokio::spawn(async move { connector.connect(router, WORKSPACE_VERSION).await });
    let wait = async {
        loop {
            if let Status::Connected(link) = &ws.state.lock().status
                && prev.as_ref().is_none_or(|p| !Arc::ptr_eq(p, link))
            {
                return link.clone();
            }
            sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::select! {
        result = &mut task => panic!("unexpected disconnect: {result:?}"),
        active = timeout(WAIT, wait) => active.expect("tunnel never became ready"),
    }
}

fn ready() -> Router {
    Router::new().route(READY, get(|| async { StatusCode::NO_CONTENT }))
}

#[tokio::test]
async fn independent_credentials_pin_rollover_version_and_generation() {
    let dir = tempfile::tempdir().unwrap();
    let (policy, tls, mut clients, stop) = paired(dir.path(), WORKSPACE_VERSION).await;
    let attempt = |p: Connection, version: &'static str| {
        let c = connector(&p, &tls);
        async move { timeout(WAIT, c.connect(ready(), version)).await.unwrap().unwrap_err() }
    };
    let mut wrong = clients[0].clone();
    wrong.secret = clients[1].secret.clone();
    attempt(wrong, WORKSPACE_VERSION).await;
    let mut wrong = clients[0].clone();
    wrong.destination.pins = vec![random_token_b64url()];
    let err = attempt(wrong, WORKSPACE_VERSION).await;
    assert!(format!("{err:#}").contains("pin mismatch"));
    let mut wrong = clients[0].clone();
    wrong.destination.address = wrong.destination.address.replace("127.0.0.1", "localhost");
    attempt(wrong, WORKSPACE_VERSION).await;
    let ws = policy.authenticate(&clients[0].id, &clients[0].secret).unwrap();
    assert!(matches!(ws.state.lock().status, Status::Offline));
    attempt(clients[0].clone(), "0.1.0").await;
    assert!(matches!(ws.state.lock().status, Status::Outdated(_)));
    clients[0].destination.pins.insert(0, random_token_b64url());
    let first = attach(&policy, &tls, &clients[0], ready()).await;
    let other = attach(&policy, &tls, &clients[1], ready()).await;
    let second = attach(&policy, &tls, &clients[0], ready()).await;
    assert!(first.closed.is_cancelled());
    ws.detach(&first);
    assert!(
        matches!(&ws.state.lock().status, Status::Connected(link) if Arc::ptr_eq(link, &second))
    );
    let db = ServerDb::open(dir.path()).unwrap();
    let user = db.user_by_email("employee@example.org".into()).await.unwrap().unwrap();
    policy.revoke(user.user.id, clients[0].id.clone()).await.unwrap();
    assert!(second.closed.is_cancelled());
    // Neither an obsolete handshake nor a late detach can undo revocation.
    ws.outdated(super::policy::version("0.1.0").unwrap());
    ws.detach(&second);
    assert!(!ws.attach(other.clone()));
    assert!(!other.closed.is_cancelled());
    attempt(clients[0].clone(), WORKSPACE_VERSION).await;
    assert!(policy.authenticate(&clients[0].id, &clients[0].secret).is_none());
    let restored = Policy::open("none", db, None).unwrap();
    assert!(restored.authenticate(&clients[0].id, &clients[0].secret).is_none());
    assert!(restored.authenticate(&clients[1].id, &clients[1].secret).is_some());
    stop.cancel();
    timeout(WAIT, other.closed.cancelled()).await.unwrap();
}

#[tokio::test]
async fn restoring_a_pairing_removed_while_offline_forgets_the_credential() {
    use tower::ServiceExt;

    let dir = tempfile::tempdir().unwrap();
    let (policy, tls, clients, stop) = paired(dir.path(), "none").await;
    let db = ServerDb::open(dir.path()).unwrap();
    let user = db.user_by_email("employee@example.org".into()).await.unwrap().unwrap();
    let state = local(&dir.path().join("workspace"), "Local").await;
    let saved = json!({"workspace":true, "revision":"local", "connection":clients[0]});
    let key = "gateway_connection:local";
    state.deployment.db.set_setting(key.into(), saved.to_string()).await.unwrap();
    policy.revoke(user.user.id, clients[0].id.clone()).await.unwrap();

    let api = super::pairing::router(&state, tls).with_state(state.web.clone());
    timeout(WAIT, async {
        while state.deployment.db.get_setting_sync(key).unwrap().is_some() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("revoked pairing would be retried at the next startup");
    let request = Request::get("/api/gateway/connection").body(Body::empty()).unwrap();
    let response = api.oneshot(request).await.unwrap();
    let body = to_bytes(response.into_body(), 1024).await.unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), json!({"state":"disconnected"}));
    state.close().await;
    stop.cancel();
}

#[tokio::test]
async fn connector_recovers_from_a_silent_network_partition() {
    use tokio::{io::copy_bidirectional, net::TcpStream, sync::watch};
    let dir = tempfile::tempdir().unwrap();
    let (policy, tls, mut clients, stop) = paired(dir.path(), "none").await;
    let mut client = clients.remove(0);
    let ws = policy.authenticate(&client.id, &client.secret).unwrap();
    let gateway = client.destination.address;
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    client.destination.address = proxy.local_addr().unwrap().to_string();
    let (tx, mut status) = watch::channel(ConnectionState::Connecting);
    let connector = Connector::new(client, tls, tx).unwrap();
    let task = tokio::spawn(stop.clone().run_until_cancelled_owned(connector.run(ready())));

    // Forward real TLS traffic until the probe has completed at both ends.
    let relay = || async {
        let (mut personal, _) = proxy.accept().await.unwrap();
        let mut upstream = TcpStream::connect(&gateway).await.unwrap();
        tokio::select! {
            _ = copy_bidirectional(&mut personal, &mut upstream) => panic!("early disconnect"),
            _ = async {
                while !matches!(ws.state.lock().status, Status::Connected(_)) {
                    sleep(Duration::from_millis(10)).await;
                }
            } => {}
        }
        (personal, upstream)
    };
    let stalled = timeout(WAIT, relay()).await.unwrap();
    assert_eq!(*status.borrow(), ConnectionState::Connected);

    // Neither peer receives a FIN or RST. Advance only the heartbeat timers.
    tokio::time::pause();
    timeout(Duration::from_secs(35), status.wait_for(|s| *s == ConnectionState::Reconnecting))
        .await
        .expect("connector stayed online without a peer")
        .unwrap();
    tokio::time::resume();
    drop(stalled);
    let _replacement = timeout(WAIT, relay()).await.unwrap();
    assert_eq!(*status.borrow(), ConnectionState::Connected);
    stop.cancel();
    timeout(WAIT, task).await.unwrap().unwrap();
}

#[tokio::test]
async fn stalled_bulk_stream_does_not_block_full_duplex_websocket() {
    let dir = tempfile::tempdir().unwrap();
    let (policy, tls, clients, stop) = paired(dir.path(), "none").await;
    let cancelled = CancellationToken::new();
    let marker = cancelled.clone();
    let router = ready()
        .route(
            "/bulk",
            get(move || async move {
                let guard = marker.drop_guard();
                Body::from_stream(futures_util::stream::repeat_with(move || {
                    let _ = &guard;
                    Ok::<_, std::io::Error>(Bytes::from_static(&[42; 16384]))
                }))
            }),
        )
        .route(
            "/download",
            get(|| async {
                let chunks =
                    (0..1024).map(|_| Ok::<_, std::io::Error>(Bytes::from_static(&[0x41; 16_384])));
                Body::from_stream(futures_util::stream::iter(chunks))
            }),
        )
        .route(
            "/socket",
            any(|mut req: Request<Body>| async move {
                assert_eq!(
                    req.extensions().get::<hyper::ext::Protocol>().unwrap().as_str(),
                    "websocket"
                );
                let upgrade = hyper::upgrade::on(&mut req);
                tokio::spawn(async move {
                    let stream = TokioIo::new(upgrade.await.unwrap());
                    let mut echo =
                        WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
                    while let Some(Ok(m)) = echo.next().await {
                        if !m.is_binary() || echo.send(m).await.is_err() {
                            break;
                        }
                    }
                });
                StatusCode::OK
            }),
        );
    let link = attach(&policy, &tls, &clients[0], router).await;
    let mut send = link.sender.clone();
    timeout(WAIT, async {
        let bulk = Request::get("https://workstation/bulk").body(Body::empty()).unwrap();
        let stalled = send.send_request(bulk).await.unwrap();
        let connect = Request::connect("https://workstation/socket")
            .extension(hyper::ext::Protocol::from_static("websocket"))
            .body(Body::empty())
            .unwrap();
        let response = send.send_request(connect).await.unwrap();
        let stream = TokioIo::new(hyper::upgrade::on(response).await.unwrap());
        let mut echo = WebSocketStream::from_raw_socket(stream, Role::Client, None).await;
        let mut bulk_sender = link.sender.clone();
        let downloading = tokio::spawn(async move {
            let download =
                Request::get("https://workstation/download").body(Body::empty()).unwrap();
            let response = bulk_sender.send_request(download).await.unwrap();
            let mut stream = Body::new(response.into_body()).into_data_stream();
            let mut size = 0;
            while let Some(chunk) = stream.next().await {
                let bytes = chunk.unwrap();
                assert!(bytes.iter().all(|&b| b == 0x41));
                size += bytes.len();
            }
            size
        });
        let mut round_trips = Vec::new();
        for n in 0..64 {
            let frame = Message::Binary(Bytes::from(vec![n; 8192]));
            let started = std::time::Instant::now();
            echo.send(frame.clone()).await.unwrap();
            assert_eq!(echo.next().await.unwrap().unwrap(), frame);
            round_trips.push(started.elapsed());
        }
        round_trips.sort_unstable();
        eprintln!("loopback 8 KiB WebSocket RTT p95 during bulk transfer: {:?}", round_trips[60]);
        assert_eq!(downloading.await.unwrap(), 16 * 1024 * 1024);
        drop(stalled);
        cancelled.cancelled().await;
        let probe = Request::get("https://workstation/ready").body(Body::empty()).unwrap();
        let response = send.send_request(probe).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert!(to_bytes(Body::new(response.into_body()), 0).await.unwrap().is_empty());
    })
    .await
    .expect("stalled transfer blocked another stream");
    stop.cancel();
}

use crate::{
    app::{AppOptions, AppState},
    auth::{Deployment, Owner, SESSION_COOKIE},
    db::random_token_b64url,
    history::store::HistoryStore,
    loopback::TrustProxy,
    signed::now_ms,
};
use outpost_protocol::{
    harness::HarnessId,
    history::{
        HistoryBatch, HistoryBatchFile, HistoryCheckpoint, HistoryMachine, HistoryMessage,
        HistoryRole, HistorySource,
    },
    target::Target,
};
use serde_json::{Value, json};

async fn local(dir: &Path, marker: &str) -> AppState {
    let deployment = Arc::new(Deployment::open_local(dir.to_owned(), None, false, None).unwrap());
    let machine =
        HistoryMachine { id: "same-id".into(), name: marker.into(), host: "private".into() };
    deployment
        .db
        .add_target(
            Owner::local().user_id,
            Target::Outbound {
                id: machine.id.clone(),
                name: marker.into(),
                created_at: "2026-12-01T00:00:00Z".into(),
                environment: None,
            },
        )
        .await
        .unwrap();
    let store = HistoryStore::open(&dir.join("history.sqlite"), "seed").unwrap();
    let file = HistoryBatchFile {
        source: HistorySource {
            id: "source".into(),
            tool: HarnessId::Codex,
            native_id: "same-session".into(),
            path: "/work/test.jsonl".into(),
            cwd: "/work".into(),
            home: "/work".into(),
            size: 1000,
            modified: "1".into(),
            title: marker.into(),
            managed_session_id: None,
            forked_from: None,
        },
        checkpoint: HistoryCheckpoint {
            offset: 1000,
            size: 1000,
            source_size: 1000,
            modified: "1".into(),
            generation: "g".into(),
            prefix: sha256_hex(b"a"),
            tail: sha256_hex(b"a"),
            tail_size: 1,
            prefix_size: 1,
            identity: None,
        },
        reset: true,
        pending: false,
        messages: ["上下文", "构建完成", marker]
            .into_iter()
            .enumerate()
            .map(|(i, text)| HistoryMessage {
                position: i as u64,
                identity: format!("msg-{i}"),
                role: HistoryRole::User,
                kind: "message".into(),
                text: text.into(),
                timestamp: Some("2026-12-01T12:00:00Z".into()),
                turn_id: None,
                truncated: false,
                total_chars: text.chars().count() as u64,
                content_hash: sha256_hex(text.as_bytes()),
            })
            .collect(),
    };
    store
        .ingest_batch(machine, HistoryBatch { files: vec![file], warnings: vec![] }, true)
        .await
        .unwrap();
    drop(store);
    workspace(deployment).await
}

async fn workspace(deployment: Arc<Deployment>) -> AppState {
    AppState::new(AppOptions {
        deployment,
        env: Default::default(),
        trust_proxy: TrustProxy::default(),
        multiplex: false,
        client_dir: None,
        start_initial_local_setup: false,
    })
    .await
    .unwrap()
}

async fn login(db: &ServerDb, name: &str) -> (Owner, String) {
    let user =
        db.create_user(format!("{name}@example.org"), name.into(), "unused".into()).await.unwrap();
    let expiry = now_ms() + 600_000;
    db.issue_account_token(user.id.clone(), "verify", name.into(), expiry).await.unwrap();
    db.consume_account_token(name.into(), "verify", None).await.unwrap();
    browser_session(db, user.id).await
}

async fn browser_session(db: &ServerDb, user_id: String) -> (Owner, String) {
    let token = random_token_b64url();
    let login_id = Uuid::new_v4().to_string();
    db.insert_web_session(
        login_id.clone(),
        sha256_hex(token.as_bytes()),
        user_id.clone(),
        now_ms() + 600_000,
    )
    .await
    .unwrap();
    (Owner { user_id, login_id }, format!("{SESSION_COOKIE}={token}"))
}

async fn hosted(dir: &Path, origin: &str) -> Arc<Deployment> {
    // Each hosted startup hashes a dummy password. Leave two of the four
    // process-wide scrypt permits for the login and password tests.
    static STARTUPS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let _permit = STARTUPS.acquire().await.unwrap();
    Arc::new(
        Deployment::open_hosted(
            dir.to_owned(),
            origin,
            None,
            Some(Some(crate::auth::AccountMailer::Log)),
            &Default::default(),
        )
        .await
        .unwrap(),
    )
}

#[cfg(unix)]
#[test]
fn gateway_audit_policy_requires_operator_write_access_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("gateway.json");
    fs::write(
        &path,
        json!({
            "tunnelListen":"127.0.0.1:0", "minimumVersion":"none",
            "tls":{"certificate":"gateway.crt","privateKey":"gateway.key"},
            "audit":{"mode":"off"}
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    super::Config::read(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o664)).unwrap();
    assert!(super::Config::read(&path).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o770)).unwrap();
    assert!(super::Config::read(&path).is_err());
}

#[tokio::test]
async fn gateway_rejects_private_files_under_public_client_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let root = dir.join("client");
    fs::create_dir(&root).unwrap();
    let lab = lab(dir).await;
    let config = dir.join("gateway.json");
    let data = dir.join("accounts");
    fs::File::create(&config).unwrap();
    fs::create_dir(&data).unwrap();
    let mut cfg = super::Config {
        admin_listen: None,
        tunnel_listen: lab.tcp.local_addr().unwrap(),
        tls: lab.server,
        signup_open: false,
        next_pin: None,
        minimum_version: "none".into(),
        audit: super::AuditConfig::Off { archive: None },
    };
    cfg.check_web_root(&root, &config, &data).unwrap();
    let public = root.join("private");
    fs::File::create(&public).unwrap();
    assert!(cfg.check_web_root(&root, &public, &data).is_err());
    assert!(cfg.check_web_root(&root, &config, &root).is_err());
    cfg.audit = super::AuditConfig::Required(JournalConfig {
        database: root.join("../client/private"),
        notice: "IT".into(),
    });
    assert!(cfg.check_web_root(&root, &config, &data).is_err());
    cfg.audit = super::AuditConfig::Off { archive: None };
    cfg.tls.private_key = public;
    assert!(cfg.check_web_root(&root, &config, &data).is_err());
}

#[tokio::test]
async fn two_real_workspaces_search_and_audit_are_isolated() {
    let tmp = super::audit::test_volume();
    let dir = tmp.path();
    let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", http.local_addr().unwrap());
    let data = dir.join("gateway");
    let dep = hosted(&data, &base).await;
    let Lab { server, tcp, tls, .. } = lab(dir).await;
    let mut cookies = Vec::new();
    let mut owners = Vec::new();
    for i in 0..2 {
        let (owner, cookie) = login(&dep.db, &format!("user{i}")).await;
        owners.push(owner);
        cookies.push(cookie);
    }
    let (_, db) = tempfile::NamedTempFile::new_in(dir).unwrap().keep().unwrap();
    let web_root = dir.join("client");
    fs::create_dir(&web_root).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&db, web_root.join("index.html")).unwrap();
    let config = super::Config {
        admin_listen: None,
        tunnel_listen: tcp.local_addr().unwrap(),
        tls: server,
        signup_open: false,
        next_pin: None,
        minimum_version: WORKSPACE_VERSION.into(),
        audit: super::AuditConfig::Required(JournalConfig {
            database: db.clone(),
            notice: "Reviewed by IT for 30 days".into(),
        }),
    };
    let gateway = super::Gateway::build(
        config,
        dep.clone(),
        TrustProxy::default(),
        Some(web_root),
        tcp,
        None,
    )
    .unwrap();
    let policy = gateway.tunnels.policy.clone();
    let stop = CancellationToken::new();
    let server = tokio::spawn(gateway.serve(http, stop.clone().cancelled_owned()));
    let http = reqwest::Client::builder().no_proxy().timeout(WAIT).build().unwrap();
    for path in ["/", "/index.html", "/api/gateway/audit"] {
        let response = http.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    let get =
        |i: usize, path: &str| http.get(format!("{base}/api/{path}")).header("cookie", &cookies[i]);
    let mut clients = Vec::new();
    let mut revisions = Vec::new();
    for (i, cookie) in cookies.iter().enumerate() {
        let invite: Value = http
            .post(format!("{base}/api/gateway/token"))
            .header("x-outpost-version", WORKSPACE_VERSION)
            .header("cookie", cookie)
            .header("x-outpost-request", "1")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let (destination, token) = Destination::parse(invite["token"].as_str().unwrap()).unwrap();
        let preview = destination.preview(&tls, token).await.unwrap();
        assert_eq!(preview.email, format!("user{i}@example.org"));
        assert_eq!(preview.notice.as_deref(), Some("Reviewed by IT for 30 days"));
        let mut stale = destination.preview(&tls, token).await.unwrap();
        if i == 0 {
            stale.notice = None;
        } else {
            stale.email = "another@example.org".into();
        }
        // Reject the change before registering or consuming the token.
        assert!(destination.register(&tls, token, &stale, "Stale".into()).await.is_err());
        clients.push(destination.register(&tls, token, &preview, "Work PC".into()).await.unwrap());
        let view: Value = get(i, "auth/session").send().await.unwrap().json().await.unwrap();
        revisions.push(view["gateway"]["servers"][0]["revision"].as_str().unwrap().to_owned());
        assert!(destination.register(&tls, token, &preview, "Replay".into()).await.is_err());
    }
    let post = |i: usize, path: &str, body: Value| {
        http.post(format!("{base}/api/{path}"))
            .header("cookie", &cookies[i])
            .header(SERVER_HEADER, &clients[i].id)
            .header(REVISION_HEADER, &revisions[i])
            .header("x-outpost-request", "1")
            .header("x-outpost-version", WORKSPACE_VERSION)
            .json(&body)
    };
    let remote = |i: usize, path: &str| {
        get(i, path)
            .header(SERVER_HEADER, &clients[i].id)
            .header(REVISION_HEADER, &revisions[i])
            .header("x-outpost-version", WORKSPACE_VERSION)
    };
    let status = |i| remote(i, "history/status");
    assert_eq!(
        get(0, "history/status")
            .header(SERVER_HEADER, &clients[1].id)
            .header("x-outpost-version", WORKSPACE_VERSION)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        http.delete(format!("{base}/api/gateway/servers/{}", clients[1].id))
            .header("cookie", &cookies[0])
            .header("x-outpost-request", "1")
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let query = json!({"query":"构建完成","mode":"keyword"});
    let mut locals = Vec::new();
    let mut cursors = Vec::new();
    for (i, marker) in ["Private alpha", "Private beta"].into_iter().enumerate() {
        let state = local(&dir.join(format!("local{i}")), marker).await;
        let ack = json!({"revision":revisions[i]});
        let path = format!("gateway/servers/{}/acknowledge", clients[i].id);
        assert_eq!(status(i).send().await.unwrap().status(), StatusCode::FORBIDDEN);
        assert_eq!(
            post(1 - i, &path, ack.clone()).send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(post(i, &path, ack).send().await.unwrap().status(), StatusCode::NO_CONTENT);
        assert_eq!(status(i).send().await.unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);
        attach(
            &policy,
            &tls,
            &clients[i],
            super::proxy::workstation(&state, "local", &clients[i].id, || true),
        )
        .await;
        let targets: Value = remote(i, "targets")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(targets[0]["name"], marker);
        assert_eq!(targets.as_array().unwrap().len(), 1);
        assert_eq!(
            remote(i, "targets/00000000-0000-0000-0000-000000000000/sessions")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        let invalid = post(i, "targets", json!({})).send().await.unwrap();
        assert_eq!(invalid.status(), StatusCode::UNPROCESSABLE_ENTITY);
        let health: Value =
            status(i).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        assert_eq!(health["mode"], "local");
        assert_eq!(health["machines"][0]["name"], marker);
        let hits = post(i, "history/search", query.clone())
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(hits.headers()["cache-control"], "no-store");
        let hits: Value = hits.json().await.unwrap();
        assert_eq!(hits["results"][0]["title"], marker);
        assert!(hits["results"][0]["machine"].get("host").is_none());
        assert!(hits.get("machines").is_none());
        assert!(hits.get("embeddingError").is_none());
        let cursor = json!({"cursor":hits["results"][0]["cursor"]});
        let context: Value =
            post(i, "history/context", cursor.clone()).send().await.unwrap().json().await.unwrap();
        assert!(context.get("machine").is_none());
        assert_eq!(context["messages"][0]["text"], "上下文");
        assert_eq!(context["messages"][2]["text"], marker);
        let message: Value =
            post(i, "history/message", cursor.clone()).send().await.unwrap().json().await.unwrap();
        assert!(message.get("machine").is_none());
        assert_eq!(message["text"], "构建完成");
        cursors.push(cursor);
        locals.push(state);
    }
    assert!(
        post(1, "history/message", cursors[0].clone())
            .send()
            .await
            .unwrap()
            .status()
            .is_client_error()
    );
    for path in [
        "targets",
        "account/ssh-key",
        "history/refresh",
        "history/search?x=1",
        "gateway/admin",
        "gateway/audit",
        "gateway/audit/events",
        "desktop/targets",
        "terminal",
    ] {
        assert!(get(0, path).send().await.unwrap().status().is_client_error(), "{path}");
    }
    for invalid in [
        get(0, "history/status")
            .header(SERVER_HEADER, &clients[0].id)
            .header("x-outpost-version", WORKSPACE_VERSION),
        status(0).header(REVISION_HEADER, &revisions[0]),
        get(0, "history/status")
            .header(SERVER_HEADER, &clients[0].id)
            .header("x-outpost-version", WORKSPACE_VERSION)
            .header(REVISION_HEADER, &revisions[1]),
    ] {
        assert_eq!(invalid.send().await.unwrap().status(), StatusCode::PRECONDITION_FAILED);
    }
    for invalid in [
        get(0, "history/status").header(SERVER_HEADER, &clients[0].id),
        status(0).header("x-outpost-version", "1.0.10"),
        get(0, "history/status")
            .header(SERVER_HEADER, &clients[0].id)
            .header("x-outpost-version", "0.1.0"),
    ] {
        assert_eq!(invalid.send().await.unwrap().status(), StatusCode::UPGRADE_REQUIRED);
    }
    let cross = status(0).header("origin", "https://invalid.example").send().await.unwrap();
    assert_eq!(cross.status(), StatusCode::FORBIDDEN);
    let missing = http
        .post(format!("{base}/api/history/search"))
        .header("cookie", &cookies[0])
        .json(&query)
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::FORBIDDEN);
    let journal = rusqlite::Connection::open(&db).unwrap();
    let events = super::read_audit(&db, None, 100).unwrap();
    assert_eq!(events.len(), 32);
    for (i, client) in clients.iter().enumerate() {
        let server: Vec<_> = events.iter().filter(|e| e["serverId"] == client.id).collect();
        let ack = server[0];
        assert_eq!(ack["phase"], "acknowledgement");
        assert_eq!(ack["noticeSha256"], sha256_hex(b"Reviewed by IT for 30 days"));
        assert_eq!(ack["revision"], revisions[i]);
        let account = dep.db.user_by_email(format!("user{i}@example.org")).await.unwrap().unwrap();
        assert_eq!(ack["accountId"], account.user.id);
        for pair in server[1..].chunks(2) {
            assert_eq!(pair[0]["phase"], "request");
            assert_eq!(pair[1]["phase"], "response");
            assert_eq!(pair[0]["operationId"], pair[1]["operationId"]);
            assert_eq!(pair[0]["revision"], ack["revision"]);
            assert_eq!(pair[1]["loginId"], ack["loginId"]);
        }
        let search = server
            .iter()
            .find(|e| e["operation"] == "POST /api/history/search" && e["status"] == 200)
            .unwrap();
        assert_eq!(search["resultCount"], 1);
    }
    let archive = fs::read(&db).unwrap();
    for excluded in [
        "构建完成",
        "Private alpha",
        "user0@example.org",
        "Reviewed by IT",
        cursors[0]["cursor"].as_str().unwrap(),
        cookies[0].split_once('=').unwrap().1,
    ] {
        assert!(!archive.windows(excluded.len()).any(|w| w == excluded.as_bytes()));
        assert!(!json!(events).to_string().contains(excluded));
    }
    assert!(!data.join("history.sqlite").exists() && !data.join("history").exists());

    // Exercise the same audited routes with an app login, without a browser cookie.
    {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let access = crate::auth::DesktopAccess::new(dep.clone());
        let verifier = random_token_b64url();
        let auth = access
            .start(
                sha256_b64url(verifier.as_bytes()),
                random_token_b64url(),
                None,
            )
            .unwrap();
        let link = access.approve(&auth.request_id, &owners[0], true).unwrap();
        let app = access
            .exchange(link.rsplit('/').next().unwrap(), &verifier)
            .await
            .unwrap();
        let request = |i: usize, path: &str| {
            http.post(format!("{base}/api/history/{path}"))
                .header(SERVER_HEADER, &clients[i].id)
                .header(REVISION_HEADER, &revisions[i])
                .header("x-outpost-request", "1")
                .header("x-outpost-version", WORKSPACE_VERSION)
                .bearer_auth(&app.token)
        };
        let hits: Value = request(0, "search")
            .json(&query)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(hits["results"][0]["title"], "Private alpha");
        for path in ["context", "message"] {
            request(0, path)
                .json(&cursors[0])
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }
        assert_eq!(
            request(1, "search")
                .json(&query)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        let invalid = post(0, "history/search", query.clone())
            .bearer_auth("invalid")
            .send()
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);

        let mut req = format!(
            "{}/api/chat?protocol={}",
            base.replace("http://", "ws://"),
            outpost_protocol::chat::CHAT_PROTOCOL_VERSION
        )
        .into_client_request()
        .unwrap();
        let headers = req.headers_mut();
        headers.insert("origin", base.parse().unwrap());
        headers.insert(
            "authorization",
            format!("Bearer {}", app.token).parse().unwrap(),
        );
        headers.insert(SERVER_HEADER, clients[0].id.parse().unwrap());
        headers.insert(REVISION_HEADER, revisions[0].parse().unwrap());
        headers.insert("x-outpost-version", WORKSPACE_VERSION.parse().unwrap());
        let (mut chat, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        let frame = timeout(WAIT, chat.next()).await.unwrap().unwrap().unwrap();
        let hello: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
        assert_eq!(hello["type"], "hello");
        chat.close(None).await.unwrap();
    }

    // Sign valid Chat grants on the correct server. Neither direct access nor
    // another Gateway login can authorize this browser's file request.
    for owner in [Owner::local(), Owner::gateway("local".into(), &clients[0].id, "other")] {
        let grant = locals[0].chat.tokens.issue_file_grant(&owner);
        let reply = remote(0, &format!("chat/channels/{}/files", Uuid::new_v4()))
            .bearer_auth(grant)
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    }

    // A second SQLite connection holds a write lock. Observe dispatch from
    // the far side of the real tunnel independently of the journal writer.
    let (sent, mut received) = tokio::sync::mpsc::channel(1);
    let observed = ready().route(
        "/api/history/status",
        axum::routing::get(move |headers: axum::http::HeaderMap| async move {
            for private in ["cookie", "authorization", SERVER_HEADER, REVISION_HEADER] {
                assert!(!headers.contains_key(private));
            }
            let (release, wait) = tokio::sync::oneshot::channel();
            sent.send(release).await.unwrap();
            wait.await.unwrap();
            axum::Json(json!({"private":true}))
        }),
    );
    attach(&policy, &tls, &clients[1], observed).await;
    journal.execute_batch("BEGIN IMMEDIATE").unwrap();
    let request = tokio::spawn(status(1).header("authorization", "private").send());
    assert!(timeout(Duration::from_millis(100), received.recv()).await.is_err());
    assert!(!request.is_finished());
    journal.execute_batch("COMMIT").unwrap();
    timeout(WAIT, received.recv()).await.unwrap().unwrap().send(()).unwrap();
    assert_eq!(request.await.unwrap().unwrap().status(), StatusCode::OK);

    // A different login for the same account is revoked while its response
    // waits for the audit disk. No headers or body may escape in the interim.
    let user = dep.db.user_by_email("user1@example.org".into()).await.unwrap().unwrap();
    let (_, cookie) = browser_session(&dep.db, user.user.id).await;
    let req = http
        .get(format!("{base}/api/history/status"))
        .header("cookie", &cookie)
        .header(SERVER_HEADER, &clients[1].id)
        .header(REVISION_HEADER, &revisions[1])
        .header("x-outpost-version", WORKSPACE_VERSION);
    let mut request = tokio::spawn(req.send());
    let release = timeout(WAIT, received.recv()).await.unwrap().unwrap();
    journal.execute_batch("BEGIN IMMEDIATE").unwrap();
    release.send(()).unwrap();
    assert!(timeout(Duration::from_millis(100), &mut request).await.is_err());
    dep.db
        .revoke_web_session(sha256_hex(cookie.split_once('=').unwrap().1.as_bytes()))
        .await
        .unwrap();
    journal.execute_batch("COMMIT").unwrap();
    let revoked = request.await.unwrap().unwrap();
    assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
    assert!(!revoked.text().await.unwrap().contains("private"));

    // An already-admitted, idle event stream must also stop when the audit
    // writer fails, even though no new application event wakes the stream.
    let logs = remote(0, "logs/stream").send().await.unwrap();
    assert_eq!(logs.status(), StatusCode::OK);
    assert_eq!(logs.headers()["content-type"], "text/event-stream");

    // Simulate losing durable storage between dispatch and release.
    journal
        .execute_batch(
            "CREATE TRIGGER fail_response BEFORE INSERT ON gateway_events
        WHEN NEW.status IS NOT NULL BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .unwrap();
    let failed = post(0, "history/search", query.clone()).send().await.unwrap();
    assert_eq!(failed.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(!failed.text().await.unwrap().contains("Private alpha"));
    assert!(timeout(Duration::from_secs(1), logs.bytes()).await.unwrap().is_err());
    journal.execute_batch("DROP TRIGGER fail_response").unwrap();
    let last = super::read_audit(&db, None, 1).unwrap();
    assert_eq!(last[0]["operation"], "POST /api/history/search");
    assert_eq!(last[0]["phase"], "request");
    assert_eq!(status(1).send().await.unwrap().status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(received.try_recv().is_err());
    assert_eq!(
        post(0, "auth/logout", json!({})).send().await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(status(0).send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    stop.cancel();
    server.await.unwrap().unwrap();
    let direct = locals[0].history.call(&Owner::local(), "search_history", query).await.unwrap();
    assert_eq!(direct["results"][0]["title"], "Private alpha");
    for state in locals {
        state.close().await;
    }
}

#[test]
fn version_policy_is_numeric_explicit_and_independent_of_build_metadata() {
    let temp = tempfile::tempdir().unwrap();
    let db = ServerDb::open(temp.path()).unwrap();
    let policy = Policy::open("1.0.12", db.clone(), None).unwrap();
    for (reported, allow) in [
        ("1.0.9", false),
        ("1.0.12-rc.1", false),
        ("1.0.12", true),
        ("1.0.12+build.5", true),
        ("1.0.13", true),
        ("1.1.0", true),
    ] {
        assert_eq!(policy.admits(&super::policy::version(reported).unwrap()), allow);
    }
    let policy = Policy::open("1.0.12+build.5", db, None).unwrap();
    assert!(policy.admits(&super::policy::version("1.0.12").unwrap()));
    for bad in ["", "1", "v1.0.12", "1.0.01", "1.0.12,2.0.0", &"0".repeat(100)] {
        assert!(Policy::minimum(bad).is_err());
        assert!(super::policy::version(bad).is_none());
    }
    for invalid in [
        json!({}),
        json!({"mode":"unknown"}),
        json!({"mode":"required"}),
        json!({"mode":"off", "database":"other"}),
    ] {
        assert!(serde_json::from_value::<super::AuditConfig>(invalid).is_err());
    }
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("missing");
    assert!(
        super::Audit::open(super::AuditConfig::Required(JournalConfig {
            database: path.clone(),
            notice: "IT".into(),
        }))
        .is_err()
    );
    assert!(!path.exists());
}

#[tokio::test]
async fn invalid_tokens_and_unreviewed_operations_are_rejected() {
    let secret = random_token_b64url();
    for address in ["https://example.org", "host/path", "host:123?x", "a:b@host", "host#x", ""] {
        assert!(Destination::parse(&format!("op2|{address}|{secret}|{secret}")).is_err());
    }
    for code in ["", "op2|localhost|x|y", "op2|localhost|x", "op2|host|x|y|z"] {
        assert!(Destination::parse(code).is_err());
    }
    // Even an authenticated tunnel cannot reach account management,
    // credential minting, machine listeners, pairing or the admin console.
    use tower::ServiceExt;
    let tmp = tempfile::tempdir().unwrap();
    let state = local(tmp.path(), "private").await;
    let server = Uuid::new_v4().to_string();
    let login = Uuid::new_v4().to_string();
    let router = super::proxy::workstation(&state, "local", &server, || true);
    for path in [
        "/api/gateway/connection",
        "/api/gateway/preview",
        "/api/gateway/token",
        "/api/auth/session",
        "/api/account/password",
        "/api/desktop/authorizations",
        "/api/machine/enroll",
        "/api/machine/connect",
        "/api/install/machine.sh",
        "/api/gateway/admin",
        "/api/gateway/terminal",
        "/api/admin/audit",
    ] {
        let req =
            Request::get(path).header("x-outpost-login-id", &login).body(Body::empty()).unwrap();
        assert_eq!(
            router.clone().oneshot(req).await.unwrap().status(),
            StatusCode::NOT_FOUND,
            "{path}"
        );
    }
    let req = Request::get("/api/targets").body(Body::empty()).unwrap();
    assert_eq!(router.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN);
    // The machine installer must target the paired server. A local server
    // without a machine origin cannot infer a reachable URL from a tunnel.
    let add = Request::post("/api/targets")
        .header("content-type", "application/json")
        .header("x-outpost-login-id", &login)
        .body(Body::from(r#"{"kind":"outbound","name":"Build host"}"#))
        .unwrap();
    let response = router.clone().oneshot(add).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let target: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    let issue =
        Request::post(format!("/api/targets/{}/enrollment", target["id"].as_str().unwrap()))
            .header("x-outpost-login-id", &login)
            .body(Body::empty())
            .unwrap();
    let rejected = router.clone().oneshot(issue).await.unwrap();
    assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
    assert!(state.pending_enrollments.lock().is_empty());

    let req = Request::post("/api/history/context")
        .header("content-type", "application/json")
        .header("x-outpost-login-id", &login)
        .body(Body::from(vec![0; 32_769]))
        .unwrap();
    assert_eq!(router.oneshot(req).await.unwrap().status(), StatusCode::PAYLOAD_TOO_LARGE);
    state.close().await;
}

#[tokio::test]
async fn restarting_with_required_audit_rechecks_saved_logins_and_revokes_old_grants() {
    use super::{AuditConfig, Config, Gateway};
    use tower::ServiceExt;

    let tmp = super::audit::test_volume();
    let dir = tmp.path();
    let dep = hosted(&dir.join("hub"), "http://127.0.0.1").await;
    let (owner, cookie) = login(&dep.db, "employee").await;
    let state = local(&dir.join("personal"), "Private").await;
    let mut previous: Option<String> = None;
    let db = dir.join("archive.sqlite");
    let mut saved: Option<Connection> = None;
    for required in [false, true] {
        let Lab { server, tcp, tls, destination } = lab(dir).await;
        let audit = if required {
            tempfile::NamedTempFile::new_in(dir).unwrap().persist(&db).unwrap();
            AuditConfig::Required(JournalConfig { database: db.clone(), notice: "IT".into() })
        } else {
            AuditConfig::Off { archive: None }
        };
        let cfg = Config {
            admin_listen: None,
            tunnel_listen: tcp.local_addr().unwrap(),
            tls: server,
            signup_open: false,
            next_pin: None,
            minimum_version: "none".into(),
            audit,
        };
        let gateway =
            Gateway::build(cfg, dep.clone(), TrustProxy::default(), None, tcp, None).unwrap();
        let policy = gateway.tunnels.policy.clone();
        let shutdown = gateway.shutdown;
        let listener = tokio::spawn(gateway.tunnels.run(shutdown.clone()));
        let client = if let Some(mut c) = saved.take() {
            c.destination = destination;
            c
        } else {
            let token = policy.invite(owner.clone(), "employee@example.org".into()).unwrap();
            let preview = destination.preview(&tls, &token).await.unwrap();
            destination.register(&tls, &token, &preview, "PC".into()).await.unwrap()
        };
        let request_at = |path: &str, ack: Option<Value>, revision: &str| {
            let builder = Request::builder()
                .uri(path)
                .header("host", "127.0.0.1")
                .header("cookie", &cookie)
                .header(SERVER_HEADER, &client.id)
                .header(REVISION_HEADER, revision)
                .header("x-outpost-version", WORKSPACE_VERSION)
                .header("x-outpost-request", "1");
            let req = match ack {
                Some(body) => builder
                    .method("POST")
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string())),
                None => builder.body(Body::empty()),
            };
            gateway.router.clone().oneshot(req.unwrap())
        };
        let link = attach(
            &policy,
            &tls,
            &client,
            super::proxy::workstation(&state, "local", &client.id, || true),
        )
        .await;
        let ack = &format!("/api/gateway/servers/{}/acknowledge", client.id);
        let status = "/api/history/status";
        let rev = policy.owned(&owner.user_id, &client.id).unwrap().revision.to_string();
        let request = |path: &str, body| request_at(path, body, &rev);
        if let Some(stale) = &previous {
            assert_eq!(
                request(ack, Some(json!({"revision":stale}))).await.unwrap().status(),
                StatusCode::CONFLICT
            );
        }
        let tampered = json!({"revision":rev, "audit":"off"});
        assert!(request(ack, Some(tampered)).await.unwrap().status().is_client_error());
        assert_eq!(request(status, None).await.unwrap().status(), StatusCode::FORBIDDEN);
        assert_eq!(
            request(ack, Some(json!({"revision":rev}))).await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
        if let Some(stale) = &previous {
            // A second tab has accepted the new policy. This tab still displays the old one.
            assert_eq!(
                request_at(status, None, stale).await.unwrap().status(),
                StatusCode::PRECONDITION_FAILED
            );
        }
        assert_eq!(request(status, None).await.unwrap().status(), StatusCode::OK);
        if required {
            let events = super::read_audit(&db, Some(0), 10).unwrap();
            assert_eq!(events.len(), 3);
            assert_eq!(events[0]["phase"], "acknowledgement");
            assert_eq!(events[0]["loginId"], owner.login_id);

            // A failed acknowledgement cannot unlock a second server, and
            // the same failed journal also blocks the previously approved one.
            let token = policy.invite(owner.clone(), "employee@example.org".into()).unwrap();
            let id = policy
                .register(&sha256_b64url(token.as_bytes()), "Other".into(), random_token_b64url())
                .await
                .unwrap();
            let other = policy.owned(&owner.user_id, &id).unwrap();
            let journal = rusqlite::Connection::open(&db).unwrap();
            journal
                .execute_batch(
                    "CREATE TRIGGER fail_notice BEFORE INSERT ON gateway_events
                 WHEN NEW.notice_sha256 IS NOT NULL BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
                )
                .unwrap();
            let path = format!("/api/gateway/servers/{id}/acknowledge");
            let other_revision = other.revision.to_string();
            let failed = request(&path, Some(json!({"revision":other_revision}))).await.unwrap();
            assert_eq!(failed.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert!(!other.state.lock().acknowledged);
            assert_eq!(
                request(status, None).await.unwrap().status(),
                StatusCode::SERVICE_UNAVAILABLE
            );
        } else {
            assert!(!db.exists());
        }
        previous = Some(rev);
        saved = Some(client);
        shutdown.cancel();
        listener.await.unwrap().unwrap();
        assert!(link.closed.is_cancelled());
    }
    state.close().await;
}

#[tokio::test]
async fn issuance_supersedes_pending_token_and_redeem_is_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let db = ServerDb::open(dir.path()).unwrap();
    let (owner, cookie) = login(&db, "employee").await;
    let policy = Arc::new(Policy::open("none", db.clone(), None).unwrap());
    let issue = || {
        let token = policy.invite(owner.clone(), "employee@example.org".into()).unwrap();
        sha256_b64url(token.as_bytes())
    };
    let old = issue();
    assert!(policy.preview(&old).is_some());
    let current = issue();
    assert!(policy.preview(&old).is_none());
    let redeem = |name: &str| policy.register(&current, name.into(), random_token_b64url());
    let (a, b) = tokio::join!(redeem("A"), redeem("B"));
    assert_ne!(a.is_ok(), b.is_ok());
    assert!(policy.preview(&current).is_none());
    assert_eq!(policy.servers(&owner.user_id).len(), 1);
    let last = issue();
    db.revoke_web_session(sha256_hex(cookie.split_once('=').unwrap().1.as_bytes())).await.unwrap();
    assert!(policy.preview(&last).is_none());
    assert!(policy.register(&last, "C".into(), random_token_b64url()).await.is_err());
}

#[tokio::test]
async fn closed_signup_and_temporary_password_grant_no_session_until_replaced() {
    use tower::ServiceExt;
    let dir = tempfile::tempdir().unwrap();
    let email = "new@example.org";
    let password = super::create_user(dir.path(), email).await.unwrap();
    let lab = lab(dir.path()).await;
    let cfg = super::Config {
        admin_listen: None,
        tunnel_listen: lab.tcp.local_addr().unwrap(),
        tls: lab.server,
        minimum_version: "none".into(),
        signup_open: false,
        next_pin: None,
        audit: super::AuditConfig::Off { archive: None },
    };
    let deployment = Arc::new(
        Deployment::open_web(
            dir.path().to_owned(),
            "https://gateway.example.org",
            Some(true),
            Some(None),
            &Default::default(),
            false,
        )
        .await
        .unwrap(),
    );
    let gateway =
        super::Gateway::build(cfg, deployment, TrustProxy::default(), None, lab.tcp, None).unwrap();
    let post = |path: &str, body: Value| {
        let request = Request::post(format!("/api/{path}"))
            .header("host", "gateway.example.org")
            .header("x-outpost-request", "1")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        gateway.router.clone().oneshot(request)
    };
    for path in [
        "auth/signup",
        "auth/resend-verification",
        "auth/verify-email",
        "auth/forgot-password",
        "auth/reset-password",
    ] {
        assert_eq!(post(path, json!({})).await.unwrap().status(), StatusCode::NOT_FOUND);
    }
    assert_eq!(post("gateway/token", json!({})).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    let credentials = json!({"email":email,"password":password});
    let start = post("auth/login", credentials.clone()).await.unwrap();
    assert_eq!(start.status(), StatusCode::OK);
    assert!(!start.headers().contains_key("set-cookie"));
    let response: Value =
        serde_json::from_slice(&to_bytes(start.into_body(), 1024).await.unwrap()).unwrap();
    assert_eq!(response, json!({"passwordChangeRequired":true}));
    let mut change = credentials.clone();
    change["newPassword"] = json!(random_token_b64url());
    let complete = post("auth/login", change).await.unwrap();
    assert_eq!(complete.status(), StatusCode::OK);
    assert!(complete.headers().contains_key("set-cookie"));
    assert_eq!(post("auth/login", credentials).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    gateway.shutdown.cancel();
}

#[tokio::test]
async fn hosted_pairing_belongs_only_to_the_workspace_that_confirmed_it() {
    use tower::ServiceExt;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let db = ServerDb::open(&dir.join("gateway")).unwrap();
    let (employee, _) = login(&db, "employee").await;
    let policy = Arc::new(Policy::open("none", db, None).unwrap());
    let Lab { server, tcp, tls, destination } = lab(dir).await;
    let (acceptor, expires, _) = server.acceptor().unwrap();
    let stop = CancellationToken::new();
    tokio::spawn(
        Listener { tcp, tls: acceptor, expires, policy: policy.clone() }.run(stop.clone()),
    );

    let dep = hosted(&dir.join("hosted"), "https://workspace.example.org").await;
    let (alice, a) = login(&dep.db, "alice").await;
    let (bob, b) = login(&dep.db, "bob").await;
    for (owner, name) in [(&alice, "Alice machine"), (&bob, "Bob machine")] {
        dep.db
            .add_target(
                owner.user_id.clone(),
                Target::Outbound {
                    id: Uuid::new_v4().to_string(),
                    name: name.into(),
                    created_at: "2026-12-01T00:00:00Z".into(),
                    environment: None,
                },
            )
            .await
            .unwrap();
    }

    let state = workspace(dep.clone()).await;
    let token = policy.invite(employee.clone(), "employee@example.org".into()).unwrap();
    let input = json!({"token":destination.code(&token)});
    let request = |router: &Router, cookie: &str, method: &str, path: &str, body: Value| {
        let req = Request::builder()
            .uri(format!("/api/gateway/{path}"))
            .method(method)
            .header("host", "workspace.example.org")
            .header("cookie", cookie)
            .header("content-type", "application/json")
            .header("x-outpost-request", "1")
            .body(Body::from(body.to_string()))
            .unwrap();
        router.clone().oneshot(req)
    };
    let production = crate::routes::build_router(state.clone());
    for (method, path) in [
        ("GET", "connection"),
        ("DELETE", "connection"),
        ("POST", "preview"),
        ("POST", "connection"),
    ] {
        assert_eq!(
            request(&production, "", method, path, input.clone()).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
    }
    // The ordinary production client refuses the lab's loopback destination.
    let denied = request(&production, &a, "POST", "preview", input.clone()).await.unwrap();
    assert_eq!(denied.status(), StatusCode::BAD_REQUEST);
    assert!(
        String::from_utf8(to_bytes(denied.into_body(), 2048).await.unwrap().to_vec())
            .unwrap()
            .contains("public address")
    );

    let router =
        |state: &AppState| super::pairing::router(state, tls.clone()).with_state(state.web.clone());
    let api = router(&state);
    let status = |router: &Router, cookie: &str| {
        let response = request(router, cookie, "GET", "connection", Value::Null);
        async move {
            let response = response.await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            serde_json::from_slice::<Value>(&to_bytes(response.into_body(), 2048).await.unwrap())
                .unwrap()
        }
    };
    let preview = request(&api, &a, "POST", "preview", input).await.unwrap();
    assert_eq!(preview.status(), StatusCode::OK);
    let review: Value =
        serde_json::from_slice(&to_bytes(preview.into_body(), 2048).await.unwrap()).unwrap();
    let mut confirm = json!({"reviewId":review["reviewId"],"name":"Selected workspace"});
    // A stale browser must not grant more than its user reviewed or use up the invitation.
    for read_only in [None, Some(false)] {
        if let Some(value) = read_only {
            confirm["workspace"] = json!(value);
        }
        let response = request(&api, &a, "POST", "connection", confirm.clone()).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    assert!(policy.servers(&employee.user_id).is_empty());
    confirm["workspace"] = json!(true);
    assert_eq!(
        request(&api, &b, "POST", "connection", confirm.clone()).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let mut stale = confirm.clone();
    stale["reviewId"] = json!("stale");
    assert_eq!(
        request(&api, &a, "POST", "connection", stale).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        request(&api, &a, "POST", "connection", confirm).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(status(&api, &b).await, json!({"state":"disconnected"}));
    assert_eq!(
        request(&api, &b, "DELETE", "connection", Value::Null).await.unwrap().status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(status(&api, &a).await["name"], "Selected workspace");

    let servers = json!(policy.servers(&employee.user_id));
    let server = policy.owned(&employee.user_id, servers[0]["id"].as_str().unwrap()).unwrap();
    let online = || async {
        timeout(WAIT, async {
            loop {
                if let Status::Connected(link) = &server.state.lock().status
                    && !link.closed.is_cancelled()
                {
                    return link.clone();
                }
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    };
    let first = online().await;
    state.close().await;
    timeout(WAIT, first.closed.cancelled()).await.unwrap();

    // Old read-only and terminal-only grants must never be promoted.
    let key = format!("gateway_connection:{}", alice.user_id);
    let saved = dep.db.get_setting_sync(&key).unwrap().unwrap();
    let mut binding: Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(binding["workspace"], true);
    binding.as_object_mut().unwrap().remove("workspace");
    binding["terminal"] = json!(true);
    dep.db.set_setting(key.clone(), binding.to_string()).await.unwrap();
    let legacy = workspace(dep.clone()).await;
    assert_eq!(status(&router(&legacy), &a).await, json!({"state":"disconnected"}));
    legacy.close().await;
    dep.db.set_setting(key, saved).await.unwrap();
    let restored = workspace(dep.clone()).await;
    let api = router(&restored);
    let link = online().await;
    assert_eq!(status(&api, &a).await["state"], "connected");
    assert_eq!(status(&api, &b).await, json!({"state":"disconnected"}));
    let read = |path: String| {
        let mut sender = link.sender.clone();
        let req = Request::get(format!("https://workstation{path}"))
            .header("x-outpost-login-id", &employee.login_id)
            .header("cookie", &b)
            .body(Body::empty())
            .unwrap();
        async move { sender.send_request(req).await }
    };
    let machines = read("/api/targets".into()).await.unwrap();
    let listed: Value =
        serde_json::from_slice(&to_bytes(Body::new(machines.into_body()), 4096).await.unwrap())
            .unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);
    assert_eq!(listed[0]["name"], "Alice machine");
    let other = dep.db.list_targets(bob.user_id.clone()).await.unwrap();
    let other_id = Uuid::parse_str(other[0].id()).unwrap();
    let denied = read(format!("/api/targets/{other_id}/sessions")).await.unwrap();
    assert_eq!(denied.status(), StatusCode::NOT_FOUND);
    let status = || read("/api/history/status".into());
    let response: Value = serde_json::from_slice(
        &to_bytes(Body::new(status().await.unwrap().into_body()), 65536).await.unwrap(),
    )
    .unwrap();
    assert_eq!(response["machines"].as_array().unwrap().len(), 1);
    assert_eq!(response["machines"][0]["name"], "Alice machine");
    dep.db.change_password(alice.user_id, "new".into(), "unused".into()).await.unwrap();
    assert!(!status().await.is_ok_and(|response| response.status().is_success()));
    timeout(WAIT, link.closed.cancelled()).await.unwrap();
    assert!(status().await.is_err());
    restored.close().await;
    stop.cancel();
}

#[tokio::test]
async fn admin_listener_requires_exact_ipv4_loopback_and_explicit_opt_in() {
    let tmp = super::audit::test_volume();
    let config = tmp.path().join("gateway.json");
    assert!(super::admin::bind(None, &config).await.unwrap().is_none());
    for address in
        ["0.0.0.0:0", "127.0.0.2:0", "[::1]:0", "[::]:0", "[::ffff:127.0.0.1]:0", "192.0.2.1:0"]
    {
        let err = super::admin::bind(Some(address.parse().unwrap()), &config).await.err().unwrap();
        assert!(err.to_string().contains("127.0.0.1"), "{address}: {err}");
    }
    let taken = TcpListener::bind("127.0.0.1:0").await.unwrap();
    assert!(super::admin::bind(Some(taken.local_addr().unwrap()), &config).await.is_err());
}

#[tokio::test]
async fn admin_console_is_separate_and_applies_saved_policy_only_at_restart() {
    use super::{Config, Gateway};
    let tmp = super::audit::test_volume();
    let dir = tmp.path();
    let data = dir.join("private");
    let config = dir.join("gateway.json");
    let http = reqwest::Client::builder().no_proxy().timeout(WAIT).build().unwrap();
    let dep = hosted(&data, "http://127.0.0.1").await;
    let (_, cookie) = login(&dep.db, "employee").await;
    let lab = lab(dir).await;
    let initial = json!({
        "tunnelListen":"127.0.0.1:0","adminListen":"127.0.0.1:0",
        "tls":lab.server, "minimumVersion":"none","audit":{"mode":"off"}
    });
    let mut file = tempfile::NamedTempFile::new_in(dir).unwrap();
    serde_json::to_writer(&mut file, &initial).unwrap();
    file.persist(&config).unwrap();
    let mut last_token = String::new();
    let database = data.join("audit.sqlite");
    for stage in 0..3 {
        let cfg = Config::read(&config).unwrap();
        let binding = super::admin::bind(cfg.admin_listen, &config).await.unwrap();
        let tcp = TcpListener::bind(cfg.tunnel_listen).await.unwrap();
        let gateway =
            Gateway::build(cfg, dep.clone(), TrustProxy::default(), None, tcp, binding).unwrap();
        let addr = gateway.admin.as_ref().unwrap().listener.local_addr().unwrap();
        assert_eq!(addr.ip(), std::net::Ipv4Addr::LOCALHOST);
        let base = format!("http://{addr}");
        let public = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let public_url = format!("http://{}", public.local_addr().unwrap());
        let stop = CancellationToken::new();
        let task = tokio::spawn(gateway.serve(public, stop.clone().cancelled_owned()));
        let path = fs::read_dir(&data)
            .unwrap()
            .map(|p| p.unwrap().path())
            .find(|p| p.extension().is_some_and(|e| e == "token"))
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        }
        let token = fs::read_to_string(&path).unwrap().trim().to_owned();
        assert_ne!(last_token, token);
        let settings = format!("{base}/api/settings");
        let journal = format!("{base}/api/audit");
        let get = |url: &str| http.get(url).bearer_auth(&token);
        let update = |body: &Value| {
            http.put(&settings).bearer_auth(&token).header("origin", &base).json(body)
        };
        for endpoint in ["/api/settings", "/api/audit", "/admin.js"] {
            let response = get(&format!("{public_url}{endpoint}"))
                .header("cookie", &cookie)
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
        for invalid in [
            http.get(&settings).header("cookie", &cookie),
            http.get(&journal).bearer_auth(&last_token),
            http.get(&journal).query(&[("token", &token)]),
        ] {
            assert_eq!(invalid.send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
        }
        for invalid in [
            get(&settings).header("host", "localhost"),
            get(&journal).header("origin", "https://other.example"),
            get(&settings).header("sec-fetch-site", "cross-site"),
            get(&journal).header("x-forwarded-for", "127.0.0.1"),
            http.put(&settings).bearer_auth(&token).json(&initial),
        ] {
            assert_eq!(invalid.send().await.unwrap().status(), StatusCode::FORBIDDEN);
        }
        let view = get(&settings).send().await.unwrap().error_for_status().unwrap();
        assert_eq!(view.headers()["cache-control"], "no-store");
        let view: Value = view.json().await.unwrap();
        assert_eq!(view["restartRequired"], false);
        assert_eq!(view["running"]["auditRequired"], stage == 1);
        assert!(!view.to_string().contains(dir.to_str().unwrap()));
        assert!(!view.to_string().contains(&token));
        if stage == 1 {
            let db = rusqlite::Connection::open(&database).unwrap();
            db.execute_batch("WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<51)
                INSERT INTO gateway_events (at_ms,id,account,login,workstation,revision,operation,bytes,status,results)
                SELECT n,n,'u','l','s','r','/api/targets',2,200,0 FROM ids;").unwrap();
        }
        let page: Value =
            get(&journal).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        for invalid in ["before=0", "phase=unknown", "outcome=unknown", "from=20&until=20"] {
            let response = get(&format!("{journal}?{invalid}")).send().await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        if stage > 0 {
            assert_eq!(page["events"].as_array().unwrap().len(), 50);
            assert_eq!(page["events"][0]["seq"], 51);
            assert_eq!(page["older"], true);
            let tail: Value =
                get(&journal).query(&[("before", 2)]).send().await.unwrap().json().await.unwrap();
            assert_eq!(tail["events"].as_array().unwrap().len(), 1);
            assert_eq!(tail["events"][0]["seq"], 1);
            assert_eq!(tail["older"], false);
            // The same filters work on the live journal and on the retained archive.
            let filtered: Value = get(&journal)
                .query(&[("from", "1"), ("until", "2"), ("q", "TARGETS 200"), ("phase", "response")])
                .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
            assert_eq!(filtered["events"], tail["events"]);
            assert_eq!(filtered["total"], 1);
            assert_eq!(page["starts"], json!([51, 1]));
        } else {
            assert_eq!(page["events"], json!([]));
        }
        let mut change = json!({"revision":view["revision"], "settings":{
            "auditRequired":stage!=1, "notice":"Operator review for 30 days.",
            "minimumVersion":"1.0.12","signupOpen":false
        }});
        let old = fs::read(&config).unwrap();
        if stage == 0 {
            let mut invalid = change.clone();
            invalid["settings"]["adminListen"] = json!("0.0.0.0:8080");
            assert!(update(&invalid).send().await.unwrap().status().is_client_error());
            for (key, bad) in [("minimumVersion", "invalid"), ("notice", " ")] {
                let mut invalid = change.clone();
                invalid["settings"][key] = json!(bad);
                assert_eq!(
                    update(&invalid).send().await.unwrap().status(),
                    StatusCode::BAD_REQUEST
                );
            }
            assert_eq!(fs::read(&config).unwrap(), old);
            assert!(!database.exists());
        }
        if stage == 2 {
            fs::rename(&database, dir.join("unmounted")).unwrap();
            assert_eq!(
                update(&change).send().await.unwrap().status(),
                StatusCode::SERVICE_UNAVAILABLE
            );
            assert_eq!(fs::read(&config).unwrap(), old);
            assert!(!database.exists());
        } else {
            let saved: Value = update(&change)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(saved["restartRequired"], true);
            assert_eq!(saved["running"], view["running"]);
            assert_eq!(saved["saved"], change["settings"]);
            change["settings"]["signupOpen"] = json!(true);
            assert_eq!(update(&change).send().await.unwrap().status(), StatusCode::CONFLICT);
            let disk: Value = serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
            for key in ["tls", "tunnelListen", "adminListen"] {
                assert_eq!(disk[key], initial[key]);
            }
            assert_eq!(disk["signupOpen"], false);
        }
        last_token = token;
        stop.cancel();
        task.await.unwrap().unwrap();
        assert!(!path.exists());
    }
}

// Use a real browser socket and a real pinned tunnel. Substitute just the PTY
// endpoint so we can separately stop each direction at the storage boundary.
#[tokio::test]
async fn terminal_is_recorded_before_delivery_in_both_directions() {
    use axum::extract::{WebSocketUpgrade, ws::Message as Remote};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let tmp = super::audit::test_volume();
    let dir = tmp.path();
    let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = http.local_addr().unwrap();
    let origin = format!("http://{addr}");
    let dep = hosted(&dir.join("data"), &origin).await;
    let (owner, cookie) = login(&dep.db, "review").await;
    let Lab { server, tcp, tls, destination } = lab(dir).await;
    let db = super::audit::provision(dir).unwrap();
    let cfg = super::Config {
        tunnel_listen: tcp.local_addr().unwrap(),
        admin_listen: None,
        tls: server,
        signup_open: false,
        next_pin: None,
        minimum_version: WORKSPACE_VERSION.into(),
        audit: super::AuditConfig::Required(JournalConfig {
            database: db.clone(),
            notice: "Test".into(),
        }),
    };
    let gateway = super::Gateway::build(cfg, dep, TrustProxy::default(), None, tcp, None).unwrap();
    let policy = gateway.tunnels.policy.clone();
    let stop = CancellationToken::new();
    let server = tokio::spawn(gateway.serve(http, stop.clone().cancelled_owned()));
    let token = policy.invite(owner.clone(), "review@example.org".into()).unwrap();
    let preview = destination.preview(&tls, &token).await.unwrap();
    let client = destination.register(&tls, &token, &preview, "Work".into()).await.unwrap();
    let binding = policy.owned(&owner.user_id, &client.id).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(2);
    let endpoint = any(move |socket: WebSocketUpgrade| async move {
        socket.on_upgrade(move |ws| async move {
            tx.send(ws).await.unwrap();
        })
    });
    let router = ready().route("/api/terminal", endpoint.clone()).route("/api/chat", endpoint);
    let _link = attach(&policy, &tls, &client, router).await;
    let revision = binding.revision.to_string();
    let request = |path: &str| {
        let url = format!(
            "ws://{addr}/api/{path}?token=private&protocol=1&_outpost={}.{}.{WORKSPACE_VERSION}",
            client.id, revision
        );
        let mut request = url.as_str().into_client_request().unwrap();
        request.headers_mut().insert("cookie", cookie.parse().unwrap());
        request
    };
    let open = |path: &str| {
        let mut req = request(path);
        req.headers_mut().insert("origin", origin.parse().unwrap());
        tokio_tungstenite::connect_async(req)
    };
    assert!(open("terminal").await.is_err());
    assert!(rx.try_recv().is_err());
    let ack = reqwest::Client::new()
        .post(format!("{origin}/api/gateway/servers/{}/acknowledge", client.id))
        .header("cookie", &cookie)
        .header("x-outpost-request", "1")
        .json(&json!({"revision":revision}))
        .send()
        .await
        .unwrap();
    assert_eq!(ack.status(), StatusCode::NO_CONTENT);
    assert!(tokio_tungstenite::connect_async(request("terminal")).await.is_err());
    let lock = rusqlite::Connection::open(&db).unwrap();
    let begin = || lock.execute_batch("BEGIN IMMEDIATE").unwrap();
    let release = || lock.execute_batch("COMMIT").unwrap();
    let stall = Duration::from_millis(120);
    let restore = [
        r#"{"type":"hello","resume":"private-resume","target":{"id":"machine","name":"Office"},"session":{"id":"session","name":"Build","tool":"codex"}}"#,
        r#"{"type":"restore","checkpoint":{"phase":"begin","version":1,"cols":80,"rows":24,"altScreen":false}}"#,
        r#"{"type":"restore","checkpoint":{"phase":"data","buffer":"normal","data":"hello"}}"#,
        r#"{"type":"restore","checkpoint":{"phase":"end","footer":""}}"#,
        r#"{"type":"ready"}"#,
        r#"{"type":"geometry","cols":90,"rows":25}"#,
        r#"{"type":"clear"}"#,
    ];
    for i in 0..2 {
        begin();
        let (mut viewer, _) = open("terminal").await.unwrap();
        assert!(timeout(stall, rx.recv()).await.is_err(), "dispatched before journal start");
        release();
        let mut remote = timeout(WAIT, rx.recv()).await.unwrap().unwrap();
        let events = super::read_audit(&db, None, 10).unwrap();
        let id = events.last().unwrap()["operationId"].as_str().unwrap().parse().unwrap();
        for text in restore {
            remote.send(Remote::Text(text.into())).await.unwrap();
            let frame = timeout(WAIT, viewer.next()).await.unwrap().unwrap().unwrap();
            assert_eq!(frame.to_text().unwrap(), text);
        }
        let nonce = Uuid::new_v4().to_string();
        let ping = serde_json::json!({"type":"ping","id":nonce});
        viewer.send(Message::Text(ping.to_string().into())).await.unwrap();
        let received = timeout(WAIT, remote.recv()).await.unwrap().unwrap().unwrap();
        assert_eq!(received.to_text().unwrap(), ping.to_string());
        begin();
        let output = Bytes::from_static(b"\x1b[31m\xf0\x9f");
        remote.send(Remote::Binary(output.clone())).await.unwrap();
        assert!(timeout(stall, viewer.next()).await.is_err(), "output before sync");
        release();
        assert_eq!(
            timeout(WAIT, viewer.next()).await.unwrap().unwrap().unwrap().into_data(),
            output
        );
        begin();
        let secret = Bytes::from_static(b"private-input");
        viewer.send(Message::Binary(secret.clone())).await.unwrap();
        assert!(timeout(stall, remote.recv()).await.is_err(), "input before sync");
        release();
        assert_eq!(
            timeout(WAIT, remote.recv()).await.unwrap().unwrap().unwrap().into_data(),
            secret
        );
        let page = super::audit::read_recording(&db, id, 0, false).unwrap().unwrap();
        let frames = page["frames"].as_array().unwrap();
        assert_eq!(page["targetId"], "machine");
        assert_eq!(page["sessionId"], "session");
        assert!(!page.to_string().contains("private-resume"));
        assert_eq!(frames.len(), 8);
        assert_eq!(frames[0]["data"]["checkpoint"]["cols"], 80);
        assert_eq!(
            frames[6]["data"],
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, output)
        );
        assert_eq!(frames[7]["bytes"], secret.len());
        assert!(frames[7]["data"].is_null());
        assert!(frames.windows(2).all(|w| w[0]["atUs"].as_u64() <= w[1]["atUs"].as_u64()));
        if i == 0 {
            viewer.close(None).await.unwrap();
            timeout(WAIT, async {
                while super::audit::read_recording(&db, id, 7, false).unwrap().unwrap()["reason"]
                    .is_null()
                {
                    sleep(Duration::from_millis(15)).await;
                }
            })
            .await
            .unwrap();
            let page = super::audit::read_recording(&db, id, 7, false).unwrap().unwrap();
            assert_eq!(page["frames"].as_array().unwrap().len(), 1);
            assert_eq!(page["reason"], "viewer disconnected");
        } else {
            // Chat shares the journal and the failure latch. Block its input
            // until the commit, then fail a terminal write while both are live.
            let (mut chat, _) = open("chat").await.unwrap();
            let mut broker = timeout(WAIT, rx.recv()).await.unwrap().unwrap();
            begin();
            chat.send(Message::Text("private chat".into())).await.unwrap();
            assert!(timeout(stall, broker.recv()).await.is_err());
            release();
            let msg = timeout(WAIT, broker.recv()).await.unwrap().unwrap().unwrap();
            assert_eq!(msg.to_text().unwrap(), "private chat");
            lock.execute_batch("CREATE TRIGGER fail_frame BEFORE INSERT ON gateway_frames BEGIN SELECT RAISE(ABORT, 'full'); END;").unwrap();
            remote.send(Remote::Binary(Bytes::from_static(b"must never arrive"))).await.unwrap();
            let blocked = timeout(WAIT, viewer.next()).await.unwrap().unwrap().unwrap();
            assert!(blocked.to_text().unwrap().contains("unavailable"));
            let error = timeout(WAIT, chat.next()).await.unwrap().unwrap().unwrap();
            let packet: outpost_protocol::chat::ChatServerMessage =
                serde_json::from_str(error.to_text().unwrap()).unwrap();
            assert!(matches!(packet, outpost_protocol::chat::ChatServerMessage::Closed { .. }));
            let close = timeout(WAIT, chat.next()).await.unwrap().unwrap().unwrap();
            assert!(matches!(close, Message::Close(Some(frame)) if u16::from(frame.code) == 1008));
            lock.execute_batch("DROP TRIGGER fail_frame").unwrap();
            let page = super::audit::read_recording(&db, id, 8, false).unwrap().unwrap();
            assert_eq!(page["frames"], json!([]));
            assert!(page["reason"].is_null());
            assert!(open("terminal").await.is_err());
        }
    }
    stop.cancel();
    server.await.unwrap().unwrap();
}
