//! The accounts against fake Outpost servers:
//! browser sign-in and trust, saved logins, opening sessions, Recent sessions,
//! preferences, and the session and proxy forms. Panes are a double that opens and
//! closes them as the real ones announce it.
use super::{
    api::{self, Call},
    auth::{challenge, random_uuid},
    *,
};
use crate::service::{ServiceEvent, context_of, report};
use std::{collections::VecDeque, path::Path, sync::atomic::{AtomicBool, Ordering}, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
};

/// A request as a fake server saw it.
#[derive(Clone, Debug)]
struct Seen {
    method: String,
    path: String,
    authorization: Option<String>,
    server: Option<String>,
    outpost: Option<String>,
    body: Value,
}

impl Seen {
    fn is(&self, method: &str, path: &str) -> bool {
        self.method == method && self.path == path
    }
}

enum Reply {
    Json(u16, Value),
    Empty(u16),
    Body(u16, Vec<u8>),
    /// Close the connection without answering.
    Close,
}

type Handler = Arc<dyn Fn(Seen) -> BoxFuture<Reply> + Send + Sync>;

/// A minimal HTTP/1.1 server on 127.0.0.1, one request per connection.
struct Server {
    origin: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Server {
    /// Serve the handler `build` makes for the server's origin.
    async fn start<H>(build: impl FnOnce(String) -> H) -> Self
    where
        H: Fn(Seen) -> BoxFuture<Reply> + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let handler: Handler = Arc::new(build(origin.clone()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, handler.clone(), log.clone()));
            }
        });
        Self { origin, seen }
    }

    /// Serve answers made at once from each request.
    async fn answering(answer: impl Fn(&str, &Seen) -> Reply + Send + Sync + 'static) -> Self {
        Self::start(move |origin| {
            move |seen: Seen| {
                let reply = answer(&origin, &seen);
                Box::pin(async move { reply }) as BoxFuture<Reply>
            }
        })
        .await
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

async fn serve(mut stream: TcpStream, handler: Handler, seen: Arc<Mutex<Vec<Seen>>>) {
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    let head = loop {
        if let Some(at) = data.windows(4).position(|window| window == b"\r\n\r\n") {
            break at;
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => data.extend_from_slice(&chunk[..read]),
        }
    };
    let text = String::from_utf8_lossy(&data[..head]).into_owned();
    let mut lines = text.split("\r\n");
    let mut start = lines.next().unwrap_or_default().split(' ');
    let (method, path) = (start.next().unwrap_or_default().to_owned(), start.next().unwrap_or_default().to_owned());
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let header = |name: &str| headers.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone());
    let length: usize = header("content-length").and_then(|value| value.parse().ok()).unwrap_or(0);
    let mut body = data[head + 4..].to_vec();
    while body.len() < length {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => body.extend_from_slice(&chunk[..read]),
        }
    }
    let request = Seen {
        method,
        path,
        authorization: header("authorization"),
        server: header("x-outpost-server"),
        outpost: header("x-outpost-request"),
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    };
    seen.lock().unwrap().push(request.clone());
    let (status, bytes) = match handler(request).await {
        Reply::Json(status, value) => (status, value.to_string().into_bytes()),
        Reply::Empty(status) => (status, Vec::new()),
        Reply::Body(status, bytes) => (status, bytes),
        Reply::Close => return,
    };
    let length = bytes.len();
    let head = format!(
        "HTTP/1.1 {status} Fixture\r\ncontent-type: application/json\r\ncontent-length: {length}\r\n\
         connection: close\r\n\r\n"
    );
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(&bytes).await;
    let _ = stream.shutdown().await;
}

/// Panes as the accounts see them: each attach opens a pane, or selects the one
/// already showing the session, and its terminal's hello is remembered.
struct FakePanes {
    outbox: Outbox,
    host: Weak<Accounts>,
    open: Mutex<Vec<(u64, SessionRef)>>,
    reconnected: Mutex<Vec<u64>>,
}

impl FakePanes {
    /// A pane showing `session`, opened without the accounts.
    fn insert(&self, session: SessionRef) -> u64 {
        let pane = self.outbox.next_id();
        self.open.lock().unwrap().push((pane, session));
        pane
    }
}

impl PaneSet for FakePanes {
    fn session(&self, pane: u64) -> Result<SessionRef, ServiceError> {
        let open = self.open.lock().unwrap();
        let found = open.iter().find(|(id, _)| *id == pane).map(|(_, session)| session.clone());
        found.ok_or_else(|| ServiceError::new("This pane is no longer open."))
    }
    fn reconnect(&self, pane: u64) {
        self.reconnected.lock().unwrap().push(pane);
    }
    fn set_scrollback(&self, _scrollback: Scrollback) {}
    fn remove_account(&self, keep: &(dyn Fn(&SessionRef) -> bool + Send + Sync)) {
        let mut open = self.open.lock().unwrap();
        for (pane, _) in open.iter().filter(|(_, session)| !keep(session)) {
            self.outbox.emit("paneRemoved", json!({ "pane": pane }));
        }
        open.retain(|(_, session)| keep(session));
    }
    fn is_open(&self, key: &str) -> bool {
        self.open.lock().unwrap().iter().any(|(_, session)| session.key() == key)
    }
    fn attach(
        &self,
        launch: DesktopLaunch,
        window: Option<u64>,
        slot: Option<u64>,
    ) -> Pin<Box<dyn Future<Output = Result<(), ServiceError>> + Send + '_>> {
        Box::pin(async move {
            let host = self.host.upgrade().expect("the accounts run");
            if self.outbox.closing() || !host.owns_session(&launch.session) {
                return Ok(());
            }
            let key = launch.session.key();
            let existing =
                self.open.lock().unwrap().iter().find(|(_, session)| session.key() == key).map(|(id, _)| *id);
            if let Some(pane) = existing {
                if let Some(slot) = slot {
                    self.outbox.emit("reopened", json!({ "window": window, "slot": slot }));
                }
                self.outbox.emit("select", json!({ "pane": pane }));
                return Ok(());
            }
            let pane = self.insert(launch.session.clone());
            let tool = host.known_tool(&key);
            let mut opened = json!({
                "pane": pane, "window": window, "title": launch.title, "server": launch.session.server,
                "tool": tool, "sessionKey": key,
            });
            if let Some(slot) = slot {
                opened["slot"] = json!(slot);
            }
            self.outbox.emit("opened", opened);
            host.remember_session(RecentEntry {
                id: key,
                session: launch.session,
                title: launch.title,
                machine: Some("Test machine".into()),
                tool: tool.unwrap_or_else(|| "codex".into()),
                last_connected_at: now_ms() as f64,
                last_activity_at: None,
            });
            Ok(())
        })
    }
}

/// The accounts with fake panes, driven as the service drives them.
struct Harness {
    accounts: Arc<Accounts>,
    panes: Arc<FakePanes>,
    outbox: Outbox,
    events: async_channel::Receiver<ServiceEvent>,
    pending: VecDeque<Value>,
    tasks: TaskTracker,
}

impl Harness {
    async fn start(dir: &Path) -> Self {
        Self::start_with_local_server(dir, false).await
    }

    async fn start_with_local_server(dir: &Path, local_server_starting: bool) -> Self {
        let (sender, events) = async_channel::unbounded();
        let outbox = Outbox::new(sender);
        let accounts = Accounts::start_with_local_server(outbox.clone(), dir.to_owned(), local_server_starting)
            .await
            .unwrap();
        let panes = Arc::new(FakePanes {
            outbox: outbox.clone(),
            host: Arc::downgrade(&accounts),
            open: Mutex::default(),
            reconnected: Mutex::default(),
        });
        accounts.set_panes(panes.clone());
        Self { accounts, panes, outbox, events, pending: VecDeque::new(), tasks: TaskTracker::new() }
    }

    /// Run a command as `Service::dispatch` does, reporting its failure.
    fn send(&self, command: Value) {
        let op = command["op"].as_str().unwrap().to_owned();
        let context = context_of(&command, &op);
        if op == "close" {
            self.accounts.forget_pane(command["pane"].as_u64().unwrap());
            return;
        }
        let (accounts, outbox) = (self.accounts.clone(), self.outbox.clone());
        self.tasks.spawn(async move {
            if let Err(error) = accounts.handle(command).await {
                report(&outbox, context, error);
            }
        });
    }

    async fn receive(&mut self) -> Value {
        let next = tokio::time::timeout(Duration::from_secs(10), self.events.recv());
        let pending = &self.pending;
        let event = next
            .await
            .unwrap_or_else(|_| panic!("no event within 10 s; seen {pending:#?}"))
            .expect("events flow");
        match event {
            ServiceEvent::Json(v) => v,
            other => panic!("unexpected non-JSON account event: {other:?}"),
        }
    }

    async fn next(&mut self) -> Value {
        match self.pending.pop_front() {
            Some(event) => event,
            None => self.receive().await,
        }
    }

    /// The first event `matches` accepts, keeping the others for later. An error it
    /// does not accept fails the test.
    async fn wait(&mut self, matches: impl Fn(&Value) -> bool) -> Value {
        if let Some(index) = self.pending.iter().position(&matches) {
            return self.pending.remove(index).unwrap();
        }
        loop {
            let event = self.receive().await;
            if matches(&event) {
                return event;
            }
            assert_ne!(event["event"], "error", "unexpected {event}");
            self.pending.push_back(event);
        }
    }

    /// Everything sent so far, without waiting.
    fn drain(&mut self) -> Vec<Value> {
        let mut all: Vec<Value> = self.pending.drain(..).collect();
        while let Ok(ServiceEvent::Json(event)) = self.events.try_recv() {
            all.push(event);
        }
        all
    }

    /// Wait until every command sent so far has finished.
    async fn settle(&self) {
        for _ in 0..500 {
            if self.tasks.is_empty() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("commands still running");
    }

    /// Quit as the service does: stop, then let started commands finish their writes.
    async fn quit(self) {
        self.outbox.close();
        self.accounts.shutdown().await;
        self.tasks.close();
        self.tasks.wait().await;
    }
}

fn token(c: char) -> String {
    format!("op_app_{}", c.to_string().repeat(43))
}

fn bearer(token: &str) -> Option<String> {
    Some(format!("Bearer {token}"))
}

fn login(account: &str) -> Value {
    json!({ "account": { "id": account, "name": "Test", "email": null }, "expiresAt": now_ms() + 600_000 })
}

fn launch(origin: &str, account: &str, target: &str, session: &str, title: &str, grant: &str) -> Value {
    json!({
        "server": origin, "accountId": account, "targetId": target, "sessionId": session,
        "loginId": format!("desktop:{}", random_uuid()), "token": grant, "title": title,
    })
}

fn listed(target: &str, session: &str, title: &str, tool: &str) -> Value {
    json!({ "targetId": target, "sessionId": session, "title": title, "detail": "fixture", "tool": tool })
}

/// Trust the servers and save a login on each: (origin, token, account).
fn seed(dir: &Path, logins: &[(&str, &str, &str)]) {
    let trust: Vec<&str> = logins.iter().map(|(origin, _, _)| *origin).collect();
    let saved: Vec<Value> = logins
        .iter()
        .map(|(origin, token, account)| {
            let mut entry = login(account);
            entry["origin"] = json!(origin);
            entry["token"] = json!(token);
            entry
        })
        .collect();
    std::fs::write(dir.join("server-trust.json"), json!(trust).to_string()).unwrap();
    std::fs::write(dir.join("server-logins.json"), json!(saved).to_string()).unwrap();
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn entry_link(origin: &str) -> String {
    format!("outpost://server?origin={}", api::encode(origin))
}

fn session_link(origin: &str, account: &str, target: &str, session: &str) -> String {
    format!("{}&account={account}&target={target}&session={session}", entry_link(origin))
}

fn count(value: &Value) -> usize {
    value.as_array().map_or(0, Vec::len)
}

fn titles(event: &Value) -> Vec<String> {
    let all = event["recent"].as_array().into_iter().chain(event["sessions"].as_array()).flatten();
    all.map(|item| item["title"].as_str().unwrap_or_default().to_owned()).collect()
}

/// The fixture server of a browser sign-in: who signs in, with which login.
struct Fixture {
    credential: String,
    account: String,
    title: String,
    state: String,
    challenge: String,
    asked: Vec<Option<String>>,
}

/// A server that approves browser sign-ins and lists one session, `machine/session`.
/// A revocation of the current login is held until the test releases it.
async fn sign_in_server(fixture: Arc<Mutex<Fixture>>, logouts: mpsc::UnboundedSender<oneshot::Sender<()>>) -> Server {
    Server::start(move |origin| {
        move |request: Seen| {
            let (fixture, logouts, origin) = (fixture.clone(), logouts.clone(), origin.clone());
            Box::pin(async move {
                let answer = {
                    let mut fixture = fixture.lock().unwrap();
                    let body = &request.body;
                    match request.path.as_str() {
                        "/api/desktop/authorizations" => {
                            fixture.asked.push(body["accountId"].as_str().map(str::to_owned));
                            fixture.state = body["state"].as_str().unwrap_or_default().into();
                            fixture.challenge = body["challenge"].as_str().unwrap_or_default().into();
                            Some(Reply::Json(200, json!({ "requestId": "r".repeat(43) })))
                        }
                        "/api/desktop/token" => Some(
                            if body["code"] != "c".repeat(43)
                                || challenge(body["verifier"].as_str().unwrap_or_default()) != fixture.challenge
                            {
                                Reply::Json(400, json!({ "message": "The code or verifier is wrong." }))
                            } else {
                                let mut credential = login(&fixture.account);
                                credential["token"] = json!(fixture.credential);
                                Reply::Json(200, credential)
                            },
                        ),
                        _ if request.authorization != bearer(&fixture.credential) => Some(Reply::Empty(401)),
                        "/api/desktop/logout" => None,
                        "/api/desktop/account" => Some(Reply::Json(200, login(&fixture.account))),
                        "/api/desktop/targets" => {
                            Some(Reply::Json(200, json!([{ "id": "machine", "name": "Test machine" }])))
                        }
                        "/api/desktop/targets/machine/sessions" => {
                            Some(Reply::Json(200, json!([listed("machine", "session", &fixture.title, "codex")])))
                        }
                        "/api/desktop/targets/machine/sessions/session/connect" => Some(Reply::Json(
                            200,
                            launch(&origin, &fixture.account, "machine", "session", &fixture.title, "fixture.grant"),
                        )),
                        _ => Some(Reply::Empty(404)),
                    }
                };
                match answer {
                    Some(reply) => reply,
                    None => {
                        let (release, released) = oneshot::channel();
                        let _ = logouts.send(release);
                        let _ = released.await;
                        Reply::Empty(204)
                    }
                }
            }) as BoxFuture<Reply>
        }
    })
    .await
}

/// Answer the trust prompt and the browser, as the person would.
async fn approve(h: &mut Harness, fixture: &Mutex<Fixture>, origin: &str, trust: bool) {
    if trust {
        let prompt = h.wait(|e| e["event"] == "trust").await;
        assert_eq!(prompt["origin"], origin);
        h.send(json!({ "op": "answer", "id": prompt["id"], "answer": true }));
    }
    let browser = h.wait(|e| e["event"] == "browser").await;
    assert_eq!(browser["url"], format!("{origin}/desktop/authorize?request={}", "r".repeat(43)));
    let state = fixture.lock().unwrap().state.clone();
    h.send(json!({ "op": "link", "value": format!("outpost://login/{state}/{}", "c".repeat(43)) }));
}

fn fixture() -> Arc<Mutex<Fixture>> {
    Arc::new(Mutex::new(Fixture {
        credential: token('a'),
        account: "account".into(),
        title: "Fixture".into(),
        state: String::new(),
        challenge: String::new(),
        asked: Vec::new(),
    }))
}

#[tokio::test]
async fn local_discovery_announces_outpost_only_while_it_is_running() {
    let running = Arc::new(AtomicBool::new(true));
    let server = Server::answering({
        let running = running.clone();
        move |_, request| {
            assert!(request.is("GET", "/api/auth/session"));
            assert_eq!(request.authorization, None);
            if running.load(Ordering::Relaxed) {
                Reply::Json(200, json!({"mode":"local","user":null}))
            } else {
                Reply::Json(200, json!({"status":"ok"}))
            }
        }
    }).await;
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path()).await;
    h.wait(|e| e["event"] == "accounts" && e["localServerRunning"] == false).await;
    let accounts = h.accounts.clone();
    let discovery = tokio::spawn(async move { accounts.watch_local_server(&server.origin).await });
    h.wait(|e| e["localServerRunning"] == true).await;

    running.store(false, Ordering::Relaxed);
    h.wait(|e| e["localServerRunning"] == false && e["event"] == "accounts").await;
    h.accounts.lifetime.cancel();
    discovery.await.unwrap();
}

#[tokio::test]
async fn local_server_state_command_toggles_starting_flag() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path()).await;
    h.wait(|e| e["event"] == "accounts" && e["localServerStarting"] == false).await;

    h.send(json!({ "op": "localServerState", "starting": true }));
    h.wait(|e| e["event"] == "accounts" && e["localServerStarting"] == true).await;

    h.send(json!({ "op": "localServerState", "starting": false }));
    h.wait(|e| e["event"] == "accounts" && e["localServerStarting"] == false).await;
    h.quit().await;
}

#[tokio::test]
async fn gateway_has_one_login_and_independent_sessions_even_when_ids_match() {
    let dir = tempfile::tempdir().unwrap();
    let created = random_uuid();
    let new_session = created.clone();
    let servers = ["Alpha", "Beta", "Offline"].map(|name| {
        json!({
            "id": random_uuid(),
            "name": name,
            "revision": random_uuid(),
            "online": name != "Offline",
            "acknowledged": true,
        })
    });
    let directory = Arc::new(Mutex::new(json!({ "servers": servers })));
    let active = directory.clone();
    let server = Server::answering(move |origin, req| {
        let mut identity = login("me");
        identity["gateway"] = active.lock().unwrap().clone();
        match req.path.as_str() {
            "/api/desktop/account" => Reply::Json(200, identity),
            "/api/desktop/targets" => Reply::Json(200, json!([{ "id": "m", "name": "box" }])),
            "/api/desktop/targets/m/sessions" => Reply::Json(200, json!([listed("m", "s", "work", "codex")])),
            "/api/desktop/targets/m/sessions/s/connect" => {
                Reply::Json(200, launch(origin, "me", "m", "s", "work", "fixture.grant"))
            }
            path if path == format!("/api/desktop/targets/m/sessions/{new_session}/connect") => {
                Reply::Json(200, launch(origin, "me", "m", &new_session, "new", "fixture.grant"))
            }
            "/api/desktop/logout" => Reply::Empty(204),
            _ => Reply::Empty(404),
        }
    })
    .await;
    seed(dir.path(), &[(&server.origin, &token('g'), "me")]);
    let file = dir.path().join("server-logins.json");
    let mut data = read(&file);
    data[0]["gateway"] = directory.lock().unwrap().clone();
    std::fs::write(&file, data.to_string()).unwrap();
    let mut h = Harness::start(dir.path()).await;
    h.accounts.refresh().await;
    let summaries = h.accounts.summaries(&h.accounts.state());
    assert_eq!(summaries.len(), 3);
    assert_eq!(summaries[0]["serverName"], "Alpha");
    assert_eq!(summaries[2]["status"], "offline");
    let seen = server.seen();
    assert_eq!(
        seen.iter()
            .filter(|r| r.path == "/api/desktop/account" && r.server.is_none())
            .count(),
        1
    );
    assert_eq!(
        seen.iter().filter(|r| r.path == "/api/desktop/targets").count(),
        2
    );
    assert!(
        seen.iter()
            .all(|r| r.path == "/api/desktop/account" || r.server.is_some())
    );
    let sessions: Vec<_> = h
        .accounts
        .state()
        .catalogue
        .iter()
        .map(|row| row.session.clone())
        .collect();
    assert_eq!(sessions.len(), 2);
    assert_ne!(sessions[0].key(), sessions[1].key());
    for session in &sessions {
        assert_eq!(h.accounts.launch(session, None).await.unwrap().session, *session);
        h.panes.insert(session.clone());
    }
    let alpha = directory.lock().unwrap()["servers"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    h.accounts.refresh().await;
    let beta = sessions
        .iter()
        .find(|session| !session.server.ends_with(alpha["id"].as_str().unwrap()))
        .unwrap();
    assert_eq!(h.panes.open.lock().unwrap().len(), 1);
    assert!(h.panes.is_open(&beta.key()));
    assert_eq!(read(&file)[0]["gateway"], *directory.lock().unwrap());
    // The CLI names the machine's direct origin. Its new session isn't listed yet.
    h.send(json!({
        "op": "openSession", "sessionId": created, "origin": "https://direct.example.org",
        "targetId": "m", "paneSession": beta.key(),
    }));
    let opened = h.wait(|e| e["event"] == "opened").await;
    assert_eq!(opened["server"], beta.server);
    assert_eq!(opened["sessionKey"], SessionRef { session_id: created, ..beta.clone() }.key());
    h.accounts.logout(&beta.server).await.unwrap();
    assert!(h.panes.open.lock().unwrap().is_empty());
    assert!(h.accounts.logins.list().is_empty());
    assert_eq!(read(&file), json!([]));
    h.quit().await;
}

#[tokio::test]
async fn starting_local_server_suppresses_connection_errors_during_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let remote = Server::answering(|_, req| match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/desktop/account") => Reply::Json(200, login("remote")),
        ("GET", "/api/desktop/targets") => Reply::Json(200, json!([{ "id": "t1", "name": "box" }])),
        ("GET", "/api/desktop/targets/t1/sessions") => Reply::Json(200, json!([listed("t1", "s1", "work", "codex")])),
        _ => Reply::Json(404, json!({ "error": "not found" })),
    })
    .await;
    seed(
        dir.path(),
        &[
            (super::LOCAL_SERVER_ORIGIN, &token('l'), "local"),
            (&remote.origin, &token('r'), "remote"),
        ],
    );
    let mut h = Harness::start_with_local_server(dir.path(), true).await;
    let initial = h.wait(|e| e["event"] == "accounts").await;
    assert_eq!(initial["localServerStarting"], true);

    h.accounts.refresh().await;
    let refreshed = h.wait(|e| e["event"] == "accounts" && count(&e["sessions"]) == 1).await;
    assert_eq!(refreshed["sessions"][0]["title"], "work");
    assert_eq!(refreshed["localServerStarting"], true);

    let mut errors: Vec<Value> = h.pending.drain(..).filter(|e| e["event"] == "error").collect();
    while let Ok(ServiceEvent::Json(event)) = h.events.try_recv() {
        if event["event"] == "error" {
            errors.push(event);
        }
    }
    assert!(errors.is_empty(), "expected no error events while local server is starting, got {errors:?}");
    h.quit().await;
}

#[tokio::test]
async fn a_bare_loopback_address_signs_in_over_http_when_https_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = fixture();
    let (logouts, _) = mpsc::unbounded_channel();
    let server = sign_in_server(fixture.clone(), logouts).await;
    let mut h = Harness::start(dir.path()).await;
    let address = server.origin.strip_prefix("http://").unwrap();

    h.send(json!({ "op": "login", "origin": address }));
    approve(&mut h, &fixture, &server.origin, true).await;
    let catalogue = h.wait(|e| e["event"] == "accounts" && count(&e["accounts"]) == 1).await;
    assert_eq!(catalogue["accounts"][0]["origin"], server.origin);
    let probe = &server.seen()[0];
    assert!(probe.is("HEAD", "/health"));
    assert_eq!(probe.authorization, None);
}

#[tokio::test]
async fn browser_sign_in_trust_renewal_account_change_and_sign_out() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = fixture();
    let (logouts_sent, mut logouts) = mpsc::unbounded_channel();
    let server = sign_in_server(fixture.clone(), logouts_sent).await;
    let origin = server.origin.clone();
    let mut h = Harness::start(dir.path()).await;
    h.accounts.clone().begin();

    h.send(json!({ "op": "link", "value": entry_link(&origin) }));
    approve(&mut h, &fixture, &origin, true).await;
    let catalogue = h.wait(|e| e["event"] == "accounts" && count(&e["sessions"]) > 0).await;
    assert_eq!(catalogue["accounts"][0]["status"], "connected");
    assert_eq!(catalogue["accounts"][0]["canCreate"], true);
    assert_eq!(catalogue["signIns"], json!([]));
    let key = catalogue["sessions"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(key, format!(r#"["{origin}","account","machine","session"]"#));
    assert_eq!(read(&dir.path().join("server-logins.json"))[0]["origin"], origin);
    assert_eq!(read(&dir.path().join("server-trust.json")), json!([origin]));

    h.send(json!({ "op": "choose", "value": key, "window": 1 }));
    let opened = h.wait(|e| e["event"] == "opened").await;
    assert_eq!(opened["tool"], "codex", "the catalogue names the coding tool before the terminal does");
    assert_eq!(opened["window"], 1);
    let pane = opened["pane"].as_u64().unwrap();

    // Reopen all tabs: a session a pane already shows keeps that pane, and a saved key
    // that names no session is refused, each answered with its slot.
    h.send(json!({ "op": "reopen", "session": key, "slot": 41, "window": 1 }));
    assert_eq!(h.wait(|e| e["event"] == "reopened").await["slot"], 41);
    h.send(json!({ "op": "reopen", "session": r#"["not a server","a","b","c"]"#, "slot": 42, "window": 1 }));
    let refused = h.wait(|e| e["event"] == "error" && e["slot"] == 42).await;
    assert_eq!(refused["op"], "reopen");
    assert!(refused["message"].as_str().unwrap().contains("names no session"));
    assert_eq!(refused.get("title"), None, "Desktop reports failed reopens together");

    // A session link with the current login opens it in its pane.
    let link = session_link(&origin, "account", "machine", "session");
    h.send(json!({ "op": "link", "value": link }));
    assert_eq!(h.wait(|e| e["event"] == "select").await["pane"], pane);

    // The server no longer takes the login: the link signs in again, for its account.
    fixture.lock().unwrap().credential = token('b');
    h.send(json!({ "op": "link", "value": link }));
    approve(&mut h, &fixture, &origin, false).await;
    assert_eq!(h.wait(|e| e["event"] == "select").await["pane"], pane, "renewing the same account keeps its pane");
    assert_eq!(fixture.lock().unwrap().asked, [None, Some("account".to_owned())]);
    assert_eq!(read(&dir.path().join("server-logins.json"))[0]["token"], token('b'));
    h.settle().await;

    // Another account signs in on the server: the first account's pane closes before
    // the new account is shown, and its sessions are gone.
    {
        let mut fixture = fixture.lock().unwrap();
        fixture.account = "second".into();
        fixture.title = "Second workspace".into();
        fixture.credential = token('d');
    }
    h.send(json!({ "op": "link", "value": session_link(&origin, "second", "machine", "session") }));
    approve(&mut h, &fixture, &origin, false).await;
    let mut removed = Vec::new();
    let mut second_pane = None;
    loop {
        let event = h.next().await;
        assert_ne!(event["event"], "error", "unexpected {event}");
        match event["event"].as_str().unwrap() {
            "paneRemoved" => removed.push(event["pane"].as_u64().unwrap()),
            "opened" => second_pane = event["pane"].as_u64(),
            "accounts" if event["accounts"][0]["account"]["id"] == "second" => {
                assert!(removed.contains(&pane), "the previous pane closes before the new account shows");
                assert!(titles(&event).iter().all(|title| title != "Fixture"));
                if titles(&event).iter().any(|title| title == "Second workspace") && second_pane.is_some() {
                    break;
                }
            }
            _ => {}
        }
    }
    let key = format!(r#"["{origin}","second","machine","session"]"#);
    h.wait(|e| e["event"] == "accounts" && e["recent"][0]["id"] == key).await;
    let recent = read(&dir.path().join("recent-sessions.json"));
    let owners: Vec<&Value> = recent.as_array().unwrap().iter().map(|entry| &entry["accountId"]).collect();
    assert_eq!(owners, [&json!("second")]);

    // Signing out closes the account's panes and forgets it at once, before the
    // server has answered the revocation.
    h.send(json!({ "op": "logout", "origin": origin }));
    assert_eq!(h.wait(|e| e["event"] == "paneRemoved").await["pane"].as_u64(), second_pane);
    let empty = h.wait(|e| e["event"] == "accounts" && count(&e["accounts"]) == 0 && count(&e["sessions"]) == 0).await;
    assert_eq!(empty["recent"], json!([]));
    for file in ["server-logins.json", "server-trust.json", "recent-sessions.json"] {
        assert_eq!(read(&dir.path().join(file)), json!([]), "{file}");
    }
    let release = logouts.recv().await.expect("the login is revoked");
    let _ = release.send(());
    let revoked = server.seen().into_iter().filter(|seen| seen.is("POST", "/api/desktop/logout")).collect::<Vec<_>>();
    assert_eq!(revoked.last().unwrap().authorization, bearer(&token('d')));
    assert_eq!(revoked.len(), 3, "both replaced logins and the signed-out one");
    h.quit().await;
}

#[tokio::test]
async fn quitting_while_a_login_saves_finishes_it_and_queued_preference_writes() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = fixture();
    let (logouts_sent, _logouts) = mpsc::unbounded_channel();
    let server = sign_in_server(fixture.clone(), logouts_sent).await;
    let mut h = Harness::start(dir.path()).await;
    h.send(json!({ "op": "link", "value": entry_link(&server.origin) }));
    approve(&mut h, &fixture, &server.origin, true).await;
    h.wait(|e| e["event"] == "accounts" && e["signIns"][0]["phase"] == "saving").await;
    for font_size in [12, 14, 16, 18] {
        h.send(json!({
            "op": "prefs", "fontSize": font_size, "sound": false, "localShell": null,
            "scrollbackLines": 25000, "unlimitedScrollback": true, "imagePasteQuality": "bandwidth",
        }));
    }
    h.quit().await;
    assert_eq!(read(&dir.path().join("server-logins.json"))[0]["token"], token('a'));
    let prefs = read(&dir.path().join("preferences.json"));
    assert_eq!(prefs["fontSize"].as_f64(), Some(18.));
    assert_eq!(prefs["sound"], false);
    assert_eq!(prefs["imagePasteQuality"], "bandwidth");
    assert_eq!(prefs["scrollbackLines"], 25000);
    assert_eq!(prefs["unlimitedScrollback"], true);
    assert_eq!(prefs["localShell"], Value::Null);
}

#[tokio::test]
async fn cancelled_denied_and_untrusted_sign_ins_save_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = fixture();
    let (logouts_sent, _logouts) = mpsc::unbounded_channel();
    let server = sign_in_server(fixture.clone(), logouts_sent).await;
    let origin = server.origin.clone();
    let mut h = Harness::start(dir.path()).await;

    h.send(json!({ "op": "link", "value": entry_link(&origin) }));
    let prompt = h.wait(|e| e["event"] == "trust").await;
    h.send(json!({ "op": "answer", "id": prompt["id"], "answer": false }));
    h.settle().await;
    h.send(json!({ "op": "login", "origin": origin }));
    let again = h.wait(|e| e["event"] == "trust").await;
    assert_ne!(again["id"], prompt["id"], "a refused server is asked again");
    h.send(json!({ "op": "answer", "id": again["id"], "answer": true }));
    h.wait(|e| e["event"] == "browser").await;
    let state = fixture.lock().unwrap().state.clone();
    h.drain();
    h.send(json!({ "op": "cancel", "origin": format!("{origin}/") }));
    h.wait(|e| e["event"] == "accounts" && count(&e["signIns"]) == 0).await;
    h.send(json!({ "op": "link", "value": format!("outpost://login/{state}/{}", "c".repeat(43)) }));
    let stale = h.wait(|e| e["event"] == "error").await;
    assert_eq!(stale["message"], "This app sign-in is no longer pending. Connect the server again.");
    assert_eq!(stale["title"], "Could not open the link");

    h.send(json!({ "op": "login", "origin": origin }));
    let waiting = h.wait(|e| e["event"] == "accounts" && e["signIns"][0]["phase"] == "waiting").await;
    assert_eq!(waiting["signIns"][0]["origin"], origin);
    let state = fixture.lock().unwrap().state.clone();
    h.settle().await;
    h.drain();
    h.send(json!({ "op": "link", "value": format!("outpost://login/{state}/denied") }));
    h.wait(|e| e["event"] == "accounts" && count(&e["signIns"]) == 0).await;
    h.send(json!({ "op": "link", "value": "outpost://login/short/denied" }));
    assert_eq!(h.wait(|e| e["event"] == "error").await["message"], "Invalid Outpost sign-in callback.");
    h.send(json!({ "op": "link", "value": "outpost://server?origin=http%3A%2F%2Fremote.example" }));
    let insecure = h.wait(|e| e["event"] == "error").await;
    assert!(insecure["message"].as_str().unwrap().starts_with("Use an HTTPS server address"));
    assert!(!server.seen().iter().any(|seen| seen.path == "/api/desktop/token"));
    assert!(!dir.path().join("server-logins.json").exists());
    h.quit().await;
}

#[tokio::test]
async fn replaying_handled_sign_in_callback_is_a_no_op() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = fixture();
    let (logouts_sent, _logouts) = mpsc::unbounded_channel();
    let server = sign_in_server(fixture.clone(), logouts_sent).await;
    let origin = server.origin.clone();
    let mut h = Harness::start(dir.path()).await;

    // Complete a sign-in via the automatic redirect callback.
    h.send(json!({ "op": "login", "origin": origin }));
    let prompt = h.wait(|e| e["event"] == "trust").await;
    h.send(json!({ "op": "answer", "id": prompt["id"], "answer": true }));
    h.wait(|e| e["event"] == "browser").await;
    let state = fixture.lock().unwrap().state.clone();
    let code = "c".repeat(43);
    let callback = format!("outpost://login/{state}/{code}");
    h.send(json!({ "op": "link", "value": callback }));
    h.wait(|e| e["event"] == "accounts" && count(&e["accounts"]) == 1 && count(&e["signIns"]) == 0).await;
    h.drain();

    // Clicking "Return to Outpost Desktop" replays the exact callback without error or extra token calls.
    let token_calls_before = server.seen().iter().filter(|seen| seen.path == "/api/desktop/token").count();
    h.send(json!({ "op": "link", "value": callback }));
    h.settle().await;
    let events = h.drain();
    assert!(!events.iter().any(|e| e["event"] == "error"), "replaying a completed callback must not error: {events:?}");
    assert_eq!(server.seen().iter().filter(|seen| seen.path == "/api/desktop/token").count(), token_calls_before);

    // Replaying the same state with a different code is still rejected as stale.
    let tampered = format!("outpost://login/{state}/{}", "d".repeat(43));
    h.send(json!({ "op": "link", "value": tampered }));
    let stale = h.wait(|e| e["event"] == "error").await;
    assert_eq!(stale["message"], "This app sign-in is no longer pending. Connect the server again.");
    h.quit().await;
}

#[tokio::test]
async fn machine_requests_announce_account_changes_only_when_they_change() {
    let dir = tempfile::tempdir().unwrap();
    let mode = Arc::new(Mutex::new("ok"));
    let server = Server::answering({
        let mode = mode.clone();
        move |_, seen| match (*mode.lock().unwrap(), seen.path.as_str()) {
            ("ok", "/api/desktop/targets") => Reply::Json(200, json!([])),
            ("drop", _) => Reply::Close,
            ("refuse", _) => Reply::Empty(401),
            _ => Reply::Empty(404),
        }
    })
    .await;
    let origin = server.origin.clone();
    seed(dir.path(), &[(&origin, &token('a'), "account")]);
    let mut h = Harness::start(dir.path()).await;
    let first = h.drain().into_iter().find(|e| e["event"] == "accounts").unwrap();
    assert_eq!(first["accounts"][0]["canCreate"], true);
    assert_eq!(first["accounts"][0]["status"], "offline", "no server has answered yet");
    let accounts = h.accounts.clone();
    let list = || async {
        let token = CancellationToken::new();
        accounts.session_server(&origin, "account")?.targets(&token).await
    };
    let changes = |h: &mut Harness| -> Vec<(Value, Value)> {
        let events = h.drain().into_iter().filter(|e| e["event"] == "accounts");
        events.map(|e| (e["accounts"][0]["status"].clone(), e["accounts"][0]["error"].clone())).collect()
    };
    assert!(accounts.session_server(&origin, "previous").err().unwrap().message.starts_with("Sign in"));
    list().await.unwrap();
    list().await.unwrap();
    *mode.lock().unwrap() = "drop";
    assert_eq!(list().await.unwrap_err().message, "Could not contact this server.");
    assert_eq!(list().await.unwrap_err().status, None);
    *mode.lock().unwrap() = "ok";
    list().await.unwrap();
    assert_eq!(
        changes(&mut h),
        [
            (json!("connected"), Value::Null),
            (json!("offline"), json!("Could not contact this server.")),
            (json!("connected"), Value::Null),
        ]
    );
    *mode.lock().unwrap() = "refuse";
    assert_eq!(list().await.unwrap_err().status, Some(401));
    assert_eq!(changes(&mut h), [(json!("expired"), json!("Sign-in expired. Connect this server again."))]);
    h.accounts.snapshot();
    assert_eq!(h.drain()[0]["accounts"][0]["canCreate"], false);
    assert!(accounts.session_server(&origin, "account").err().unwrap().message.starts_with("Sign in"));
}

#[tokio::test]
async fn signing_out_clears_only_that_server_even_when_revocation_fails() {
    let dir = tempfile::tempdir().unwrap();
    let retired = Server::answering(|_, _| Reply::Close).await;
    let keep = "https://keep.example";
    seed(dir.path(), &[(&retired.origin, &token('a'), "account"), (keep, &token('b'), "account")]);
    let h = Harness::start(dir.path()).await;
    let (first, second) = tokio::join!(h.accounts.logout(&retired.origin), h.accounts.logout(&retired.origin));
    first.unwrap();
    second.unwrap();
    for _ in 0..100 {
        if !retired.seen().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let seen = retired.seen();
    assert_eq!(seen.len(), 1, "one revocation for both sign-outs");
    assert!(seen[0].is("POST", "/api/desktop/logout"));
    assert_eq!(seen[0].authorization, bearer(&token('a')));
    let origins: Vec<Value> = read(&dir.path().join("server-logins.json"))
        .as_array()
        .unwrap()
        .iter()
        .map(|login| login["origin"].clone())
        .collect();
    assert_eq!(origins, [json!(keep)]);
    assert_eq!(read(&dir.path().join("server-trust.json")), json!([keep]));
}

#[tokio::test]
async fn open_session_takes_the_outbound_fast_path_then_discovers_sessions_and_names_unknown_ones() {
    let dir = tempfile::tempdir().unwrap();
    let fast = "11111111-2222-4333-8444-555555555555";
    let ssh = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
    let sessions = Arc::new(Mutex::new(vec![listed("machine-1", fast, "Fast Session", "claude")]));
    let credential = token('b');
    let server = Server::answering({
        let (sessions, credential) = (sessions.clone(), credential.clone());
        move |origin, seen| {
            if seen.authorization != bearer(&credential) {
                return Reply::Empty(401);
            }
            let sessions = sessions.lock().unwrap();
            match seen.path.as_str() {
                "/api/desktop/account" => Reply::Json(200, login("account")),
                "/api/desktop/targets" => Reply::Json(200, json!([{ "id": "machine-1", "name": "Devbox" }])),
                "/api/desktop/targets/machine-1/sessions" => Reply::Json(200, json!(*sessions)),
                path => {
                    let id = path
                        .strip_prefix("/api/desktop/targets/machine-1/sessions/")
                        .and_then(|p| p.strip_suffix("/connect"));
                    match id.and_then(|id| sessions.iter().find(|s| s["sessionId"] == id)) {
                        Some(found) if seen.method == "POST" => Reply::Json(
                            200,
                            launch(
                                origin,
                                "account",
                                "machine-1",
                                id.unwrap(),
                                found["title"].as_str().unwrap(),
                                "fixture.grant",
                            ),
                        ),
                        _ => Reply::Empty(404),
                    }
                }
            }
        }
    })
    .await;
    let origin = server.origin.clone();
    seed(dir.path(), &[(&origin, &credential, "account")]);
    let mut h = Harness::start(dir.path()).await;
    h.wait(|e| e["event"] == "accounts").await;

    // A machine enrolled outbound names its server and machine: no catalogue needed.
    h.send(json!({
        "op": "openSession", "window": 1, "sessionId": fast, "origin": origin, "targetId": "machine-1",
        "name": "Fast Session",
    }));
    let opened = h.wait(|e| e["event"] == "opened" && e["title"] == "Fast Session").await;
    assert_eq!((opened["window"].clone(), opened["server"].clone()), (json!(1), json!(origin)));

    // A session created over SSH names neither: a refresh discovers it.
    sessions.lock().unwrap().push(listed("machine-1", ssh, "SSH Created", "codex"));
    h.send(json!({
        "op": "openSession", "window": 2, "sessionId": ssh, "hostname": "devbox", "name": "SSH Created", "origin": null,
    }));
    let opened = h.wait(|e| e["event"] == "opened" && e["title"] == "SSH Created").await;
    assert_eq!((opened["window"].clone(), opened["server"].clone()), (json!(2), json!(origin)));

    // An unknown session is named, and a server not signed in to is never asked.
    h.send(json!({
        "op": "openSession", "window": 1, "sessionId": "99999999-9999-4999-8999-999999999999",
        "origin": "https://untrusted.invalid", "targetId": "x", "name": "Unknown",
    }));
    let unknown = h.wait(|e| e["event"] == "error" && e["op"] == "openSession").await;
    assert_eq!(
        unknown["message"],
        r#"Could not find session "Unknown" (https://untrusted.invalid) in your signed-in Outpost servers."#
    );
    assert_eq!(unknown["title"], "Could not open the session");
    h.send(json!({ "op": "openSession", "window": 1, "sessionId": "not-a-uuid" }));
    assert_eq!(h.wait(|e| e["event"] == "error").await["message"], "Invalid open-session request.");

    // Recent sessions hold both, until forgotten.
    let remembered = h.wait(|e| e["event"] == "accounts" && count(&e["recent"]) == 2).await;
    assert_eq!(remembered["recent"][0]["machine"], "Test machine");
    assert!(remembered["recent"][0].get("accountId").is_none(), "the home view gets labels only");
    h.drain();
    h.send(json!({ "op": "forget" }));
    h.wait(|e| e["event"] == "accounts" && count(&e["recent"]) == 0).await;
    assert_eq!(read(&dir.path().join("recent-sessions.json")), json!([]));
    h.send(json!({ "op": "choose", "value": "[\"gone\"]", "window": 1 }));
    assert_eq!(h.wait(|e| e["event"] == "error").await["message"], "Session is no longer available");
    h.quit().await;
}

#[tokio::test]
async fn every_launch_asks_the_server_and_must_name_the_session_asked_for() {
    let dir = tempfile::tempdir().unwrap();
    let session_id = "22222222-3333-4444-8555-666666666666";
    let attempts = Arc::new(Mutex::new(0));
    let server = Server::answering({
        let attempts = attempts.clone();
        move |origin, seen| {
            let mut attempts = attempts.lock().unwrap();
            *attempts += 1;
            match *attempts {
                2 => Reply::Json(502, json!({ "message": "Server temporarily unavailable." })),
                4 => Reply::Json(200, launch(origin, "account", "machine-1", "other", "Other", "fresh.launch_4")),
                n if seen.path.ends_with("/connect") => Reply::Json(
                    200,
                    launch(origin, "account", "machine-1", session_id, "Fixture", &format!("fresh.launch_{n}")),
                ),
                _ => Reply::Empty(404),
            }
        }
    })
    .await;
    let origin = server.origin.clone();
    seed(dir.path(), &[(&origin, &token('e'), "account")]);
    // Recent sessions of accounts no longer signed in are dropped on start.
    let stranger = json!([{
        "server": "https://elsewhere.example", "accountId": "a", "targetId": "m", "sessionId": "s",
        "title": "Elsewhere", "tool": "codex", "lastConnectedAt": 1,
    }]);
    std::fs::write(dir.path().join("recent-sessions.json"), stranger.to_string()).unwrap();
    let h = Harness::start(dir.path()).await;
    assert_eq!(read(&dir.path().join("recent-sessions.json")), json!([]));
    let session = SessionRef {
        server: origin.clone(),
        account_id: "account".into(),
        target_id: "machine-1".into(),
        session_id: session_id.into(),
    };
    let host: &dyn PaneHost = h.accounts.as_ref();
    assert_eq!(host.launch(session.clone()).await.unwrap().token, "fresh.launch_1");
    let failed = host.launch(session.clone()).await.unwrap_err();
    assert_eq!((failed.message.as_str(), failed.status), ("Server temporarily unavailable.", Some(502)));
    assert_eq!(host.launch(session.clone()).await.unwrap().token, "fresh.launch_3");
    assert_eq!(
        host.launch(session.clone()).await.unwrap_err().message,
        "The server returned a different session. Connect again."
    );
    let stranger = SessionRef { account_id: "someone".into(), ..session.clone() };
    assert_eq!(
        host.launch(stranger.clone()).await.unwrap_err().message,
        "Sign in to the server account that owns this session."
    );
    assert!(host.owns_session(&session) && !host.owns_session(&stranger));
    assert_eq!(*attempts.lock().unwrap(), 4);
    let connects = server.seen();
    assert!(
        connects
            .iter()
            .all(|seen| seen.is("POST", &format!("/api/desktop/targets/machine-1/sessions/{session_id}/connect")))
    );
    assert!(connects.iter().all(|seen| seen.outpost.as_deref() == Some("1")));
}

#[tokio::test]
async fn preferences_are_saved_announced_and_checked() {
    let dir = tempfile::tempdir().unwrap();
    let mut h = Harness::start(dir.path()).await;
    let first = h.wait(|e| e["event"] == "prefs").await;
    assert_eq!(first["fontSize"].as_f64(), Some(13.5));
    assert_eq!(first["scrollbackLines"], 10000);
    assert!(count(&first["profiles"]) >= 1, "a local shell to choose");
    h.send(json!({
        "op": "prefs", "fontSize": 15, "sound": false, "scrollbackLines": 25000,
        "unlimitedScrollback": false, "localShell": "login", "window": 1,
    }));
    let saved = h.wait(|e| e["event"] == "prefs").await;
    assert_eq!((saved["fontSize"].as_f64(), saved["localShell"].clone()), (Some(15.), json!("login")));
    assert_eq!(h.accounts.scrollback(), Scrollback::Lines(25000));
    assert_eq!(read(&dir.path().join("preferences.json"))["scrollbackLines"], 25000);
    for (field, value) in [("fontSize", json!(999)), ("scrollbackLines", json!(1.5)), ("localShell", json!("../evil"))]
    {
        let mut command = json!({
            "op": "prefs", "fontSize": 15, "sound": false, "scrollbackLines": 25000,
            "unlimitedScrollback": true, "localShell": null,
        });
        command[field] = value;
        h.send(command);
        let refused = h.wait(|e| e["event"] == "error").await;
        assert_eq!(
            (refused["message"].as_str(), refused["title"].as_str()),
            (Some("Invalid terminal preferences."), Some("Could not save settings"))
        );
    }
    assert_eq!(read(&dir.path().join("preferences.json"))["unlimitedScrollback"], false);
    h.quit().await;
}

/// What the Edit session fixture server saw and answers.
#[derive(Default)]
struct Forms {
    patches: Vec<Value>,
    terminated: usize,
}

#[tokio::test]
async fn edit_session_validates_forms_locally_and_patches_session_update() {
    let dir = tempfile::tempdir().unwrap();
    let session_id = "33333333-4444-4555-8666-777777777777";
    let conv_c2 = "550e8400-e29b-41d4-a716-446655440002";
    let conv_c1 = "550e8400-e29b-41d4-a716-446655440001";
    let conv_x9 = "550e8400-e29b-41d4-a716-446655440009";
    let draft = json!({
        "instructions": "", "model": "opus", "contextWindow": "", "reasoningEffort": "", "mode": "", "servers": "", "args": "",
        "env": [{ "name": "MODE", "value": "fast" }], "proxy": "", "provider": "",
    });
    let form = json!({
        "name": "Billing", "tool": "claude", "rootDir": "/work/billing", "conversation": conv_c2, "delivery": "auto",
        "draft": draft,
    });
    let full_session = json!({
        "id": session_id,
        "name": "Billing",
        "tool": "claude",
        "rootDir": "/work/billing",
        "createdAt": "2026-12-01T00:00:00Z",
        "lastConnectedAt": null,
        "storage": {},
        "delivery": "auto",
        "config": {
            "revision": 3,
            "instructions": null,
            "model": "opus",
            "mode": null,
            "mcpServers": {},
            "args": "",
            "env": { "MODE": "fast" },
            "proxy": null,
            "provider": null
        },
        "conversation": conv_c2,
        "conversations": [],
        "status": "attached",
        "driver": "terminal",
        "runningRevision": 3,
        "activity": {
            "state": "idle",
            "blockedKind": null,
            "progress": null,
            "updatedAt": null,
            "completionId": null,
            "detail": null,
            "observation": "current",
            "observedAt": null
        }
    });
    let forms = Arc::new(Mutex::new(Forms::default()));
    let credential = token('c');
    let server = Server::answering({
        let (forms, credential, full_session) = (forms.clone(), credential.clone(), full_session.clone());
        move |origin, seen| {
            if seen.authorization != bearer(&credential) {
                return Reply::Empty(401);
            }
            let mut forms = forms.lock().unwrap();
            let session = format!("/api/desktop/targets/machine-1/sessions/{session_id}");
            match (seen.method.as_str(), seen.path.as_str()) {
                (_, "/api/desktop/account") => Reply::Json(200, login("account")),
                (_, "/api/desktop/targets") => Reply::Json(200, json!([{ "id": "machine-1", "name": "Devbox" }])),
                (_, "/api/desktop/targets/machine-1/sessions") => Reply::Json(
                    200,
                    json!([
                        listed("machine-1", session_id, "Billing · Devbox", "claude"),
                        listed("machine-1", "other", "Other · Devbox", "codex"),
                    ]),
                ),
                ("POST", path) if path == format!("{session}/connect") => {
                    Reply::Json(200, launch(origin, "account", "machine-1", session_id, "Billing", "fixture.grant"))
                }
                ("GET", path) if path == session => Reply::Json(
                    200,
                    json!({
                        "session": full_session,
                        "conversations": { "claude": conv_c2, "codex": conv_x9 },
                        "remembered": { "claude": [conv_c2, conv_c1], "codex": [conv_x9] },
                    }),
                ),
                ("PATCH", path) if path == session => {
                    forms.patches.push(seen.body.clone());
                    Reply::Json(
                        200,
                        json!({
                            "name": "Billing", "tool": "claude", "toolLabel": "Claude Code", "rootDir": "/work/billing",
                            "restart": true, "command": "claude --model sonnet", "working": true,
                        }),
                    )
                }
                ("POST", path) if path == format!("{session}/terminate") => {
                    forms.terminated += 1;
                    Reply::Empty(204)
                }
                _ => Reply::Empty(404),
            }
        }
    })
    .await;
    let origin = server.origin.clone();
    seed(dir.path(), &[(&origin, &credential, "account")]);
    let mut h = Harness::start(dir.path()).await;
    h.accounts.clone().begin();
    h.wait(|e| e["event"] == "accounts" && count(&e["sessions"]) == 2).await;
    h.send(
        json!({ "op": "openSession", "window": 1, "sessionId": session_id, "origin": origin, "targetId": "machine-1" }),
    );
    let pane = h.wait(|e| e["event"] == "opened").await["pane"].as_u64().unwrap();

    h.send(json!({ "op": "saveSession", "pane": pane, "form": form }));
    let unloaded = h.wait(|e| e["event"] == "error").await;
    assert_eq!(
        (unloaded["message"].as_str(), unloaded["title"].as_str()),
        (Some("Open Edit session again to save it."), Some("Could not save the session"))
    );

    h.send(json!({ "op": "editSession", "pane": pane }));
    let settings = h.wait(|e| e["event"] == "sessionSettings").await;
    assert_eq!(settings["pane"], pane);
    assert_eq!(
        (settings["origin"].clone(), settings["accountId"].clone(), settings["target"].clone()),
        (json!(origin), json!("account"), json!("machine-1"))
    );
    assert_eq!((settings["name"].clone(), settings["conversation"].clone()), (json!("Billing"), json!(conv_c2)));
    assert_eq!(settings["draft"], draft);
    assert_eq!(settings["conversations"], json!({ "claude": conv_c2, "codex": conv_x9 }));
    assert_eq!(settings["remembered"], json!({ "claude": [conv_c2, conv_c1], "codex": [conv_x9] }));
    assert_eq!(settings["taken"], json!(["Billing", "Other"]), "names taken on the machine, for a fork");
    assert_eq!(settings["machine"], "Devbox");

    // Start command preview runs locally via outpost-protocol (zero HTTP calls).
    let start = json!({ "instructions": "", "model": "opus", "args": "--verbose" });
    h.send(json!({ "op": "startCommand", "pane": pane, "seq": 6, "tool": "vim", "conversation": "", "draft": start }));
    h.send(json!({
        "op": "startCommand", "pane": pane, "seq": 7, "tool": "claude", "conversation": format!(" {conv_c2} "), "draft": start,
    }));
    let started = h.wait(|e| e["event"] == "startCommand").await;
    assert_eq!(
        (started["seq"].clone(), started["command"].clone()),
        (json!(7), json!(format!("claude --model opus --resume {conv_c2} --verbose")))
    );

    // Edit source formats and validates locally via outpost-protocol (zero HTTP calls).
    let typed = json!({
        "name": " Billing ", "tool": "claude", "rootDir": "/work/billing", "conversation": "", "delivery": "manual",
        "draft": draft,
    });
    h.send(json!({ "op": "sessionSource", "pane": pane, "form": typed }));
    let src_text = h.wait(|e| e["event"] == "sessionSource").await["source"].as_str().unwrap().to_owned();
    let parsed_src: Value = serde_json::from_str(&src_text).unwrap();
    assert_eq!(parsed_src["name"], "Billing");
    assert_eq!(parsed_src["delivery"], "manual");
    h.send(json!({ "op": "readSessionSource", "pane": pane, "source": src_text }));
    let read_back = h.wait(|e| e["event"] == "sessionSourceRead").await;
    assert_eq!(
        (read_back["pane"].clone(), read_back["delivery"].clone(), read_back["draft"]["model"].clone()),
        (json!(pane), json!("manual"), json!("opus"))
    );
    h.send(json!({ "op": "readSessionSource", "pane": pane, "source": "{ not json" }));
    let unread = h.wait(|e| e["event"] == "error").await;
    assert_eq!(
        (unread["op"].as_str(), unread["title"].as_str()),
        (Some("readSessionSource"), Some("Could not read the settings"))
    );
    assert!(unread["message"].as_str().unwrap().contains("not valid JSON"));

    // Invalid field is caught locally with field name; the loaded revision stays for a retry.
    let unnamed = json!({
        "name": "", "tool": "claude", "rootDir": "/work/billing", "conversation": "", "delivery": "auto",
        "draft": draft,
    });
    h.send(json!({ "op": "saveSession", "pane": pane, "form": unnamed }));
    let refused = h.wait(|e| e["event"] == "error").await;
    assert_eq!(refused["field"].as_str(), Some("name"));

    // Saving from valid source sends a minimal typed SessionUpdate; a running session is asked to restart.
    let mut updated_src = parsed_src.clone();
    updated_src["model"] = json!("sonnet");
    updated_src["delivery"] = json!("auto");
    updated_src["conversation"] = json!(conv_c2);
    h.send(json!({ "op": "saveSession", "pane": pane, "form": typed, "source": updated_src.to_string() }));
    let renamed = h.wait(|e| e["event"] == "session").await;
    assert_eq!(renamed, json!({ "event": "session", "pane": pane, "title": "Billing", "tool": "claude" }));
    let saved = h.wait(|e| e["event"] == "sessionSaved").await;
    assert_eq!(
        saved,
        json!({
            "event": "sessionSaved", "pane": pane, "restart": true, "name": "Billing", "tool": "Claude Code",
            "rootDir": "/work/billing", "command": "claude --model sonnet", "working": true,
        })
    );
    assert_eq!(
        forms.lock().unwrap().patches,
        [json!({ "revision": 3, "model": "sonnet" })]
    );
    h.send(json!({ "op": "saveSession", "pane": pane, "form": typed }));
    assert_eq!(h.wait(|e| e["event"] == "error").await["message"], "Open Edit session again to save it.");

    // A closed pane forgets its form.
    h.send(json!({ "op": "editSession", "pane": pane }));
    h.wait(|e| e["event"] == "sessionSettings").await;
    h.send(json!({ "op": "close", "pane": pane }));
    h.send(json!({ "op": "saveSession", "pane": pane, "form": typed }));
    assert_eq!(h.wait(|e| e["event"] == "error").await["message"], "Open Edit session again to save it.");

    h.send(json!({ "op": "restartSession", "pane": pane }));
    for _ in 0..100 {
        if !h.panes.reconnected.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(*h.panes.reconnected.lock().unwrap(), [pane]);
    assert_eq!(forms.lock().unwrap().terminated, 1);

    h.send(json!({ "op": "stopSession", "pane": pane }));
    for _ in 0..100 {
        if forms.lock().unwrap().terminated >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(forms.lock().unwrap().terminated, 2);
    assert_eq!(*h.panes.reconnected.lock().unwrap(), [pane], "stopSession must not reconnect");

    h.send(json!({ "op": "editSession", "pane": 999 }));
    assert_eq!(h.wait(|e| e["event"] == "error").await["message"], "This pane is no longer open.");
    h.quit().await;
}

#[tokio::test]
async fn creating_reuses_the_request_id_until_confirmed_and_forks_on_the_same_machine() {
    let dir = tempfile::tempdir().unwrap();
    let credential = token('f');
    let made_id = "11111111-2222-4333-8444-555555555555";
    let created = Arc::new(Mutex::new(0));
    let server = Server::answering({
        let (credential, created) = (credential.clone(), created.clone());
        move |origin, seen| {
            if seen.authorization != bearer(&credential) {
                return Reply::Empty(401);
            }
            let name = seen.body["input"]["name"].as_str().unwrap_or_default().to_owned();
            match (seen.method.as_str(), seen.path.as_str()) {
                ("POST", "/api/desktop/targets/machine-1/sessions") if name == "missing" => Reply::Json(
                    400,
                    json!({
                        "message": "That directory does not exist.", "field": "rootDir", "code": "directory-missing",
                    }),
                ),
                ("POST", "/api/desktop/targets/machine-1/sessions") => {
                    let mut created = created.lock().unwrap();
                    *created += 1;
                    match *created {
                        1 => Reply::Json(503, json!({ "message": "The machine is busy." })),
                        2 => Reply::Json(201, json!({ "sessionId": made_id, "targetId": "machine-1", "title": "Made" })),
                        _ => Reply::Json(201, listed("machine-1", made_id, &name, "codex")),
                    }
                }
                ("POST", path) if path == format!("/api/desktop/targets/machine-1/sessions/{made_id}/connect") => {
                    Reply::Json(200, launch(origin, "account", "machine-1", made_id, "Made", "fixture.grant"))
                }
                _ => Reply::Empty(404),
            }
        }
    })
    .await;
    let origin = server.origin.clone();
    seed(dir.path(), &[(&origin, &credential, "account")]);
    let mut h = Harness::start(dir.path()).await;
    let draft =
        json!({ "instructions": "", "model": "", "mode": "", "servers": "", "args": "", "env": [], "proxy": "", "provider": "" });
    let create = |name: &str, fork: Option<Value>| {
        let mut form =
            json!({ "name": name, "tool": "codex", "rootDir": "~/work", "draft": draft, "createDirectory": false });
        if let Some(fork) = fork {
            form["fork"] = fork;
        }
        let mut command = json!({ "op": "create", "window": 1, "origin": origin, "accountId": "account" });
        command["target"] = json!("machine-1");
        command["form"] = form;
        command
    };
    let requests = || -> Vec<Seen> {
        server.seen().into_iter().filter(|seen| seen.is("POST", "/api/desktop/targets/machine-1/sessions")).collect()
    };

    h.send(create("Billing", None));
    let unconfirmed = h.wait(|e| e["event"] == "error").await;
    assert_eq!(
        unconfirmed["message"],
        "Creation could not be confirmed. Try again with the same settings to recover the session."
    );
    assert_eq!(unconfirmed["title"], "Could not create the session");
    h.send(create("Billing", None));
    let unconfirmed = h.wait(|e| e["event"] == "error").await;
    assert!(
        unconfirmed["message"].as_str().unwrap().starts_with("Creation could not be confirmed"),
        "an invalid answer is not a confirmation"
    );
    h.send(create("Billing", None));
    let opened = h.wait(|e| e["event"] == "opened").await;
    assert_eq!(opened["window"], 1);
    h.send(create("Billing", None));
    h.wait(|e| e["event"] == "select").await;
    let ids: Vec<Value> = requests().iter().map(|seen| seen.body["requestId"].clone()).collect();
    assert_eq!(ids[0], ids[1]);
    assert_eq!(ids[1], ids[2], "retrying the same form recovers the same creation");
    assert_ne!(ids[2], ids[3], "a confirmed creation starts the next afresh");
    assert_eq!(
        requests()[0].body["input"],
        json!({ "name": "Billing", "tool": "codex", "rootDir": "~/work", "createDirectory": false })
    );

    h.send(create("missing", None));
    let missing = h.wait(|e| e["event"] == "error").await;
    assert_eq!((missing["field"].as_str(), missing["code"].as_str()), (Some("rootDir"), Some("directory-missing")));

    // A fork names the session its pane shows, on the same machine.
    let pane = opened["pane"].as_u64().unwrap();
    h.send(create("Fork", Some(json!({ "pane": pane, "branch": " feature " }))));
    h.wait(|e| e["event"] == "select").await;
    assert_eq!(requests().last().unwrap().body["input"]["fork"], json!({ "session": made_id, "branch": "feature" }));
    let elsewhere = h.panes.insert(SessionRef {
        server: origin.clone(),
        account_id: "account".into(),
        target_id: "machine-2".into(),
        session_id: "s".into(),
    });
    h.send(create("Fork", Some(json!({ "pane": elsewhere, "branch": "" }))));
    let refused = h.wait(|e| e["event"] == "error").await;
    assert_eq!(
        (refused["message"].as_str(), refused["title"].as_str()),
        (Some("A fork runs on the same machine as its session."), Some("Could not fork the session"))
    );
    let mut stranger = create("x", None);
    stranger["accountId"] = json!("other");
    h.send(stranger);
    assert_eq!(
        h.wait(|e| e["event"] == "error").await["message"],
        "Sign in to this server account again to manage its sessions."
    );
    h.quit().await;
}

#[tokio::test]
async fn lookups_answer_for_their_window_and_a_newer_one_cancels_the_older() {
    let dir = tempfile::tempdir().unwrap();
    let credential = token('g');
    let (held_sent, mut held) = mpsc::unbounded_channel::<oneshot::Sender<()>>();
    let calls = Arc::new(Mutex::new(0));
    let server = Server::start({
        let (credential, calls) = (credential.clone(), calls.clone());
        move |_| {
            move |seen: Seen| {
                let (credential, calls, held_sent) = (credential.clone(), calls.clone(), held_sent.clone());
                Box::pin(async move {
                    if seen.authorization != bearer(&credential) {
                        return Reply::Empty(401);
                    }
                    match seen.path.as_str() {
                        "/api/desktop/targets" => {
                            let first = {
                                let mut calls = calls.lock().unwrap();
                                *calls += 1;
                                *calls == 1
                            };
                            if first {
                                let (release, released) = oneshot::channel();
                                let _ = held_sent.send(release);
                                let _ = released.await;
                                return Reply::Json(200, json!([{ "id": "m1", "name": "First" }]));
                            }
                            Reply::Json(200, json!([{ "id": "m2", "name": "Second" }]))
                        }
                        "/api/desktop/targets/m2/session-options" => Reply::Json(
                            200,
                            json!({
                                "tools": ["codex"], "missing": ["Claude Code"],
                                "proxies": [{ "id": "a".repeat(32), "name": "N".repeat(100) }],
                            }),
                        ),
                        "/api/desktop/targets/bad/session-options" => {
                            Reply::Json(200, json!({ "tools": ["vim"], "missing": [], "proxies": [] }))
                        }
                        "/api/desktop/targets/m2/directories?path=~%2Fmy%20dir" => {
                            Reply::Json(200, json!({ "directories": ["~/my dir/a"], "truncated": true }))
                        }
                        "/api/desktop/targets/m2/directories?path=" => {
                            Reply::Json(500, json!({ "message": "The machine is offline." }))
                        }
                        _ => Reply::Empty(404),
                    }
                }) as BoxFuture<Reply>
            }
        }
    })
    .await;
    let origin = server.origin.clone();
    seed(dir.path(), &[(&origin, &credential, "account")]);
    let mut h = Harness::start(dir.path()).await;
    let scope = json!({ "window": 1, "origin": origin, "accountId": "account" });
    let command = |op: &str, fields: Value| {
        let mut command = scope.clone();
        command["op"] = json!(op);
        merge_into(&mut command, fields);
        command
    };

    h.send(command("targets", json!({})));
    let release = held.recv().await.unwrap();
    h.send(command("targets", json!({})));
    let targets = h.wait(|e| e["event"] == "targets").await;
    assert_eq!(targets["targets"], json!([{ "id": "m2", "name": "Second" }]));
    assert_eq!((targets["window"].clone(), targets["accountId"].clone()), (json!(1), json!("account")));
    let _ = release.send(());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        h.drain().iter().all(|e| e["event"] != "targets" && e["event"] != "error"),
        "a cancelled lookup says nothing"
    );

    h.send(command("options", json!({ "target": "m2" })));
    let options = h.wait(|e| e["event"] == "options").await;
    assert_eq!(options["tools"], json!(["codex"]));
    assert_eq!(options["missing"], json!(["Claude Code"]));
    assert_eq!(options["proxies"][0]["name"].as_str().unwrap().len(), 80);
    assert_eq!(options["target"], "m2");
    h.send(command("options", json!({ "target": "bad" })));
    let invalid = h.wait(|e| e["event"] == "error").await;
    assert_eq!(
        (invalid["message"].as_str(), invalid["title"].as_str()),
        (Some("Invalid session creation options."), Some("Could not check the machine"))
    );

    h.send(command("directories", json!({ "id": 5, "target": "m2", "path": "~/my dir" })));
    let found = h.wait(|e| e["event"] == "directories").await;
    assert_eq!(
        (found["id"].clone(), found["path"].clone(), found["truncated"].clone()),
        (json!(5), json!("~/my dir"), json!(true))
    );
    assert_eq!(found["directories"], json!(["~/my dir/a"]));
    h.send(command("directories", json!({ "id": 6, "target": "m2" })));
    let failed = h.wait(|e| e["event"] == "directories").await;
    assert_eq!((failed["error"].as_str(), failed.get("path")), (Some("The machine is offline."), None));

    h.send(json!({ "op": "targets", "window": 2, "origin": origin, "accountId": "someone" }));
    let signed_out = h.wait(|e| e["event"] == "error").await;
    assert_eq!(signed_out["title"], "Could not load machines");
    assert_eq!(signed_out["window"], 2);
    h.quit().await;
}

/// A new proxy's defaults, as the web words them.
fn defaults() -> Value {
    json!({ "noProxy": ["localhost", "127.0.0.1", "::1"], "ports": { "http": 3128, "socks5": 1080 } })
}

fn merge_into(target: &mut Value, fields: Value) {
    if let (Value::Object(target), Value::Object(fields)) = (target, fields) {
        target.extend(fields);
    }
}

#[tokio::test]
async fn manage_proxies_on_one_server_account() {
    let dir = tempfile::tempdir().unwrap();
    let credential = token('d');
    let office = "b".repeat(32);
    let proxies = Arc::new(Mutex::new(Vec::<Value>::new()));
    let server = Server::answering({
        let (credential, office, proxies) = (credential.clone(), office.clone(), proxies.clone());
        move |_, seen| {
            if seen.authorization != bearer(&credential) {
                return Reply::Empty(401);
            }
            let Some(rest) = seen.path.strip_prefix("/api/desktop/targets/machine-1/proxies") else {
                return Reply::Empty(404);
            };
            let mut proxies = proxies.lock().unwrap();
            let view = |form: &Value| {
                json!({
                    "id": office, "name": form["name"], "type": form["type"], "host": form["host"], "port": 8443,
                    "username": form["username"], "tls": form["tls"], "skipTlsVerify": form["skipTlsVerify"],
                    "noProxy": ["localhost"], "hasPassword": true,
                })
            };
            match (seen.method.as_str(), rest) {
                ("GET", "") => {
                    let listed: Vec<Value> = proxies
                        .iter()
                        .map(|proxy| {
                            let mut proxy = proxy.clone();
                            proxy["summary"] = json!(format!("https://{}:8443", proxy["host"].as_str().unwrap()));
                            proxy
                        })
                        .collect();
                    Reply::Json(200, json!({ "proxies": listed, "defaults": defaults() }))
                }
                ("POST", "") => {
                    proxies.push(view(&seen.body));
                    Reply::Json(201, proxies[0].clone())
                }
                ("PUT", id) if id == format!("/{office}") => {
                    proxies[0] = view(&seen.body);
                    Reply::Json(200, proxies[0].clone())
                }
                ("DELETE", _) => {
                    proxies.clear();
                    Reply::Empty(204)
                }
                ("POST", test) if test == format!("/{office}/test") => {
                    Reply::Json(200, json!({ "message": "Reached captive.apple.com through Office in 80 ms" }))
                }
                ("POST", _) => {
                    let message = "Could not reach captive.apple.com:443 through Home: connect ECONNREFUSED.";
                    Reply::Json(502, json!({ "message": message }))
                }
                _ => Reply::Empty(404),
            }
        }
    })
    .await;
    let origin = server.origin.clone();
    seed(dir.path(), &[(&origin, &credential, "account")]);
    let mut h = Harness::start(dir.path()).await;
    let scope = json!({ "window": 1, "origin": origin, "accountId": "account", "target": "machine-1" });
    let command = |op: &str, fields: Value| {
        let mut command = scope.clone();
        command["op"] = json!(op);
        merge_into(&mut command, fields);
        command
    };
    let event = |name: &str, fields: Value| {
        let mut event = scope.clone();
        event["event"] = json!(name);
        merge_into(&mut event, fields);
        event
    };

    h.send(command("proxies", json!({})));
    let empty = h.wait(|e| e["event"] == "proxies").await;
    assert_eq!(empty, event("proxies", json!({ "proxies": [], "defaults": defaults() })));

    let form = json!({
        "name": " Office ", "type": "http", "host": "proxy.example.com ", "port": "8443", "username": "me",
        "password": "secret", "clearPassword": false, "tls": true, "skipTlsVerify": true, "noProxy": "localhost",
    });
    h.send(command("saveProxy", json!({ "form": form })));
    assert_eq!(
        h.wait(|e| e["event"] == "proxySaved").await,
        event("proxySaved", json!({ "id": office, "added": true }))
    );
    let listed = h.wait(|e| e["event"] == "proxies").await;
    assert_eq!(listed["proxies"][0]["summary"], "https://proxy.example.com:8443");
    assert_eq!(listed["proxies"][0]["hasPassword"], true);
    let posted = server.seen().into_iter().find(|seen| seen.method == "POST").unwrap();
    assert_eq!(
        (posted.path.as_str(), &posted.body),
        (
            "/api/desktop/targets/machine-1/proxies",
            &json!({
                "name": "Office", "type": "http", "host": "proxy.example.com", "port": 8443,
                "username": "me", "password": "secret", "tls": true, "skipTlsVerify": true,
                "noProxy": ["localhost"]
            })
        )
    );

    h.send(command("saveProxy", json!({ "id": office, "form": form })));
    assert_eq!(h.wait(|e| e["event"] == "proxySaved").await["added"], false);
    h.wait(|e| e["event"] == "proxies").await;
    assert!(
        server.seen().iter().any(|seen| seen.is("PUT", &format!("/api/desktop/targets/machine-1/proxies/{office}")))
    );

    let mut portless = form.clone();
    portless["port"] = json!("");
    h.send(command("saveProxy", json!({ "form": portless })));
    let refused = h.wait(|e| e["event"] == "error").await;
    assert_eq!(
        (refused["title"].as_str(), refused["message"].as_str()),
        (Some("Could not add the proxy"), Some("Enter a port from 1 to 65535."))
    );
    h.send(command("saveProxy", json!({ "id": "NOT-AN-ID", "form": form })));
    let unnamed = h.wait(|e| e["event"] == "error").await;
    assert_eq!(
        (unnamed["title"].as_str(), unnamed["message"].as_str()),
        (Some("Could not save the proxy"), Some("Choose a proxy."))
    );

    h.send(command("testProxy", json!({ "id": office, "name": "Office" })));
    assert_eq!(
        h.wait(|e| e["event"] == "proxyTested").await,
        event("proxyTested", json!({ "id": office, "message": "Reached captive.apple.com through Office in 80 ms" }))
    );
    h.send(command("testProxy", json!({ "id": "c".repeat(32), "name": "Home" })));
    let failed = h.wait(|e| e["event"] == "error").await;
    assert_eq!(failed["title"], "Could not reach the network through the proxy");
    assert!(failed["message"].as_str().unwrap().contains("ECONNREFUSED"));

    h.send(command("removeProxy", json!({ "id": office })));
    assert_eq!(h.wait(|e| e["event"] == "proxies").await["proxies"], json!([]));
    assert!(
        server.seen().iter().any(|seen| seen.is("DELETE", &format!("/api/desktop/targets/machine-1/proxies/{office}")))
    );
    h.quit().await;
}

#[tokio::test]
async fn requests_are_marked_limited_and_read_strictly() {
    let server = Server::start(|_| {
        |seen: Seen| {
            Box::pin(async move {
                match seen.path.as_str() {
                    "/api/desktop/none" => Reply::Empty(204),
                    "/api/desktop/echo" => {
                        let (method, outpost, authorization) = (seen.method, seen.outpost, seen.authorization);
                        let echo = json!({ "method": method, "outpost": outpost, "authorization": authorization });
                        Reply::Json(200, json!({ "seen": echo, "body": seen.body }))
                    }
                    "/api/desktop/large" => Reply::Body(200, vec![b' '; 4 * 1024 * 1024 + 1]),
                    "/api/desktop/html" => Reply::Body(500, b"<html>".to_vec()),
                    "/api/desktop/moved" => Reply::Empty(302),
                    "/api/desktop/slow" => {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        Reply::Empty(204)
                    }
                    _ => Reply::Json(409, json!({ "message": "Taken.", "field": "name" })),
                }
            }) as BoxFuture<Reply>
        }
    })
    .await;
    let client = api::client().unwrap();
    let send = |call: Call| {
        let (client, origin) = (client.clone(), server.origin.clone());
        async move { api::send(&client, &origin, Some("secret"), &call).await }
    };
    assert_eq!(send(Call::get("/none")).await.unwrap(), None);
    let echo = send(Call::post("/echo").json(json!({ "a": 1 }))).await.unwrap().unwrap();
    assert_eq!(echo["seen"], json!({ "method": "POST", "outpost": "1", "authorization": "Bearer secret" }));
    assert_eq!(echo["body"], json!({ "a": 1 }));
    assert_eq!(send(Call::get("/large")).await.unwrap_err().message, "The server response is too large.");
    let html = send(Call::get("/html")).await.unwrap_err();
    assert_eq!(html.status, Some(500));
    assert!(html.message.starts_with("This server did not return a valid Outpost response."));
    let moved = send(Call::get("/moved")).await.unwrap_err();
    assert_eq!(moved.status, None, "a redirect is not followed");
    let slow = send(Call::get("/slow").timeout(Duration::from_millis(100))).await.unwrap_err();
    assert_eq!((slow.message.as_str(), slow.status), ("The server did not respond in time.", None));
    let taken = send(Call::get("/taken")).await.unwrap_err();
    assert_eq!(taken, ServiceError::new("Taken.").with_status(409).with_field("name"));
    let refused = api::send(&client, "http://127.0.0.1:1", None, &Call::get("/none")).await.unwrap_err();
    assert_eq!((refused.message.as_str(), refused.status), ("Could not connect to this server.", None));
}

#[tokio::test]
async fn surfaces_server_history_and_machine_software_health_and_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let credential = token('e');
    let emb_fixed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let installs_dismissed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let server = Server::answering({
        let (credential, emb_fixed, installs_dismissed) =
            (credential.clone(), emb_fixed.clone(), installs_dismissed.clone());
        move |_, seen| {
            if seen.authorization != bearer(&credential) {
                return Reply::Empty(401);
            }
            let fixed = emb_fixed.load(Ordering::SeqCst);
            let dismissed = installs_dismissed.load(Ordering::SeqCst);
            let history_json = || {
                if fixed {
                    json!({
                        "canConfigure": true,
                        "coverage": { "searchableChunks": 1000, "embeddedChunks": 1000, "pendingChunks": 0 },
                        "embeddingRunning": false,
                        "embeddingError": null,
                        "embeddingEtaSeconds": null,
                        "embedding": { "state": "ready", "config": { "source": "hf-mirror" } },
                        "machines": []
                    })
                } else {
                    json!({
                        "canConfigure": true,
                        "coverage": { "searchableChunks": 1000, "embeddedChunks": 0, "pendingChunks": 1000 },
                        "embeddingRunning": false,
                        "embeddingError": "Download config.json failed: error sending request",
                        "embeddingEtaSeconds": null,
                        "embedding": { "state": "error", "config": { "source": "auto" } },
                        "machines": []
                    })
                }
            };
            let installs_json = || {
                if dismissed {
                    json!([])
                } else {
                    json!([{
                        "id": "job-1",
                        "software": ["antigravity"],
                        "status": "failed",
                        "error": "installer exited with status 1"
                    }])
                }
            };
            match (seen.method.as_str(), seen.path.as_str()) {
                ("GET", "/api/desktop/account") => {
                    Reply::Json(200, json!({ "account": { "id": "account", "name": "Test" } }))
                }
                ("GET", "/api/desktop/targets") => {
                    Reply::Json(200, json!([{ "id": "m1", "name": "Main 114" }, { "id": "m2", "name": "jxf" }]))
                }
                ("GET", "/api/desktop/targets/m1/sessions") => Reply::Json(200, json!([])),
                ("GET", "/api/desktop/targets/m2/sessions") => Reply::Json(200, json!([])),
                ("GET", "/api/desktop/status") => Reply::Json(
                    200,
                    json!({
                        "history": history_json(),
                        "machines": [
                            {
                                "id": "m1",
                                "name": "Main 114",
                                "kind": "ssh",
                                "connected": true,
                                "software": null,
                                "softwareStale": true,
                                "installations": installs_json()
                            },
                            {
                                "id": "m2",
                                "name": "jxf",
                                "kind": "outbound",
                                "connected": false,
                                "software": null,
                                "softwareStale": false,
                                "installations": []
                            }
                        ]
                    }),
                ),
                ("GET", "/api/desktop/targets/m1/software") => Reply::Json(
                    200,
                    json!({
                        "software": {
                            "checkedAt": "2026-12-10T00:00:00Z",
                            "error": null,
                            "missingCore": ["Outpost machine service"],
                            "brokenTools": [],
                            "installedTools": 1,
                            "totalTools": 7
                        },
                        "installations": installs_json()
                    }),
                ),
                ("PUT", "/api/desktop/history/config") => {
                    assert_eq!(seen.body["source"], "hf-mirror");
                    emb_fixed.store(true, Ordering::SeqCst);
                    Reply::Json(
                        200,
                        json!({
                            "canConfigure": true,
                            "coverage": { "searchableChunks": 1000, "embeddedChunks": 1000, "pendingChunks": 0 },
                            "embeddingRunning": false,
                            "embeddingError": null,
                            "embeddingEtaSeconds": null,
                            "embedding": { "state": "ready", "config": { "source": "hf-mirror" } },
                            "machines": []
                        }),
                    )
                }
                ("DELETE", "/api/desktop/targets/m1/installations") => {
                    installs_dismissed.store(true, Ordering::SeqCst);
                    Reply::Empty(204)
                }
                _ => Reply::Empty(404),
            }
        }
    })
    .await;

    let origin = server.origin.clone();
    seed(dir.path(), &[(&origin, &credential, "account")]);
    let mut h = Harness::start(dir.path()).await;

    h.send(json!({ "op": "refresh" }));
    let snap = h
        .wait(|e| {
            e["event"] == "accounts"
                && e["health"]["notices"]
                    .as_array()
                    .is_some_and(|n| n.iter().any(|item| item["kind"] == "machine-software"))
        })
        .await;
    let kinds: Vec<&str> = snap["health"]["notices"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|n| n["kind"].as_str())
        .collect();
    assert!(kinds.contains(&"history-embedding"));
    assert!(kinds.contains(&"machine-offline"));
    assert!(kinds.contains(&"machine-install"));
    assert!(kinds.contains(&"machine-software"));
    assert_eq!(snap["health"]["attentionCount"], 4);

    // One-click mirror recovery clears the history-embedding error notice.
    h.drain();
    h.send(json!({ "op": "historyUseMirror", "origin": origin }));
    let after_mirror = h
        .wait(|e| {
            e["event"] == "accounts"
                && e["health"]["notices"]
                    .as_array()
                    .is_some_and(|n| !n.iter().any(|item| item["kind"] == "history-embedding"))
        })
        .await;
    assert_eq!(after_mirror["health"]["attentionCount"], 3);

    // Dismissing failed installations clears the machine-install notice.
    h.drain();
    h.send(json!({ "op": "dismissInstallations", "origin": origin, "target": "m1" }));
    let after_dismiss = h
        .wait(|e| {
            e["event"] == "accounts"
                && e["health"]["notices"]
                    .as_array()
                    .is_some_and(|n| !n.iter().any(|item| item["kind"] == "machine-install"))
        })
        .await;
    assert_eq!(after_dismiss["health"]["attentionCount"], 2);
    h.quit().await;
}

#[tokio::test]
async fn manage_session_todo_for_open_pane() {
    let dir = tempfile::tempdir().unwrap();
    let credential = token('t');
    let session_id = "11111111-1111-4111-8111-111111111111";
    let stored = Arc::new(Mutex::new(json!({ "scratchpad": "", "prompts": [] })));
    let server = Server::answering({
        let (credential, stored) = (credential.clone(), stored.clone());
        move |origin, seen| {
            if seen.authorization != bearer(&credential) {
                return Reply::Empty(401);
            }
            let todo_path = format!("/api/desktop/targets/machine-1/sessions/{session_id}/todo");
            let connect_path = format!("/api/desktop/targets/machine-1/sessions/{session_id}/connect");
            match (seen.method.as_str(), seen.path.as_str()) {
                ("GET", "/api/desktop/account") => Reply::Json(200, login("account")),
                ("GET", "/api/desktop/targets") => {
                    Reply::Json(200, json!([{ "id": "machine-1", "name": "Devbox" }]))
                }
                ("GET", "/api/desktop/targets/machine-1/sessions") => Reply::Json(
                    200,
                    json!([listed("machine-1", session_id, "Billing · Devbox", "claude")]),
                ),
                ("POST", p) if p == connect_path => {
                    Reply::Json(
                        200,
                        launch(origin, "account", "machine-1", session_id, "Billing · Devbox", "fixture.grant"),
                    )
                }
                ("GET", p) if p == todo_path => Reply::Json(200, stored.lock().unwrap().clone()),
                ("PUT", p) if p == todo_path => {
                    let mut next = seen.body.clone();
                    next["updatedAt"] = json!("2026-12-10T10:00:00Z");
                    *stored.lock().unwrap() = next.clone();
                    Reply::Json(200, next)
                }
                _ => Reply::Empty(404),
            }
        }
    })
    .await;
    let origin = server.origin.clone();
    seed(dir.path(), &[(&origin, &credential, "account")]);
    let mut h = Harness::start(dir.path()).await;
    h.accounts.clone().begin();
    h.wait(|e| e["event"] == "accounts" && count(&e["sessions"]) == 1).await;
    h.send(json!({
        "op": "openSession",
        "window": 1,
        "sessionId": session_id,
        "origin": origin,
        "targetId": "machine-1"
    }));
    let pane = h.wait(|e| e["event"] == "opened").await["pane"].as_u64().unwrap();

    h.send(json!({ "op": "sessionTodo", "pane": pane, "seq": 1 }));
    let initial = h.wait(|e| e["event"] == "sessionTodo").await;
    assert_eq!(initial["pane"], pane);
    assert_eq!(initial["seq"], 1);
    assert_eq!(initial["scratchpad"], "");
    assert_eq!(initial["prompts"], json!([]));

    h.send(json!({
        "op": "saveSessionTodo",
        "pane": pane,
        "seq": 2,
        "input": {
            "scratchpad": "Check webhook retries",
            "prompts": [
                { "id": "p-1", "text": "Run cargo test" },
                { "id": "p-2", "text": "Update README" }
            ]
        }
    }));
    let saved = h.wait(|e| e["event"] == "sessionTodoSaved").await;
    assert_eq!(saved["seq"], 2);
    assert_eq!(saved["scratchpad"], "Check webhook retries");
    assert_eq!(saved["prompts"].as_array().unwrap().len(), 2);

    h.send(json!({ "op": "sessionTodo", "pane": pane, "seq": 3 }));
    let reloaded = h.wait(|e| e["event"] == "sessionTodo" && e["seq"] == 3).await;
    assert_eq!(reloaded["scratchpad"], "Check webhook retries");
    assert_eq!(reloaded["prompts"][1]["text"], "Update README");

    // Unknown pane reports sessionTodoError without popping an app-level error dialog.
    h.send(json!({ "op": "sessionTodo", "pane": 999, "seq": 4 }));
    let err = h.wait(|e| e["event"] == "sessionTodoError").await;
    assert_eq!(err["kind"], "load");
    assert_eq!(err["seq"], 4);
    h.quit().await;
}

#[tokio::test]
async fn load_session_info_for_open_pane() {
    let dir = tempfile::tempdir().unwrap();
    let credential = token('t');
    let session_id = "22222222-2222-4222-8222-222222222222";
    let server = Server::answering({
        let credential = credential.clone();
        move |origin, seen| {
            if seen.authorization != bearer(&credential) {
                return Reply::Empty(401);
            }
            let session_path = format!("/api/desktop/targets/machine-1/sessions/{session_id}");
            let connect_path = format!("{session_path}/connect");
            let todo_path = format!("{session_path}/todo");
            match (seen.method.as_str(), seen.path.as_str()) {
                ("GET", "/api/desktop/account") => Reply::Json(200, login("account")),
                ("GET", "/api/desktop/targets") => {
                    Reply::Json(200, json!([{ "id": "machine-1", "name": "Devbox" }]))
                }
                ("GET", "/api/desktop/targets/machine-1/sessions") => Reply::Json(
                    200,
                    json!([listed("machine-1", session_id, "Billing · Devbox", "codex")]),
                ),
                ("POST", p) if p == connect_path => {
                    let mut granted = launch(
                        origin,
                        "account",
                        "machine-1",
                        session_id,
                        "Billing · Devbox",
                        "fixture.grant",
                    );
                    granted["pendingPrompts"] = json!(3);
                    Reply::Json(200, granted)
                }
                ("GET", p) if p == todo_path => Reply::Json(
                    200,
                    json!({
                        "scratchpad": "",
                        "prompts": [
                            { "id": "p-1", "text": "Run migrations" },
                            { "id": "p-2", "text": "Check metrics" }
                        ],
                        "updatedAt": "2026-12-10T11:31:00Z"
                    }),
                ),
                ("GET", p) if p == session_path => Reply::Json(
                    200,
                    json!({
                        "session": {
                            "id": session_id,
                            "name": "Billing",
                            "tool": "codex",
                            "rootDir": "/srv/billing",
                            "createdAt": "2026-12-01T10:00:00Z",
                            "lastConnectedAt": "2026-12-10T11:00:00Z",
                            "storage": { "CODEX_HOME": "/root/.codex" },
                            "delivery": "auto",
                            "config": {
                                "revision": 3,
                                "instructions": "Always run tests",
                                "model": "gpt-5.4",
                                "mode": "workspace-write",
                                "mcpServers": {},
                                "args": "--search",
                                "env": { "RUST_LOG": "info", "API_TOKEN": "secret-123" },
                                "proxy": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                                "provider": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                            },
                            "conversation": "thread-abc",
                            "conversations": [{
                                "id": "thread-abc",
                                "tool": "codex",
                                "startedAt": "2026-12-01T10:05:00Z",
                                "movedTo": null
                            }],
                            "status": "attached",
                            "driver": "terminal",
                            "runningRevision": 2,
                            "activity": {
                                "state": "idle",
                                "blockedKind": null,
                                "progress": null,
                                "updatedAt": "2026-12-10T11:30:00Z",
                                "completionId": null,
                                "detail": null,
                                "observation": "current",
                                "observedAt": null
                            },
                            // Simulate an older server that omits pendingPrompts on GET /sessions/{id}.
                            "pendingPrompts": 0
                        },
                        "conversations": { "codex": "thread-abc" },
                        "remembered": { "codex": ["thread-abc"] }
                    }),
                ),
                ("GET", "/api/desktop/targets/machine-1/providers") => Reply::Json(
                    200,
                    json!({
                        "providers": [{
                            "id": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                            "name": "Internal Gateway",
                            "api": "openai-responses",
                            "baseUrl": "https://gw.example.com/v1",
                            "model": "gpt-5.4",
                            "skipTlsVerify": false,
                            "hasApiKey": true,
                            "summary": "OpenAI Responses · https://gw.example.com/v1"
                        }]
                    }),
                ),
                ("GET", "/api/desktop/targets/machine-1/proxies") => Reply::Json(
                    200,
                    json!({
                        "proxies": [{
                            "id": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                            "name": "Corp Proxy",
                            "type": "http",
                            "host": "proxy.example.com",
                            "port": 8080,
                            "username": null,
                            "tls": false,
                            "skipTlsVerify": false,
                            "noProxy": [],
                            "hasPassword": false,
                            "summary": "http://proxy.example.com:8080"
                        }],
                        "defaults": { "noProxy": [], "ports": { "http": 8080, "socks5": 1080 } }
                    }),
                ),
                _ => Reply::Empty(404),
            }
        }
    })
    .await;
    let origin = server.origin.clone();
    seed(dir.path(), &[(&origin, &credential, "account")]);
    let mut h = Harness::start(dir.path()).await;
    h.accounts.clone().begin();
    h.wait(|e| e["event"] == "accounts" && count(&e["sessions"]) == 1).await;
    h.send(json!({
        "op": "openSession",
        "window": 1,
        "sessionId": session_id,
        "origin": origin,
        "targetId": "machine-1"
    }));
    // Launching a session with a newer pendingPrompts count refreshes the catalogue too.
    let updated_on_launch = h
        .wait(|e| {
            e["event"] == "accounts"
                && e["sessions"]
                    .as_array()
                    .is_some_and(|s| s.len() == 1 && s[0]["pendingPrompts"] == 3)
        })
        .await;
    assert_eq!(updated_on_launch["sessions"][0]["pendingPrompts"], 3);
    let pane = h.wait(|e| e["event"] == "opened").await["pane"].as_u64().unwrap();

    h.send(json!({ "op": "sessionInfo", "pane": pane, "seq": 1 }));
    let updated_on_info = h
        .wait(|e| {
            e["event"] == "accounts"
                && e["sessions"]
                    .as_array()
                    .is_some_and(|s| s.len() == 1 && s[0]["pendingPrompts"] == 2)
        })
        .await;
    assert_eq!(updated_on_info["sessions"][0]["pendingPrompts"], 2);
    let info = h.wait(|e| e["event"] == "sessionInfo").await;
    assert_eq!(info["pane"], pane);
    assert_eq!(info["seq"], 1);
    assert_eq!(info["machine"], "Devbox");
    assert_eq!(info["targetId"], "machine-1");
    assert_eq!(info["session"]["name"], "Billing");
    assert_eq!(info["session"]["rootDir"], "/srv/billing");
    assert_eq!(info["session"]["runningRevision"], 2);
    assert_eq!(info["session"]["config"]["revision"], 3);
    assert_eq!(info["session"]["pendingPrompts"], 2);
    assert_eq!(info["provider"]["name"], "Internal Gateway");
    assert_eq!(info["proxy"]["name"], "Corp Proxy");
    assert!(info["startCommand"].as_str().unwrap().contains("codex"));

    // Unknown pane reports sessionInfoError cleanly.
    h.send(json!({ "op": "sessionInfo", "pane": 999, "seq": 2 }));
    let err = h.wait(|e| e["event"] == "sessionInfoError").await;
    assert_eq!(err["seq"], 2);
    h.quit().await;
}
