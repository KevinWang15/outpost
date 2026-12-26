//! Panes against a fake Outpost server's terminal WebSocket (Protocol v2 + Checkpoint v1):
//! terminal restore, zero-copy binary input/output and resizes, focus and completion observation,
//! recovery after a dropped connection, opening a session again, previews and saves,
//! clipboard images, uploads, and reconnecting with a fresh launch.
use super::{
    Panes,
    StartPolicy::{AttachOnly, StartIfStopped},
};
use crate::{
    Outbox, ServiceError, ServiceEvent,
    types::{BoxFuture, DesktopLaunch, PaneHost, RecentEntry, Scrollback, SessionRef},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use outpost_protocol::terminal::{Checkpoint, TERMINAL_PROTOCOL_VERSION};
use outpost_vt::HeadlessTerm;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, sync::mpsc};
use tokio_tungstenite::tungstenite::{Message, handshake::server};

const WAIT: Duration = Duration::from_secs(10);

/// What the panes need from the accounts, for tests.
struct Host {
    windowed: bool,
    launches: Mutex<VecDeque<Result<DesktopLaunch, ServiceError>>>,
    remembered: Mutex<Vec<RecentEntry>>,
}

impl PaneHost for Host {
    fn windowed_history(&self) -> bool {
        self.windowed
    }

    fn owns_session(&self, _: &SessionRef) -> bool {
        true
    }
    fn launch(&self, _: SessionRef) -> BoxFuture<Result<DesktopLaunch, ServiceError>> {
        let next = self.launches.lock().unwrap().pop_front();
        Box::pin(async move { next.unwrap_or_else(|| Err(ServiceError::new("No launch."))) })
    }
    fn scrollback(&self) -> Scrollback {
        Scrollback::Lines(10_000)
    }
    fn known_tool(&self, _: &str) -> Option<String> {
        Some("codex".into())
    }
    fn remember_session(&self, entry: RecentEntry) {
        self.remembered.lock().unwrap().push(entry);
    }
    fn note_activity(&self, _: &str, _: f64) {}
}

/// How the fake server treats a connection.
#[derive(Clone, Default)]
struct Script {
    windowed: bool,
    reject_protocol: bool,
    drop_mid_restore: bool,
    drop_mid_send: bool,
    expire_first: bool,
    interrupt_first_read: bool,
    hold_image_writes: bool,
}

#[derive(Default)]
struct ServerState {
    headers: Vec<reqwest::header::HeaderMap>,
    policy_changed: bool,
    connections: Vec<(HashMap<String, String>, Option<String>)>,
    received: Vec<Value>,
    acknowledged: Vec<String>,
    reads: usize,
    grant: String,
    on_reconnect: Option<Value>,
    clients: Vec<mpsc::UnboundedSender<Control>>,
}

enum Control {
    Send(Value),
    Drop,
}

const FILE_ID: &str = "ffffffffffffffffffffffffffffffff";

fn sample() -> Vec<u8> {
    (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect()
}

fn file() -> Value {
    json!({"id": FILE_ID, "name": "sample.png", "size": sample().len(), "source": "published",
        "mediaType": "image/png", "createdAt": "2026-12-01T00:00:00.000Z"})
}

fn finished(id: &str) -> Value {
    json!({"type": "activity", "activity": {"state": "finished", "blockedKind": null, "progress": null,
        "completionId": id, "observation": "current", "detail": null, "observedAt": null, "updatedAt": null}})
}

fn checkpoint_v1() -> Vec<Checkpoint> {
    let mut term = HeadlessTerm::new(40, 10, Some(Scrollback::Lines(100)));
    term.process_framed(
        b"\x1b]8;id=1;https://example.com/normal\x07normal\x1b]8;;\x07\x1b[?1049halt screen",
    );
    term.capture_checkpoint(Some(Scrollback::Lines(100)))
}

async fn serve(listener: TcpListener, script: Script, state: Arc<Mutex<ServerState>>) {
    while let Ok((stream, _)) = listener.accept().await {
        let (script, state) = (script.clone(), state.clone());
        tokio::spawn(async move {
            let mut request = None;
            #[allow(clippy::result_large_err)]
            let callback =
                |r: &server::Request, response: server::Response| -> Result<_, server::ErrorResponse> {
                    let mut state = state.lock().unwrap();
                    if state.policy_changed {
                        return Err(tokio_tungstenite::tungstenite::http::Response::builder()
                            .status(412)
                            .body(None)
                            .unwrap());
                    }
                    state.headers.push(r.headers().clone());
                    request = Some((
                        r.uri().to_string(),
                        r.headers().get("origin").map(|o| o.to_str().unwrap().to_owned()),
                    ));
                    Ok(response)
                };
            let Ok(mut socket) = tokio_tungstenite::accept_hdr_async(stream, callback).await else {
                return;
            };
            let (uri, origin) = request.unwrap();
            let query: HashMap<String, String> =
                url::Url::parse(&format!("http://x{uri}")).unwrap().query_pairs().into_owned().collect();
            let outdated = script.reject_protocol;
            let (control, mut controls) = mpsc::unbounded_channel();
            let (count, reconnect) = {
                let mut state = state.lock().unwrap();
                state.connections.push((query, origin));
                state.clients.push(control);
                (state.connections.len(), state.on_reconnect.clone())
            };
            let send = |value: Value| Message::text(value.to_string());
            if outdated {
                let _ = socket.send(send(json!({"type": "closed", "reason": "outdated",
                    "message": "Outpost was updated. Reload this terminal to reconnect."}))).await;
                let _ = socket.close(None).await;
                return;
            }
            if script.expire_first && count == 1 {
                let closed = json!({"type": "closed", "reason": "expired",
                    "message": "This connection expired. Click Connect in Outpost to open a new terminal."});
                let _ = socket.send(send(closed)).await;
                let _ = socket.close(None).await;
                return;
            }
            let hello = json!({"type": "hello", "resume": "fixture.resume",
                "session": {"id": "session", "name": "Fixture", "tool": "codex"},
                "target": {"id": "machine", "name": "Test machine"}});
            let _ = socket.send(send(hello)).await;
            for part in checkpoint_v1() {
                if script.drop_mid_restore && count == 1 && matches!(part, Checkpoint::End { .. }) {
                    return;
                }
                let _ = socket.send(send(json!({"type": "restore", "checkpoint": part}))).await;
            }
            if count > 1
                && let Some(activity) = reconnect
            {
                let _ = socket.send(send(activity)).await;
            }
            let _ = socket.send(send(json!({"type": "ready"}))).await;
            loop {
                let message = tokio::select! {
                    control = controls.recv() => match control {
                        Some(Control::Send(value)) => { let _ = socket.send(send(value)).await; continue }
                        Some(Control::Drop) | None => return,
                    },
                    message = socket.next() => message,
                };
                let message = match message {
                    Some(Ok(Message::Binary(bytes))) => {
                        let _ = socket.send(Message::Binary(bytes)).await;
                        continue;
                    }
                    Some(Ok(Message::Text(text))) => serde_json::from_str::<Value>(&text).unwrap(),
                    Some(Ok(_)) => continue,
                    _ => return,
                };
                let reply = {
                    let mut state = state.lock().unwrap();
                    state.received.push(message.clone());
                    if script.drop_mid_send && message["type"] == "send" {
                        return;
                    }
                    let id = message["id"].clone();
                    let ok = |extra: Value| {
                        let mut reply = json!({"type": "result", "id": id, "ok": true});
                        reply.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
                        reply
                    };
                    match message["type"].as_str().unwrap() {
                        "activate" if message["token"] == state.grant => Some(ok(json!({}))),
                        "activate" => Some(json!({"type": "result", "id": id, "ok": false,
                            "message": "Could not accept this launch ticket. Use Connect in Outpost again."})),
                        "acknowledge" => {
                            state.acknowledged.push(message["completionId"].as_str().unwrap().into());
                            Some(ok(json!({})))
                        }
                        "file-read" => {
                            state.reads += 1;
                            if script.interrupt_first_read && state.reads == 1 {
                                Some(
                                    json!({"type": "result", "id": id, "ok": false, "message": "Download interrupted"}),
                                )
                            } else {
                                let offset = message["offset"].as_u64().unwrap() as usize;
                                let bytes = sample();
                                let chunk = &bytes[offset..(offset + 65536).min(bytes.len())];
                                Some(ok(json!({"chunk": STANDARD.encode(chunk)})))
                            }
                        }
                        "image-read" => {
                            let img = message["image"].as_str().unwrap_or("");
                            if img == "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" {
                                Some(json!({"type": "result", "id": id, "ok": false,
                                    "message": "Too many concurrent attachment requests."}))
                            } else if img == "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb" {
                                Some(json!({"type": "result", "id": id, "ok": false,
                                    "message": "This image is no longer available."}))
                            } else {
                                let bytes = b"\x89PNG\r\n\x1a\n";
                                Some(ok(json!({
                                    "chunk": STANDARD.encode(bytes),
                                    "size": bytes.len(),
                                    "mime": "image/png"
                                })))
                            }
                        }
                        "resize" => Some(
                            json!({"type": "geometry", "cols": message["cols"], "rows": message["rows"]}),
                        ),
                        "image-paste" => {
                            let delivery = if message["mode"] == "path" { "path" } else { "clipboard" };
                            Some(ok(json!({"delivery": delivery})))
                        }
                        "file-list" => Some(ok(json!({"files": [file()]}))),
                        "delivery-list" => Some(ok(json!({
                            "deliveries": [
                                {"key": "msg_1", "text": "First queued prompt", "forced": true},
                                {"key": "msg_2", "text": "Second queued prompt", "forced": false},
                            ]
                        }))),
                        "delivery-delete" => {
                            if message["key"] == "msg_gone" {
                                Some(json!({
                                    "type": "result",
                                    "id": id,
                                    "ok": false,
                                    "message": "This message already started or was removed."
                                }))
                            } else {
                                Some(ok(json!({})))
                            }
                        }
                        "file-commit" => {
                            let name = state
                                .received
                                .iter()
                                .rev()
                                .find(|m| m["type"] == "file-write" && m["transfer"] == message["transfer"])
                                .map(|m| m["name"].as_str().unwrap().to_owned())
                                .unwrap();
                            let mut stored = file();
                            stored["name"] = name.clone().into();
                            stored["source"] = "uploaded".into();
                            Some(ok(json!({"file": stored, "path": format!("/uploads/{name}")})))
                        }
                        "image-write" if script.hold_image_writes => None,
                        "image-write" | "file-write" | "file-remove" | "file-cancel" | "paste" | "send"
                        | "clear" | "ping" => Some(ok(json!({}))),
                        _ => None,
                    }
                };
                if let Some(reply) = reply {
                    let _ = socket.send(send(reply)).await;
                }
            }
        });
    }
}

struct Harness {
    panes: Arc<Panes>,
    host: Arc<Host>,
    events: async_channel::Receiver<ServiceEvent>,
    output: String,
    checkpoints: Vec<Checkpoint>,
    seen: Vec<ServiceEvent>,
    origin: String,
    server: Arc<Mutex<ServerState>>,
}

impl Harness {
    async fn new(script: Script) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server =
            Arc::new(Mutex::new(ServerState { grant: "fixture.grant".into(), ..Default::default() }));
        let windowed = script.windowed;
        tokio::spawn(serve(listener, script, server.clone()));
        let (sender, events) = async_channel::unbounded();
        let host = Arc::new(Host { windowed, launches: Mutex::default(), remembered: Mutex::default() });
        let panes = Panes::new(Outbox::new(sender), host.clone());
        Self {
            panes,
            host,
            events,
            output: String::new(),
            checkpoints: Vec::new(),
            seen: Vec::new(),
            origin,
            server,
        }
    }

    fn launch(&self, token: &str, login: &str) -> DesktopLaunch {
        DesktopLaunch {
            gateway: None,
            session: SessionRef {
                server: self.origin.clone(),
                account_id: "account".into(),
                target_id: "machine".into(),
                session_id: "session".into(),
            },
            login_id: format!("desktop:{login:-<36}"),
            token: token.into(),
            title: "Fixture".into(),
            pending_prompts: 0,
        }
    }

    fn server(&self) -> std::sync::MutexGuard<'_, ServerState> {
        self.server.lock().unwrap()
    }

    fn command(
        &self,
        pane: u64,
        op: &str,
        fields: Value,
    ) -> tokio::task::JoinHandle<Result<(), ServiceError>> {
        let mut command = json!({"op": op, "pane": pane});
        command.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
        tokio::spawn(self.panes.handle(command))
    }

    fn input(&self, pane: u64, bytes: impl Into<Bytes>) {
        tokio::spawn(self.panes.handle_input(pane, bytes.into()));
    }

    fn resize(&self, pane: u64, cols: u16, rows: u16) {
        tokio::spawn(self.panes.handle_resize(pane, cols, rows));
    }

    fn image(
        &self,
        pane: u64,
        data: impl Into<Bytes>,
        mime: &str,
        mode: &str,
    ) -> tokio::task::JoinHandle<Result<(), ServiceError>> {
        tokio::spawn(self.panes.handle_image(pane, data.into(), mime.into(), Some(mode.into())))
    }

    async fn next_event(&mut self, matches: impl Fn(&ServiceEvent) -> bool) -> ServiceEvent {
        loop {
            let event = tokio::time::timeout(WAIT, self.events.recv())
                .await
                .unwrap_or_else(|_| {
                    panic!("no such event; seen {:#?}", self.seen.iter().rev().take(8).collect::<Vec<_>>())
                })
                .unwrap();
            self.seen.push(event.clone());
            match &event {
                ServiceEvent::Barrier { pane, seq } => {
                    tokio::spawn(self.panes.handle_ack(*pane, *seq));
                }
                ServiceEvent::Output { data, .. } => {
                    self.output += &String::from_utf8_lossy(data);
                }
                ServiceEvent::Checkpoint { part, .. } => {
                    self.checkpoints.push(part.clone());
                }
                _ => {}
            }
            if matches(&event) {
                return event;
            }
            if let ServiceEvent::Json(v) = &event {
                assert_ne!(v["event"], "error", "{v}");
                assert_ne!(v["state"]["kind"], "closed", "{v}");
            }
        }
    }

    async fn event(&mut self, matches: impl Fn(&Value) -> bool) -> Value {
        let ev = self
            .next_event(|e| matches!(e, ServiceEvent::Json(v) if matches(v)))
            .await;
        match ev {
            ServiceEvent::Json(v) => v,
            _ => unreachable!(),
        }
    }

    async fn named(&mut self, name: &str) -> Value {
        self.event(|e| e["event"] == name).await
    }

    async fn connected(&mut self) -> Value {
        self.event(|e| e["event"] == "connection" && e["state"]["kind"] == "connected").await
    }

    async fn open(&mut self) -> u64 {
        self.panes.attach(self.launch("fixture.grant", "one"), StartIfStopped, Some(1), None).await.unwrap();
        let pane = self.named("opened").await["pane"].as_u64().unwrap();
        self.resize(pane, 137, 41);
        self.connected().await;
        pane
    }

    async fn sync(&mut self, pane: u64, marker: &str) {
        self.input(pane, marker.as_bytes().to_vec());
        while !self.output.contains(marker) {
            self.next_event(|e| matches!(e, ServiceEvent::Output { .. })).await;
        }
    }

    fn push(&self, message: Value) {
        for client in &self.server().clients {
            let _ = client.send(Control::Send(message.clone()));
        }
    }

    fn sent(&self, kind: &str) -> Vec<Value> {
        self.server().received.iter().filter(|m| m["type"] == kind).cloned().collect()
    }
}

#[tokio::test]
async fn windowed_viewer_can_replace_the_grid_without_a_second_handshake() {
    let mut h = Harness::new(Script { windowed: true, ..Default::default() }).await;
    let pane = h.open().await;
    assert_eq!(h.server().connections[0].0["windowed"], "1");
    h.command(pane, "history", json!({"lines": 2000})).await.unwrap().unwrap();
    h.sync(pane, "before-history").await;
    assert_eq!(h.sent("history"), [json!({"type":"history","lines":2000})]);
    for part in checkpoint_v1() {
        h.push(json!({"type":"restore","checkpoint":part}));
    }
    h.next_event(|e| matches!(e, ServiceEvent::Checkpoint { part: Checkpoint::End { .. }, .. })).await;
    h.sync(pane, "after-history").await;
    assert_eq!(h.server().connections.len(), 1);
}

#[tokio::test]
async fn gateway_terminal_keeps_the_route_on_resume_and_credentials_out_of_links() {
    use crate::{api::Credential, auth, workspace::Workspace};
    let mut h = Harness::new(Script::default()).await;
    let id = auth::random_uuid();
    let revision = auth::random_uuid();
    let token = format!("op_app_{}", auth::random_proof());
    let login: Credential = serde_json::from_value(json!({
        "token": token, "expiresAt": 4102444800000_i64, "account": {"id":"account", "name":"Test", "email": null},
        "gateway":{"servers":[{"id": id, "revision": revision, "name":"Box", "online":true, "acknowledged":true}]}
    })).unwrap();
    let ws = Workspace::all(&h.origin, Arc::new(login)).pop().unwrap();
    let direct = h.launch("fixture.grant", "one");
    let session = SessionRef {
        server: ws.key.clone(),
        ..direct.session.clone()
    };
    let reply = Some(json!(direct));
    assert!(ws.launch(&direct.session, reply.clone()).is_err());
    let launch = ws.launch(&session, reply).unwrap();
    assert!(!serde_json::to_string(&launch).unwrap().contains(&token));
    h.panes.attach(launch, AttachOnly, Some(1), None).await.unwrap();
    let opened = h.named("opened").await;
    assert_eq!(opened["sessionKey"], session.key());
    h.resize(opened["pane"].as_u64().unwrap(), 100, 30);
    h.connected().await;
    h.server().clients[0].send(Control::Drop).ok().unwrap();
    h.connected().await;
    {
        let mut server = h.server();
        assert_eq!(server.headers.len(), 2);
        for (headers, (query, origin)) in server.headers.iter().zip(&server.connections) {
            assert_eq!(origin.as_ref(), Some(&h.origin));
            assert_eq!(headers["authorization"], format!("Bearer {token}"));
            assert_eq!(headers["x-outpost-server"], id);
            assert_eq!(headers["x-outpost-revision"], revision);
            assert_eq!(headers["x-outpost-version"], outpost_protocol::WORKSPACE_VERSION);
            assert!(!query.values().any(|value| value.contains(&token)));
        }
        server.policy_changed = true;
        server.clients.last().unwrap().send(Control::Drop).ok().unwrap();
    }
    let closed = h
        .event(|e| e["event"] == "connection" && e["state"]["kind"] == "closed")
        .await;
    assert_eq!(closed["state"]["reason"], "unavailable");
    assert!(closed["state"]["message"].as_str().unwrap().contains("review"));
}

#[tokio::test]
async fn a_pane_restores_its_terminal_and_carries_input_and_resizes() {
    let mut h = Harness::new(Script::default()).await;
    h.panes.attach(h.launch("fixture.grant", "one"), StartIfStopped, Some(1), None).await.unwrap();
    let opened = h.named("opened").await;
    let pane = opened["pane"].as_u64().unwrap();
    assert_eq!(opened["title"], "Fixture");
    assert_eq!(opened["server"], h.origin);
    assert_eq!(opened["tool"], "codex");
    assert_eq!(opened["window"], 1);
    let key = r#"[""#.to_owned() + &h.origin + r#"","account","machine","session"]"#;
    assert_eq!(opened["sessionKey"], key);
    assert!(h.panes.is_open(&key));
    assert_eq!(h.panes.session(pane).unwrap().session_id, "session");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(h.server().connections.is_empty());
    h.resize(pane, 137, 41);
    let session = h.named("session").await;
    assert_eq!((session["title"].as_str(), session["tool"].as_str()), (Some("Fixture"), Some("codex")));
    h.connected().await;
    let checkpoint_text: String = h
        .checkpoints
        .iter()
        .filter_map(|p| match p {
            Checkpoint::Data { data, .. } => Some(data.as_str()),
            _ => None,
        })
        .collect();
    assert!(checkpoint_text.contains("https://example.com/normal"));
    assert!(checkpoint_text.contains("alt screen") && checkpoint_text.contains("\x1b[?1049h"));
    {
        let server = h.server();
        let (query, origin) = &server.connections[0];
        let field = |name: &str| query.get(name).map(String::as_str);
        assert_eq!(field("windowed"), None);
        assert_eq!((field("cols"), field("rows")), (Some("137"), Some("41")));
        assert_eq!(
            (field("token"), field("start"), field("scrollback")),
            (Some("fixture.grant"), Some("1"), Some("10000"))
        );
        assert_eq!(query["protocol"], TERMINAL_PROTOCOL_VERSION.to_string());
        assert_eq!(field("mode"), Some("control"));
        assert_eq!(origin.as_deref(), Some(h.origin.as_str()));
    }
    let remembered = h.host.remembered.lock().unwrap().clone();
    assert_eq!(remembered.len(), 1);
    assert_eq!((remembered[0].id.as_str(), remembered[0].title.as_str()), (key.as_str(), "Fixture"));
    assert_eq!(
        (remembered[0].machine.as_deref(), remembered[0].tool.as_str()),
        (Some("Test machine"), "codex")
    );

    h.sync(pane, "live input").await;
    h.resize(pane, 50, 12);
    let geom = h.next_event(|e| matches!(e, ServiceEvent::Geometry { .. })).await;
    assert!(matches!(geom, ServiceEvent::Geometry { cols: 50, rows: 12, .. }));
    h.panes.set_scrollback(Scrollback::Unlimited);
    h.sync(pane, "after scrollback").await;
    assert_eq!(h.sent("scrollback"), [json!({"type": "scrollback", "lines": "unlimited"})]);
    assert!(h.sent("ack").iter().all(|m| m["bytes"].as_u64().unwrap() > 0), "the restore is acknowledged");

    h.command(pane, "submit", json!({"text": "hello"})).await.unwrap().unwrap();
    assert_eq!(h.named("submitted").await["text"], "hello");
    assert_eq!(h.sent("send")[0]["data"], "hello\r");
    let text = "你好\r\n🦀";
    h.command(pane, "submit", json!({"text": text, "bracketed": true})).await.unwrap().unwrap();
    assert_eq!(h.named("submitted").await["text"], text);
    assert_eq!(h.sent("send")[1]["data"], "\x1b[200~你好\r🦀\x1b[201~\r");
    h.command(pane, "draft", json!({"active": true}));
    h.command(pane, "deliver", json!({}));
    h.sync(pane, "drafted").await;
    assert_eq!(h.sent("draft"), [json!({"type": "draft", "active": true})]);
    assert_eq!(h.sent("deliver-now").len(), 1);
}

#[tokio::test]
async fn focus_and_clicks_acknowledge_only_the_completion_the_person_saw() {
    let mut h = Harness::new(Script::default()).await;
    let pane = h.open().await;
    let (first, second, third) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
    h.push(finished(&first));
    let one = h.event(|e| e["event"] == "activity" && e["activity"]["completionId"] == first.as_str()).await;
    tokio::spawn(h.panes.handle_ack(pane, one["seq"].as_u64().unwrap()));
    h.command(pane, "resume", json!({}));
    h.sync(pane, "background-ready").await;
    assert!(h.server().acknowledged.is_empty(), "waking a background pane must not acknowledge it");

    h.push(finished(&second));
    let two = h.event(|e| e["event"] == "activity" && e["activity"]["completionId"] == second.as_str()).await;
    h.command(pane, "focus", json!({"active": true}));
    tokio::spawn(h.panes.handle_ack(pane, two["seq"].as_u64().unwrap()));
    h.sync(pane, "focused-first").await;
    assert_eq!(
        h.server().acknowledged,
        std::slice::from_ref(&first),
        "activation acknowledges the completion shown at that instant"
    );
    h.command(pane, "observe", json!({}));
    h.command(pane, "observe", json!({}));
    h.sync(pane, "clicked-second").await;
    assert_eq!(h.server().acknowledged, [first.clone(), second.clone()]);

    h.resize(pane, 50, 12);
    h.next_event(|e| matches!(e, ServiceEvent::Geometry { .. })).await;
    h.server().on_reconnect = Some(finished(&third));
    for client in h.server().clients.drain(..) {
        let _ = client.send(Control::Drop);
    }
    let reconnecting = h.event(|e| e["event"] == "connection" && e["state"]["kind"] == "reconnecting").await;
    assert_eq!(reconnecting["state"]["message"], "The connection to Outpost was lost.");
    let shown =
        h.event(|e| e["event"] == "activity" && e["activity"]["completionId"] == third.as_str()).await;
    tokio::spawn(h.panes.handle_ack(pane, shown["seq"].as_u64().unwrap()));
    h.connected().await;
    h.sync(pane, "viewed-reconnect").await;
    assert_eq!(h.server().acknowledged, [first, second, third]);
    let server = h.server();
    let (query, _) = &server.connections[1];
    assert_eq!((query["token"].as_str(), query["start"].as_str()), ("fixture.resume", "0"));
    assert_eq!((query["cols"].as_str(), query["rows"].as_str()), ("50", "12"));
}

#[tokio::test]
async fn opening_a_session_again_keeps_its_pane() {
    let mut h = Harness::new(Script::default()).await;
    let pane = h.open().await;
    h.panes.attach(h.launch("fixture.grant", "one"), StartIfStopped, Some(1), Some(41)).await.unwrap();
    let reopened = h.named("reopened").await;
    assert_eq!((reopened["slot"].as_u64(), reopened["window"].as_u64()), (Some(41), Some(1)));
    assert_eq!(h.named("select").await["pane"], pane);
    assert_eq!(h.server().connections.len(), 1, "the same login keeps the live connection");
    assert_eq!(h.sent("activate")[0]["token"], "fixture.grant");

    h.server().grant = "renewed.grant".into();
    let attach = h.panes.attach(h.launch("renewed.grant", "two"), AttachOnly, Some(1), None);
    attach.await.unwrap();
    assert_eq!(h.connected().await["pane"], pane);
    assert_eq!(h.server().connections.len(), 2);
    assert_eq!(h.server().connections[1].0["token"], "renewed.grant");
    assert_eq!(h.server().connections[1].0["start"], "0", "use the new attachment's policy");
    h.sync(pane, "renewed-login").await;

    h.server().grant = "other.grant".into();
    let refused =
        h.panes.attach(h.launch("renewed.grant", "two"), AttachOnly, Some(1), None).await.unwrap_err();
    assert_eq!(refused.message, "Could not accept this launch ticket. Use Connect in Outpost again.");

    h.panes.remove_account(&|_| false);
    assert_eq!(h.named("paneRemoved").await["pane"], pane);
    assert!(h.panes.session(pane).is_err());
}

#[tokio::test]
async fn previews_and_saves_read_each_file_once() {
    let mut h = Harness::new(Script { interrupt_first_read: true, ..Default::default() }).await;
    let pane = h.open().await;
    h.command(pane, "preview", json!({"file": file()}));
    let failed = h.named("previewFailed").await;
    assert_eq!(
        (failed["id"].as_str(), failed["message"].as_str()),
        (Some(FILE_ID), Some("Download interrupted"))
    );
    h.command(pane, "preview", json!({"file": file()}));
    let preview = h.next_event(|e| matches!(e, ServiceEvent::Preview { .. })).await;
    match preview {
        ServiceEvent::Preview { mime, data, .. } => {
            assert_eq!(mime, "image/png");
            assert_eq!(data.as_ref(), sample().as_slice());
        }
        _ => unreachable!(),
    }
    let progress: Vec<u64> = h
        .seen
        .iter()
        .filter_map(ServiceEvent::as_json)
        .filter(|e| e["event"] == "fileProgress")
        .map(|e| e["received"].as_u64().unwrap())
        .collect();
    assert_eq!(progress.last(), Some(&(sample().len() as u64)));
    let reads = h.server().reads;
    assert_eq!(reads, 3 + 4, "a batch of three with an interrupted read, then the file's four chunks");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("saved.png");
    let path = path.to_str().unwrap();
    h.command(pane, "saveFile", json!({"file": file(), "path": path}));
    assert_eq!(h.named("fileSaved").await["path"], path);
    assert_eq!(std::fs::read(path).unwrap(), sample());
    assert_eq!(h.server().reads, reads, "saving uses the bytes the preview fetched");

    h.command(pane, "files", json!({}));
    assert_eq!(h.named("files").await["files"], json!([file()]));
    let invalid = h.command(pane, "preview", json!({"file": {"id": "x"}})).await.unwrap().unwrap_err();
    assert_eq!(invalid.message, "Invalid session file metadata.");
    h.command(pane, "deleteFile", json!({"file": file()})).await.unwrap().unwrap();
    assert_eq!(h.sent("file-remove")[0]["file"], FILE_ID);
}

#[tokio::test]
async fn saving_replaces_the_destination_only_after_a_complete_download() {
    let mut h = Harness::new(Script::default()).await;
    let pane = h.open().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("saved.png");
    std::fs::write(&path, b"original").unwrap();

    // Only the final chunk is short, after the first batch has reached disk.
    let mut incomplete = file();
    incomplete["size"] = json!(sample().len() + 1);
    let save = h.command(pane, "saveFile", json!({"file": incomplete, "path": path}));
    assert_eq!(save.await.unwrap().unwrap_err().message, "The session sent an incomplete file.");
    assert_eq!(std::fs::read(&path).unwrap(), b"original");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);

    h.command(pane, "saveFile", json!({"file": file(), "path": path})).await.unwrap().unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), sample());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn a_pasted_image_is_uploaded_then_pasted() {
    let mut h = Harness::new(Script::default()).await;
    let pane = h.open().await;
    let image: Vec<u8> = (0..100_000u32).map(|i| i as u8).collect();
    h.image(pane, image, "image/png", "attachment");
    assert_eq!(h.named("notice").await["message"], "Image attached");
    let writes = h.sent("image-write");
    let offsets: Vec<_> = writes.iter().map(|m| m["offset"].as_u64().unwrap()).collect();
    assert_eq!(offsets, [0, 65536]);
    assert!(writes.iter().all(|m| m["transfer"] == writes[0]["transfer"] && m["size"] == 100_000));
    let pasted = h.sent("image-paste");
    assert_eq!(
        (&pasted[0]["transfer"], pasted[0]["mode"].as_str()),
        (&writes[0]["transfer"], Some("attachment"))
    );
    let refused = h
        .image(pane, b"<svg/>".to_vec(), "image/svg+xml", "path")
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.message, "Only PNG, JPEG, GIF, and WebP images can be pasted.");
}

#[tokio::test]
async fn image_upload_pipelines_four_chunks_and_waits_for_all_replies() {
    let mut h = Harness::new(Script { hold_image_writes: true, ..Default::default() }).await;
    let pane = h.open().await;
    let upload = h.image(pane, vec![0; 4 * 65536 + 1], "image/png", "attachment");
    for count in [4, 5] {
        tokio::time::timeout(WAIT, async {
            while h.sent("image-write").len() < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }).await.unwrap();
        h.sync(pane, &format!("typing-{count}")).await;
        let writes = h.sent("image-write");
        assert_eq!(writes.len(), count);
        assert!(h.sent("image-paste").is_empty());
        for i in if count == 4 { vec![2, 0] } else { vec![1, 4, 3] } {
            assert_eq!(writes[i]["offset"], i * 65536);
            h.push(json!({"type":"result", "id":writes[i]["id"], "ok":true}));
        }
    }
    tokio::time::timeout(WAIT, upload).await.unwrap().unwrap().unwrap();
    assert_eq!(h.sent("image-paste").len(), 1);
}

#[tokio::test]
async fn dropped_files_are_uploaded_then_their_paths_pasted() {
    let mut h = Harness::new(Script::default()).await;
    let pane = h.open().await;
    let dir = tempfile::tempdir().unwrap();
    let (large, quoted) = (dir.path().join("large.bin"), dir.path().join("it's here.txt"));
    std::fs::write(&large, vec![7u8; 300_000]).unwrap();
    std::fs::write(&quoted, "").unwrap();
    let files = [large.to_str().unwrap(), quoted.to_str().unwrap()];
    h.command(pane, "upload", json!({"files": files}));
    h.event(|e| e["event"] == "upload" && e["done"] == true).await;
    let progress: Vec<_> = h
        .seen
        .iter()
        .filter_map(ServiceEvent::as_json)
        .filter(|e| e["event"] == "upload" && e["done"].is_null())
        .collect();
    assert_eq!(progress.first().unwrap()["name"], "large.bin");
    assert_eq!(progress.last().unwrap()["sent"], 300_000);
    assert!(progress.iter().all(|p| p["count"] == 2 && p["total"] == 300_000));
    let writes = h.sent("file-write");
    assert_eq!(writes.len(), 5 + 1, "five chunks, and one empty chunk for the empty file");
    assert_eq!(writes[5]["chunk"], "");
    assert_eq!(h.sent("file-commit").len(), 2);
    assert_eq!(h.sent("paste")[0]["data"], r"/uploads/large.bin '/uploads/it'\''s here.txt' ");

    let folder = json!({"files": [dir.path().to_str().unwrap()]});
    let refused = h.command(pane, "upload", folder).await.unwrap().unwrap_err();
    let name = dir.path().file_name().unwrap().to_str().unwrap().to_owned();
    assert_eq!(refused.message, format!("{name} is a folder. Only files can be uploaded."));
    h.named("upload").await;
}

#[tokio::test]
async fn reconnect_mints_a_fresh_launch_after_expiry_and_a_failed_launch() {
    let mut h = Harness::new(Script { expire_first: true, ..Default::default() }).await;
    h.panes.attach(h.launch("fresh.launch_1", "one"), StartIfStopped, None, None).await.unwrap();
    let pane = h.named("opened").await["pane"].as_u64().unwrap();
    h.resize(pane, 80, 24);
    let expired = h.event(|e| e["event"] == "connection" && e["state"]["reason"] == "expired").await;
    assert_eq!(expired["state"]["kind"], "closed");

    let mut fresh = h.launch("fresh.launch_3", "one");
    fresh.pending_prompts = 4;
    h.host.launches.lock().unwrap().extend([
        Err(ServiceError::new("Server temporarily unavailable.")),
        Ok(fresh),
    ]);
    h.command(pane, "reconnect", json!({"start": StartIfStopped}));
    let failed = h
        .event(|e| e["event"] == "connection" && e["state"]["message"] == "Server temporarily unavailable.")
        .await;
    assert_eq!((failed["pane"].as_u64(), failed["state"]["kind"].as_str()), (Some(pane), Some("closed")));
    h.command(pane, "reconnect", json!({"start": StartIfStopped}));
    let updated = h
        .event(|e| e["event"] == "pendingPrompts" && e["pane"].as_u64() == Some(pane))
        .await;
    assert_eq!(updated["pendingPrompts"], 4);
    h.connected().await;
    let tokens: Vec<_> = h.server().connections.iter().map(|(query, _)| query["token"].clone()).collect();
    assert_eq!(tokens, ["fresh.launch_1", "fresh.launch_3"]);
    assert_eq!(h.server().connections[1].0["start"], "1", "a person's reconnect may start the tool");
}

#[tokio::test]
async fn server_signals_reach_the_pane_and_an_invalid_message_closes_it() {
    let mut h = Harness::new(Script::default()).await;
    let pane = h.open().await;
    let signal = |kind: &str, payload: Value| json!({"type": "signal", "signal": {"type": kind, "payload": payload}});
    h.push(signal("files.changed", json!({})));
    assert_eq!(h.named("filesChanged").await["pane"], pane);
    h.push(signal("browser.open", json!({"url": "https://example.com/docs"})));
    assert_eq!(h.named("browser").await, json!({"event": "browser", "url": "https://example.com/docs"}));
    h.push(signal("browser.open", json!({"url": "javascript:alert(1)"})));
    let refused = h.event(|e| e["event"] == "error").await;
    assert_eq!(refused["message"], "Browser links must use HTTP or HTTPS without credentials.");
    h.push(json!({"type": "deliveries", "waiting": 2}));
    assert_eq!(h.named("deliveries").await["waiting"], 2);
    h.push(json!({"type": "clear"}));
    h.next_event(|e| matches!(e, ServiceEvent::Clear { .. })).await;
    h.push(json!({"type": "hello"}));
    let closed = h.event(|e| e["event"] == "connection" && e["state"]["kind"] == "closed").await;
    assert_eq!(
        closed["state"]["message"],
        "Outpost sent an invalid terminal message. Reload this terminal before reconnecting."
    );
    let submit = h.command(pane, "submit", json!({"text": "kept"})).await.unwrap().unwrap_err();
    assert_eq!(submit.message, "The terminal is not connected. Your draft is kept.");
    h.command(pane, "close", json!({})).await.unwrap().unwrap();
    assert!(h.panes.session(pane).is_err());
    assert!(
        h.command(pane, "submit", json!({"text": "gone"})).await.unwrap().is_ok(),
        "a closed pane ignores commands"
    );
}

#[tokio::test]
async fn inline_image_failures_distinguish_transient_and_permanent_errors() {
    let mut h = Harness::new(Script::default()).await;
    let pane = h.open().await;

    let transient = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    h.command(pane, "inlineImage", json!({"id": transient}));
    let failed = h.named("inlineImageFailed").await;
    assert_eq!(failed["id"], transient);
    assert_eq!(failed["retryable"], true);

    let evicted = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    h.command(pane, "inlineImage", json!({"id": evicted}));
    let failed = h.named("inlineImageFailed").await;
    assert_eq!(failed["id"], evicted);
    assert_eq!(failed["retryable"], false);

    let ok_id = "cccccccccccccccccccccccccccccccc";
    h.command(pane, "inlineImage", json!({"id": ok_id}));
    let loaded = h.next_event(|e| matches!(e, ServiceEvent::InlineImage { .. })).await;
    match loaded {
        ServiceEvent::InlineImage { id, mime, data, .. } => {
            assert_eq!(id, ok_id);
            assert_eq!(mime, "image/png");
            assert_eq!(data.as_ref(), b"\x89PNG\r\n\x1a\n");
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn phone_reflows_after_a_partial_restore_and_never_replays_a_submit() {
    let mut h = Harness::new(Script {
        drop_mid_restore: true,
        drop_mid_send: true,
        ..Script::default()
    })
    .await;
    h.panes.attach(h.launch("fixture.grant", "one"), AttachOnly, None, None).await.unwrap();
    let pane = h.named("opened").await["pane"].as_u64().unwrap();
    h.resize(pane, 51, 41);
    h.connected().await;
    assert_eq!(h.checkpoints.iter().filter(|p| matches!(p, Checkpoint::Begin { .. })).count(), 2);
    assert_eq!(h.checkpoints.iter().filter(|p| matches!(p, Checkpoint::End { .. })).count(), 1);
    h.resize(pane, 51, 23);
    h.command(pane, "focus", json!({"active": true})).await.unwrap().unwrap();
    let text = "你好\n🦀";
    let error = h.command(pane, "submit", json!({"text": text})).await.unwrap().unwrap_err();
    assert!(error.message.contains("before Outpost confirmed"), "{error}");
    h.connected().await;
    assert_eq!(h.sent("send").len(), 1);
    assert_eq!(h.sent("send")[0]["data"], "你好\r🦀\r");
    assert!(h.sent("resize").iter().any(|v| v["cols"] == 51 && v["rows"] == 23));
    assert!(h.sent("focus").iter().any(|v| v["active"] == true));
    let server = h.server();
    assert_eq!(server.connections.len(), 3);
    for (index, (query, _)) in server.connections.iter().enumerate() {
        assert_eq!(query["protocol"], TERMINAL_PROTOCOL_VERSION.to_string());
        assert_eq!(query["mode"], "control");
        assert_eq!(query["start"], "0");
        assert_eq!(query["cols"], "51");
        assert_eq!(query["rows"], if index == 2 { "23" } else { "41" });
    }
    h.panes.close_all();
}

#[tokio::test]
async fn an_old_server_cannot_silently_downgrade_a_phone_attachment() {
    let mut h = Harness::new(Script {
        reject_protocol: true,
        ..Default::default()
    })
    .await;
    h.panes.attach(h.launch("fixture.grant", "one"), AttachOnly, None, None).await.unwrap();
    let pane = h.named("opened").await["pane"].as_u64().unwrap();
    h.resize(pane, 51, 41);
    h.event(|e| e["state"]["reason"] == "outdated").await;
    assert_eq!(h.server().connections.len(), 1);
    h.host.launches.lock().unwrap().push_back(Ok(h.launch("fixture.refresh", "one")));
    h.panes.reconnect(pane, AttachOnly);
    h.event(|e| e["state"]["reason"] == "outdated").await;
    let server = h.server();
    assert_eq!(server.connections.len(), 2);
    for (query, _) in &server.connections {
        assert_eq!(query["protocol"], TERMINAL_PROTOCOL_VERSION.to_string());
        assert_eq!(query["mode"], "control");
        assert_eq!(query["start"], "0");
        assert_eq!(query["cols"], "51");
        assert_eq!(query["rows"], "41");
    }
}

#[tokio::test]
async fn phone_creation_starts_once_even_if_the_first_restore_is_interrupted() {
    let mut h = Harness::new(Script { drop_mid_restore: true, ..Default::default() }).await;
    h.panes.attach(h.launch("fixture.grant", "one"), StartIfStopped, None, None).await.unwrap();
    let pane = h.named("opened").await["pane"].as_u64().unwrap();
    h.resize(pane, 51, 41);
    h.connected().await;
    let server = h.server();
    let starts: Vec<_> = server.connections.iter().map(|(query, _)| query["start"].as_str()).collect();
    assert_eq!(starts, ["1", "0"]);
    h.panes.close_all();
}

#[tokio::test]
async fn phone_starts_only_on_the_explicit_attempt() {
    let mut h = Harness::new(Script::default()).await;
    h.panes.attach(h.launch("fixture.first", "one"), AttachOnly, None, None).await.unwrap();
    let pane = h.named("opened").await["pane"].as_u64().unwrap();
    h.resize(pane, 51, 41);
    h.connected().await;
    h.host.launches.lock().unwrap().extend([
        Ok(h.launch("fixture.start", "one")),
        Ok(h.launch("fixture.refresh", "one")),
    ]);
    h.panes.reconnect(pane, StartIfStopped);
    h.connected().await;
    h.panes.reconnect(pane, AttachOnly);
    h.connected().await;
    let server = h.server();
    let starts: Vec<_> = server.connections.iter().map(|(query, _)| query["start"].as_str()).collect();
    assert_eq!(starts, ["0", "1", "0"]);
    assert!(
        server
            .connections
            .iter()
            .all(|(q, _)| q["mode"] == "control" && q["cols"] == "51" && q["rows"] == "41")
    );
    h.panes.close_all();
}

#[tokio::test]
async fn pending_deliveries_list_and_delete_emit_events() {
    let mut h = Harness::new(Script::default()).await;
    let pane = h.open().await;

    h.command(pane, "deliveries", json!({"seq": 7})).await.unwrap().unwrap();
    let listed = h.named("pendingDeliveries").await;
    assert_eq!(listed["seq"], 7);
    assert_eq!(listed["deliveries"].as_array().unwrap().len(), 2);
    assert_eq!(listed["deliveries"][0]["key"], "msg_1");
    assert_eq!(listed["deliveries"][0]["forced"], true);
    assert_eq!(listed["deliveries"][1]["key"], "msg_2");

    h.command(pane, "deleteDelivery", json!({"key": "msg_1"})).await.unwrap().unwrap();
    let deleted = h.named("pendingDeliveryDeleted").await;
    assert_eq!(deleted["key"], "msg_1");

    h.command(pane, "deleteDelivery", json!({"key": "msg_gone"})).await.unwrap().unwrap();
    let failed = h.named("pendingDeliveryDeleteError").await;
    assert_eq!(failed["key"], "msg_gone");
    assert_eq!(failed["message"], "This message already started or was removed.");

    assert_eq!(h.sent("delivery-list").len(), 1);
    assert_eq!(h.sent("delivery-delete").len(), 2);
    h.panes.close_all();
}
