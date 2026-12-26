//! Terminal WebSocket broker. Each connection keeps its attachment mode until disconnect.
//! Raw PTY bytes flow through the machine stream with viewer acknowledgement backpressure.

use crate::activity_bus::{ActivityBus, LogInput};
use crate::auth::{Deployment, DesktopAccess, Owner};
use crate::error::ServerError;
use crate::machines::{close_info_into_result, MachineStream, Machines};
use crate::sessions::{resolve_target, SessionClient};
use crate::signed::{ConnectTokenKind, ConnectTokens, TerminalGrant};
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use bytes::Bytes;
use dashmap::DashMap;
use futures_util::{SinkExt, StreamExt};
use outpost_protocol::activity::SessionActivity;
use outpost_protocol::files::{SessionFile, MAX_SESSION_FILES, TERMINAL_FILE_CHUNK};
use outpost_protocol::frame::{encode_control, encode_frame, FrameDecoder, FrameKind};
use outpost_protocol::logs::{LogDetailValue, LogKind, LogLevel};
use outpost_protocol::machine::{TerminalStreamArgs, TerminalWindow};
use outpost_protocol::terminal::{
    Checkpoint, ClientMessage, CloseReason, ImagePasteDelivery, PendingDelivery, Scrollback,
    ServerMessage, SignalMessage, TerminalAttachment, TerminalSessionMeta, TerminalTargetMeta,
    ATTACH_TIMEOUT_MS, HEARTBEAT_MS, MAX_INPUT_MESSAGE_BYTES, MAX_INPUT_QUEUE_BYTES,
    MAX_PENDING_DELIVERIES, OUTPUT_STALL_MS, OUTPUT_WINDOW_BYTES as HIGH_WATER_BYTES,
    PROBE_TIMEOUT_MS, TERMINAL_PROTOCOL_VERSION,
};
use outpost_protocol::validate::{is_absolute_machine_path, is_key_id, valid_browser_url};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_CONNECTIONS_PER_USER: usize = 16;
const CHUNK_BASE64_LEN: usize = 4 * TERMINAL_FILE_CHUNK.div_ceil(3);

struct PendingTransfer {
    kind: &'static str,
    continuation_window: Option<Instant>,
}

/// The terminal input and control budget is shared by text and binary frames.
struct InputWindow {
    until: Instant,
    messages: u32,
    bytes: usize,
}

impl InputWindow {
    fn new(now: Instant) -> Self {
        Self { until: now + Duration::from_secs(1), messages: 0, bytes: 0 }
    }

    fn allow_message(&mut self, now: Instant) -> bool {
        if now >= self.until {
            *self = Self::new(now);
        }
        self.messages += 1;
        self.messages <= 300
    }

    fn allow_input(&mut self, bytes: usize) -> bool {
        self.bytes = self.bytes.saturating_add(bytes);
        self.bytes <= 1024 * 1024
    }

    // The first request always counts. A large transfer can then take thousands
    // of chunks, already paced by the outstanding request limit.
    fn start_transfer(&self, message: &ClientMessage) -> PendingTransfer {
        let (kind, continuation) = match message {
            ClientMessage::FileRead { offset, .. } => ("file-read", *offset > 0),
            ClientMessage::InlineImageRead { offset, .. } => ("image-read", *offset > 0),
            ClientMessage::FileWrite { offset, chunk, .. } => {
                ("file-write", *offset > 0 && chunk.len() == CHUNK_BASE64_LEN)
            }
            ClientMessage::ImageWrite { offset, chunk, .. } => {
                ("image-write", *offset > 0 && chunk.len() == CHUNK_BASE64_LEN)
            }
            ClientMessage::FileList { .. } => ("file-list", false),
            ClientMessage::FileRemove { .. } => ("file-remove", false),
            ClientMessage::DeliveryList { .. } => ("delivery-list", false),
            ClientMessage::DeliveryDelete { .. } => ("delivery-delete", false),
            ClientMessage::ImagePaste { .. } => ("image-paste", false),
            ClientMessage::FileCommit { .. } => ("file-commit", false),
            ClientMessage::FileCancel { .. } => ("file-cancel", false),
            _ => unreachable!("only attachment requests are tracked"),
        };
        PendingTransfer { kind, continuation_window: continuation.then_some(self.until) }
    }

    fn finish_transfer(&mut self, request: PendingTransfer, ok: bool, chunk: Option<&str>) {
        // Only refund a successful full chunk from this window. Writes carry
        // the bytes in the request, reads in the reply.
        let read = matches!(request.kind, "file-read" | "image-read");
        if ok
            && request.continuation_window == Some(self.until)
            && (!read || chunk.is_some_and(|s| s.len() == CHUNK_BASE64_LEN))
        {
            self.messages -= 1;
        }
    }
}

const CLOSED_ENDED: &str =
    "The coding tool exited. Connect again to start it in the same conversation.";
const CLOSED_EXPIRED: &str =
    "This connection expired. Click Connect in Outpost to open a new terminal.";

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TerminalQuery {
    pub token: Option<String>,
    pub mode: Option<String>,
    pub cols: Option<String>,
    pub rows: Option<String>,
    pub protocol: Option<String>,
    pub start: Option<String>,
    pub scrollback: Option<String>,
    pub windowed: Option<String>,
}

impl TerminalQuery {
    fn window(&self, scope: &crate::auth::GrantScope) -> Option<TerminalWindow> {
        // Gateway recording must see every live byte. Only the authenticated
        // route determines this, regardless of what the viewer asks for.
        (self.windowed.as_deref() == Some("1")).then_some(if scope.0.is_some() {
            TerminalWindow::Lossless
        } else {
            TerminalWindow::Adaptive
        })
    }

    fn attachment(&self) -> Option<TerminalAttachment> {
        let attachment = match (self.mode.as_deref(), self.cols.as_deref(), self.rows.as_deref()) {
            (Some("follow"), None, None) => TerminalAttachment::Follow,
            (Some("control"), Some(cols), Some(rows)) => TerminalAttachment::Control {
                cols: cols.parse().ok()?,
                rows: rows.parse().ok()?,
            },
            _ => return None,
        };
        attachment.is_valid().then_some(attachment)
    }
}

fn map_terminal_failure(err: &ServerError) -> (CloseReason, String) {
    let code = err.status.as_u16();
    let reason = if code == 404 || code == 410 {
        CloseReason::Ended
    } else if code == 401 || code == 403 {
        CloseReason::Expired
    } else if (400..500).contains(&code) && code != 408 && code != 429 {
        CloseReason::Unavailable
    } else {
        CloseReason::Error
    };
    (reason, err.message.clone())
}

struct ActiveConn {
    grant: TerminalGrant,
    close_tx: mpsc::UnboundedSender<(CloseReason, String)>,
}

pub struct TerminalBroker {
    deployment: Arc<Deployment>,
    desktop: Arc<DesktopAccess>,
    machines: Arc<Machines>,
    sessions: SessionClient,
    tokens: Arc<ConnectTokens>,
    activity: Arc<ActivityBus>,
    multiplex_dir: Option<PathBuf>,
    connections: DashMap<u64, ActiveConn>,
    next_id: AtomicU64,
    stopped: AtomicBool,
    sweep_cancel: CancellationToken,
}

impl TerminalBroker {
    pub fn new(
        deployment: Arc<Deployment>,
        desktop: Arc<DesktopAccess>,
        machines: Arc<Machines>,
        tokens: Arc<ConnectTokens>,
        activity: Arc<ActivityBus>,
        multiplex_dir: Option<PathBuf>,
    ) -> Arc<Self> {
        let broker = Arc::new(Self {
            deployment,
            desktop,
            machines,
            sessions: SessionClient,
            tokens,
            activity,
            multiplex_dir,
            connections: DashMap::new(),
            next_id: AtomicU64::new(1),
            stopped: AtomicBool::new(false),
            sweep_cancel: CancellationToken::new(),
        });
        let b = broker.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(5));
            loop {
                tokio::select! {
                    _ = b.sweep_cancel.cancelled() => return,
                    _ = interval.tick() => {
                        let expired: Vec<mpsc::UnboundedSender<(CloseReason, String)>> = b
                            .connections
                            .iter()
                            .filter(|entry| !b.desktop.active(&entry.value().grant.owner))
                            .map(|entry| entry.value().close_tx.clone())
                            .collect();
                        for tx in expired {
                            let _ = tx.send((
                                CloseReason::Expired,
                                "Sign-in ended. Sign in and connect again.".into(),
                            ));
                        }
                    }
                }
            }
        });
        broker
    }

    pub fn activate(&self, grant: &TerminalGrant, token: &str) -> bool {
        !self.stopped.load(Ordering::Relaxed)
            && self.desktop.active(&grant.owner)
            && self.tokens.activate(token, grant)
    }

    pub fn close_target(&self, owner: &Owner, target_id: &str, session_id: Option<&str>) {
        let targets: Vec<mpsc::UnboundedSender<(CloseReason, String)>> = self
            .connections
            .iter()
            .filter(|e| {
                let g = &e.value().grant;
                g.owner.user_id == owner.user_id
                    && g.target_id == target_id
                    && session_id.is_none_or(|sid| g.session_id == sid)
            })
            .map(|e| e.value().close_tx.clone())
            .collect();
        for tx in targets {
            let _ = tx.send((CloseReason::Ended, "This session was stopped from Outpost.".into()));
        }
    }

    pub fn close(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.sweep_cancel.cancel();
        let all: Vec<mpsc::UnboundedSender<(CloseReason, String)>> = self
            .connections
            .iter()
            .map(|e| e.value().close_tx.clone())
            .collect();
        for tx in all {
            let _ = tx.send((CloseReason::Error, "Outpost is restarting. Reconnecting…".into()));
        }
        self.connections.clear();
    }

    pub(crate) async fn accept(
        self: Arc<Self>,
        mut socket: WebSocket,
        query: TerminalQuery,
        scope: crate::auth::GrantScope,
    ) {
        if query.protocol.as_deref() != Some(&TERMINAL_PROTOCOL_VERSION.to_string()) {
            send_reject(
                &mut socket,
                CloseReason::Outdated,
                "Outpost was updated. Reload this terminal to reconnect.",
            )
            .await;
            return;
        }
        let Some(attachment) = query.attachment() else {
            send_reject(&mut socket, CloseReason::Unavailable, "Invalid terminal attachment.").await;
            return;
        };
        let scrollback = match parse_scrollback_query(query.scrollback.as_deref()) {
            Ok(sb) => sb,
            Err(()) => {
                send_reject(&mut socket, CloseReason::Unavailable, "Invalid scrollback limit.")
                    .await;
                return;
            }
        };
        let redeemed = if self.stopped.load(Ordering::Relaxed) {
            None
        } else {
            self.tokens.redeem(query.token.as_deref().unwrap_or(""), &scope)
        };
        let Some(redeemed) = redeemed else {
            send_reject(&mut socket, CloseReason::Expired, CLOSED_EXPIRED).await;
            return;
        };
        if !self.desktop.active(&redeemed.grant.owner) {
            send_reject(&mut socket, CloseReason::Expired, CLOSED_EXPIRED).await;
            return;
        }
        let grant = redeemed.grant;
        let user_conns = self
            .connections
            .iter()
            .filter(|e| e.value().grant.owner.user_id == grant.owner.user_id)
            .count();
        if user_conns >= MAX_CONNECTIONS_PER_USER {
            let reason = if redeemed.kind == ConnectTokenKind::Resume {
                CloseReason::Error
            } else {
                CloseReason::Unavailable
            };
            send_reject(&mut socket, reason, "Too many open terminals. Close one and try again.")
                .await;
            return;
        }

        let args = TerminalStreamArgs {
            window: query.window(&scope),
            session: grant.session_id.clone(),
            attachment,
            start: query.start.as_deref() == Some("1"),
            scrollback,
        };
        let conn_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (close_tx, mut close_rx) = mpsc::unbounded_channel::<(CloseReason, String)>();
        self.connections.insert(conn_id, ActiveConn { grant: grant.clone(), close_tx });

        let cancel = CancellationToken::new();
        self.run_connection(socket, grant, redeemed.id, args, &mut close_rx, cancel).await;

        self.connections.remove(&conn_id);
    }

    async fn run_connection(
        &self,
        socket: WebSocket,
        grant: TerminalGrant,
        token_id: String,
        args: TerminalStreamArgs,
        external_close: &mut mpsc::UnboundedReceiver<(CloseReason, String)>,
        cancel: CancellationToken,
    ) {
        let (mut ws_tx, mut ws_rx) = socket.split();

        let ctx = match resolve_target(
            &self.deployment,
            &self.machines,
            self.multiplex_dir.clone(),
            &grant.owner,
            &grant.target_id,
        )
        .await
        {
            Ok(c) => c,
            Err(e) => {
                let (r, m) = map_terminal_failure(&e);
                send_close_split(&mut ws_tx, r, &m).await;
                return;
            }
        };

        let session = match self.sessions.get(&ctx, &grant.session_id, Some(&cancel)).await {
            Ok(s) => s,
            Err(e) => {
                let (r, m) = map_terminal_failure(&e);
                send_close_split(&mut ws_tx, r, &m).await;
                return;
            }
        };

        let resume = self.tokens.resume(&token_id, &grant);
        let hello = ServerMessage::Hello {
            resume,
            session: TerminalSessionMeta {
                id: session.id.clone(),
                name: session.name.clone(),
                tool: session.tool,
            },
            target: TerminalTargetMeta {
                id: ctx.target.id().to_owned(),
                name: ctx.target.name().to_owned(),
            },
        };
        if let Ok(txt) = serde_json::to_string(&hello)
            && ws_tx.send(Message::Text(txt.into())).await.is_err()
        {
            return;
        }

        let stream: MachineStream = match self
            .sessions
            .attach(&ctx, &args, Some(&cancel))
            .await
        {
            Ok(s) => s,
            Err(e) => {
                let (r, m) = map_terminal_failure(&e);
                send_close_split(&mut ws_tx, r, &m).await;
                return;
            }
        };

        let (mut stream_rd, stream_wr, mut stream_close) = stream.split();

        let mut decoder = FrameDecoder::new();
        let mut started = false;
        let mut paused = false;
        let mut unacked: usize = 0;
        let mut drain_requested = false;
        let mut last_output_progress = Instant::now();
        let mut pending_frames: Vec<Bytes> = Vec::new();
        let mut pending_bytes: usize = 0;
        let mut transfers: HashMap<String, PendingTransfer> = HashMap::new();
        let mut sig_count: u32 = 0;
        let mut sig_until = Instant::now();
        let mut input = InputWindow::new(Instant::now());
        let mut probe: Option<(String, Instant)> = None;
        let mut alive = true;
        let mut attach_deadline = Instant::now() + Duration::from_millis(ATTACH_TIMEOUT_MS);
        let mut heartbeat = tokio::time::interval(Duration::from_millis(HEARTBEAT_MS));
        heartbeat.tick().await;
        let mut closing_reason: Option<(CloseReason, String)> = None;

        let machine_id = ctx.target.id().to_owned();
        let machine_name = ctx.target.name().to_owned();
        let session_id = session.id.clone();
        let session_name = session.name.clone();

        'main: loop {
            let attach_sleep = async {
                if !started {
                    tokio::time::sleep_until(tokio::time::Instant::from_std(attach_deadline)).await;
                } else {
                    std::future::pending::<()>().await;
                }
            };

            tokio::select! {
                _ = attach_sleep => {
                    closing_reason = Some((CloseReason::Error, "The terminal did not become ready in time.".into()));
                    break 'main;
                }
                Some((reason, msg)) = external_close.recv() => {
                    closing_reason = Some((reason, msg));
                    break 'main;
                }
                _ = heartbeat.tick() => {
                    if !alive {
                        break 'main;
                    }
                    alive = false;
                    if ws_tx.send(Message::Ping(Bytes::new())).await.is_err() {
                        break 'main;
                    }
                    if started {
                        let now = Instant::now();
                        if paused {
                            if now.duration_since(last_output_progress) >= Duration::from_millis(OUTPUT_STALL_MS) {
                                closing_reason = Some((CloseReason::Error, "The terminal viewer stopped processing output.".into()));
                                break 'main;
                            }
                            if let Some((_, ref mut sent_at)) = probe {
                                *sent_at = now;
                            }
                        } else if let Some((_, sent_at)) = probe {
                            if now.duration_since(sent_at) >= Duration::from_millis(PROBE_TIMEOUT_MS) {
                                closing_reason = Some((CloseReason::Error, "The remote terminal service stopped responding.".into()));
                                break 'main;
                            }
                        } else {
                            let pid = Uuid::new_v4().to_string();
                            probe = Some((pid.clone(), now));
                            if let Ok(f) = encode_control(&json!({ "type": "ping", "id": pid })) {
                                stream_wr.try_write(&f);
                            }
                        }
                    }
                }
                close_info = &mut stream_close => {
                    match close_info {
                        Ok(info) => match close_info_into_result(info) {
                            Err(err) if !started => {
                                closing_reason = Some(map_terminal_failure(&err));
                            }
                            Err(err) => {
                                closing_reason = Some((CloseReason::Error, err.message));
                            }
                            Ok(_) => {
                                closing_reason = Some((CloseReason::Error, "The connection to the machine was lost.".into()));
                            }
                        },
                        Err(_) => {
                            closing_reason = Some((CloseReason::Error, "The connection to the machine was lost.".into()));
                        }
                    }
                    break 'main;
                }
                chunk = stream_rd.recv() => {
                    let Some(bytes) = chunk else {
                        closing_reason = Some((CloseReason::Error, "The connection to the machine was lost.".into()));
                        break 'main;
                    };
                    let frames = match decoder.feed(&bytes) {
                        Ok(f) => f,
                        Err(_) => {
                            closing_reason = Some((CloseReason::Unavailable, "The machine sent an invalid terminal stream.".into()));
                            break 'main;
                        }
                    };
                    for frame in frames {
                        match frame.kind {
                            FrameKind::Output => {
                                unacked = unacked.saturating_add(frame.payload.len());
                                if ws_tx.send(Message::Binary(frame.payload)).await.is_err() {
                                    break 'main;
                                }
                                if unacked > HIGH_WATER_BYTES && !paused {
                                    paused = true;
                                    last_output_progress = Instant::now();
                                    stream_rd.pause();
                                }
                            }
                            FrameKind::Control => {
                                let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&frame.payload) else {
                                    closing_reason = Some((CloseReason::Unavailable, "The machine sent an invalid control message.".into()));
                                    break 'main;
                                };
                                let mtype = obj.get("type").and_then(Value::as_str).unwrap_or("");
                                match mtype {
                                    "output-drain" if args.window == Some(TerminalWindow::Adaptive) => {
                                        drain_requested = true;
                                    }
                                    "restore" => {
                                        if !started {
                                            attach_deadline = Instant::now() + Duration::from_millis(ATTACH_TIMEOUT_MS);
                                        }
                                        if let Some(cp_val) = obj.get("checkpoint")
                                            && let Ok(cp) = serde_json::from_value::<Checkpoint>(cp_val.clone())
                                            && let Ok(txt) = serde_json::to_string(&ServerMessage::Restore { checkpoint: cp })
                                        {
                                            unacked = unacked.saturating_add(txt.len());
                                            if ws_tx.send(Message::Text(txt.into())).await.is_err() {
                                                break 'main;
                                            }
                                            if unacked > HIGH_WATER_BYTES && !paused {
                                                paused = true;
                                                last_output_progress = Instant::now();
                                                stream_rd.pause();
                                            }
                                        }
                                    }
                                    "geometry" => {
                                        if let (Some(c), Some(r)) = (
                                            obj.get("cols").and_then(Value::as_u64),
                                            obj.get("rows").and_then(Value::as_u64),
                                        ) && let Ok(txt) = serde_json::to_string(&ServerMessage::Geometry { cols: c as u16, rows: r as u16 })
                                        {
                                            unacked = unacked.saturating_add(txt.len());
                                            if ws_tx.send(Message::Text(txt.into())).await.is_err() {
                                                break 'main;
                                            }
                                            if unacked > HIGH_WATER_BYTES && !paused {
                                                paused = true;
                                                last_output_progress = Instant::now();
                                                stream_rd.pause();
                                            }
                                        }
                                    }
                                    "clear" => {
                                        if let Ok(txt) = serde_json::to_string(&ServerMessage::Clear) {
                                            unacked = unacked.saturating_add(txt.len());
                                            if ws_tx.send(Message::Text(txt.into())).await.is_err() {
                                                break 'main;
                                            }
                                            if unacked > HIGH_WATER_BYTES && !paused {
                                                paused = true;
                                                last_output_progress = Instant::now();
                                                stream_rd.pause();
                                            }
                                        }
                                    }
                                    "error" => {
                                        let retryable = obj.get("retryable").and_then(Value::as_bool) == Some(true);
                                        let msg = obj
                                            .get("message")
                                            .and_then(Value::as_str)
                                            .unwrap_or("Terminal service failed.")
                                            .to_owned();
                                        closing_reason = Some((
                                            if retryable { CloseReason::Error } else { CloseReason::Unavailable },
                                            msg,
                                        ));
                                        break 'main;
                                    }
                                    "ready" => {
                                        if started {
                                            closing_reason = Some((CloseReason::Unavailable, "The machine sent duplicate terminal readiness.".into()));
                                            break 'main;
                                        }
                                        started = true;
                                        pending_bytes = 0;
                                        for f in pending_frames.drain(..) {
                                            stream_wr.try_write(&f);
                                        }
                                        if let Ok(txt) = serde_json::to_string(&ServerMessage::Ready)
                                            && ws_tx.send(Message::Text(txt.into())).await.is_err()
                                        {
                                            break 'main;
                                        }
                                        self.activity.record(
                                            &grant.owner,
                                            LogInput::info(
                                                LogKind::Terminal,
                                                "connected",
                                                format!("A terminal connected to {session_name}"),
                                            )
                                            .machine(&machine_id, &machine_name)
                                            .session(&session_id, &session_name),
                                        );
                                        let pid = Uuid::new_v4().to_string();
                                        probe = Some((pid.clone(), Instant::now()));
                                        if let Ok(f) = encode_control(&json!({ "type": "ping", "id": pid })) {
                                            stream_wr.try_write(&f);
                                        }
                                    }
                                    "deliveries" => {
                                        if let Some(w) = obj.get("waiting").and_then(Value::as_u64) {
                                            let reason = obj
                                                .get("reason")
                                                .cloned()
                                                .and_then(|v| serde_json::from_value::<outpost_protocol::terminal::DeliveryWaitReason>(v).ok());
                                            if let Ok(txt) = serde_json::to_string(&ServerMessage::Deliveries {
                                                waiting: w as u32,
                                                reason,
                                            }) && ws_tx.send(Message::Text(txt.into())).await.is_err()
                                            {
                                                break 'main;
                                            }
                                        }
                                    }
                                    "files" => {
                                        let sig = ServerMessage::Signal {
                                            signal: SignalMessage {
                                                kind: "files.changed".into(),
                                                payload: json!({}),
                                            },
                                        };
                                        if let Ok(txt) = serde_json::to_string(&sig)
                                            && ws_tx.send(Message::Text(txt.into())).await.is_err()
                                        {
                                            break 'main;
                                        }
                                    }
                                    "activity" => {
                                        let act = obj
                                            .get("activity")
                                            .cloned()
                                            .and_then(|v| serde_json::from_value::<SessionActivity>(v).ok())
                                            .and_then(|a| a.validated().ok())
                                            .unwrap_or_else(|| {
                                                SessionActivity::unavailable(
                                                    "The machine sent invalid activity metadata.",
                                                )
                                            });
                                        if let Ok(txt) = serde_json::to_string(&ServerMessage::Activity { activity: act })
                                            && ws_tx.send(Message::Text(txt.into())).await.is_err()
                                        {
                                            break 'main;
                                        }
                                    }
                                    "result" => {
                                        let Some(id) = obj.get("id").and_then(Value::as_str) else { continue };
                                        let ok = obj.get("ok").and_then(Value::as_bool) == Some(true);
                                        if probe.as_ref().is_some_and(|(pid, _)| pid == id) {
                                            if ok {
                                                probe = None;
                                            } else {
                                                closing_reason = Some((CloseReason::Error, "The remote terminal service failed its health check.".into()));
                                                break 'main;
                                            }
                                            continue;
                                        }
                                        let pending = transfers.remove(id);
                                        let transfer = pending.as_ref().map(|request| request.kind);
                                        let msg = obj.get("message").and_then(Value::as_str).map(str::to_owned);
                                        let files = if transfer == Some("file-list") {
                                            obj.get("files")
                                                .cloned()
                                                .and_then(|v| serde_json::from_value::<Vec<SessionFile>>(v).ok())
                                                .filter(|f| f.len() <= MAX_SESSION_FILES)
                                        } else {
                                            None
                                        };
                                        let deliveries = if transfer == Some("delivery-list") {
                                            obj.get("deliveries")
                                                .cloned()
                                                .and_then(|v| serde_json::from_value::<Vec<PendingDelivery>>(v).ok())
                                                .filter(|list| {
                                                    list.len() <= MAX_PENDING_DELIVERIES
                                                        && list.iter().all(|d| {
                                                            is_key_id(&d.key)
                                                                && d.text.len() <= MAX_INPUT_MESSAGE_BYTES
                                                        })
                                                })
                                        } else {
                                            None
                                        };
                                        let chunk = if matches!(transfer, Some("file-read" | "image-read")) {
                                            obj.get("chunk")
                                                .and_then(Value::as_str)
                                                .filter(|s| s.len() <= CHUNK_BASE64_LEN)
                                                .map(str::to_owned)
                                        } else {
                                            None
                                        };
                                        if let Some(request) = pending {
                                            input.finish_transfer(request, ok, chunk.as_deref());
                                        }
                                        let (size, mime) = if transfer == Some("image-read") {
                                            let sz = obj.get("size").and_then(Value::as_u64);
                                            let m = obj
                                                .get("mime")
                                                .and_then(Value::as_str)
                                                .filter(|s| {
                                                    matches!(
                                                        *s,
                                                        "image/png"
                                                            | "image/jpeg"
                                                            | "image/gif"
                                                            | "image/webp"
                                                    )
                                                })
                                                .map(str::to_owned);
                                            if sz.is_some() && m.is_some() { (sz, m) } else { (None, None) }
                                        } else {
                                            (None, None)
                                        };
                                        let delivery = if transfer == Some("image-paste") {
                                            obj.get("delivery")
                                                .cloned()
                                                .and_then(|v| serde_json::from_value::<ImagePasteDelivery>(v).ok())
                                        } else {
                                            None
                                        };
                                        let (file, path) = if transfer == Some("file-commit") && ok {
                                            let p = obj
                                                .get("path")
                                                .and_then(Value::as_str)
                                                .filter(|s| s.len() <= 4096 && is_absolute_machine_path(s))
                                                .map(str::to_owned);
                                            let f = obj
                                                .get("file")
                                                .cloned()
                                                .and_then(|v| serde_json::from_value::<SessionFile>(v).ok());
                                            if p.is_some() && f.is_some() { (f, p) } else { (None, None) }
                                        } else {
                                            (None, None)
                                        };
                                        let reply = ServerMessage::Result {
                                            id: id.to_owned(),
                                            ok,
                                            message: msg,
                                            chunk,
                                            size,
                                            mime,
                                            files,
                                            deliveries,
                                            delivery,
                                            file,
                                            path,
                                        };
                                        if let Ok(txt) = serde_json::to_string(&reply)
                                            && ws_tx.send(Message::Text(txt.into())).await.is_err()
                                        {
                                            break 'main;
                                        }
                                    }
                                    "signal" => {
                                        let Some(id) = obj.get("id").and_then(Value::as_str) else { continue };
                                        let sig_obj = obj.get("signal").and_then(Value::as_object);
                                        let sig_type = sig_obj.and_then(|s| s.get("type")).and_then(Value::as_str).unwrap_or("");
                                        let sig_payload = sig_obj.and_then(|s| s.get("payload")).cloned().unwrap_or(Value::Null);

                                        let mut reply_sig = |ok: bool, msg: Option<&str>| {
                                            let mut body = json!({ "type": "signal-result", "id": id, "ok": ok });
                                            if let Some(m) = msg {
                                                body["message"] = Value::String(m.to_owned());
                                            }
                                            if let Ok(f) = encode_control(&body) {
                                                if started {
                                                    stream_wr.try_write(&f);
                                                } else if pending_bytes + f.len() <= MAX_INPUT_MESSAGE_BYTES && pending_frames.len() < 256 {
                                                    pending_bytes += f.len();
                                                    pending_frames.push(f);
                                                }
                                            }
                                        };

                                        let now = Instant::now();
                                        if sig_until <= now {
                                            sig_count = 0;
                                            sig_until = now + Duration::from_secs(60);
                                        }
                                        sig_count += 1;
                                        if sig_count > 120 {
                                            reply_sig(false, Some("Too many signals from this session. Try again in a minute."));
                                            continue;
                                        }
                                        match validate_signal(sig_type, &sig_payload) {
                                            Ok(clean_payload) => {
                                                let msg = ServerMessage::Signal {
                                                    signal: SignalMessage {
                                                        kind: sig_type.to_owned(),
                                                        payload: clean_payload,
                                                    },
                                                };
                                                if let Ok(txt) = serde_json::to_string(&msg)
                                                    && ws_tx.send(Message::Text(txt.into())).await.is_ok()
                                                {
                                                    reply_sig(true, None);
                                                } else {
                                                    reply_sig(false, Some("The terminal client disconnected."));
                                                    break 'main;
                                                }
                                            }
                                            Err(err_msg) => {
                                                reply_sig(false, Some(err_msg));
                                            }
                                        }
                                    }
                                    "exit" if obj.get("reason").and_then(Value::as_str) == Some("ended") => {
                                        closing_reason = Some((CloseReason::Ended, CLOSED_ENDED.into()));
                                        break 'main;
                                    }
                                    _ => {}
                                }
                            }
                            _ => {}
                        }
                    }
                }
                ws_msg = ws_rx.next() => {
                    let Some(Ok(msg)) = ws_msg else {
                        break 'main;
                    };
                    match msg {
                        Message::Pong(_) => {
                            alive = true;
                        }
                        Message::Ping(p) => {
                            let _ = ws_tx.send(Message::Pong(p)).await;
                        }
                        Message::Close(_) => {
                            break 'main;
                        }
                        Message::Binary(data) => {
                            if !input.allow_message(Instant::now())
                                || data.len() > MAX_INPUT_MESSAGE_BYTES
                                || !input.allow_input(data.len())
                            {
                                let _ = ws_tx.send(Message::Close(Some(CloseFrame { code: 1008, reason: "Input rate exceeded".into() }))).await;
                                break 'main;
                            }
                            if let Ok(f) = encode_frame(FrameKind::Input, &data) {
                                if started {
                                    stream_wr.try_write(&f);
                                } else if pending_bytes + f.len() <= MAX_INPUT_MESSAGE_BYTES && pending_frames.len() < 256 {
                                    pending_bytes += f.len();
                                    pending_frames.push(f);
                                } else {
                                    closing_reason = Some((CloseReason::Unavailable, "Too much input arrived before the terminal was ready.".into()));
                                    break 'main;
                                }
                            }
                        }
                        Message::Text(text) => {
                            if !input.allow_message(Instant::now()) {
                                let _ = ws_tx.send(Message::Close(Some(CloseFrame { code: 1008, reason: "Message rate exceeded".into() }))).await;
                                break 'main;
                            }
                            if text.len() > MAX_INPUT_QUEUE_BYTES {
                                let _ = ws_tx.send(Message::Close(Some(CloseFrame { code: 1008, reason: "Terminal message is too large".into() }))).await;
                                break 'main;
                            }
                            let Ok(client_msg) = serde_json::from_str::<ClientMessage>(&text) else {
                                let _ = ws_tx.send(Message::Close(Some(CloseFrame { code: 1008, reason: "Invalid terminal message".into() }))).await;
                                break 'main;
                            };
                            if let Err(err_msg) = client_msg.validate() {
                                let _ = ws_tx.send(Message::Close(Some(CloseFrame { code: 1008, reason: err_msg.into() }))).await;
                                break 'main;
                            }

                            match &client_msg {
                                ClientMessage::Ack { bytes } => {
                                    let ack = *bytes as usize;
                                    if ack <= unacked {
                                        if ack > 0 {
                                            last_output_progress = Instant::now();
                                        }
                                        unacked = unacked.saturating_sub(ack);
                                        if unacked <= HIGH_WATER_BYTES / 2 && paused {
                                            if let Some((_, ref mut sent_at)) = probe {
                                                *sent_at = Instant::now();
                                            }
                                            paused = false;
                                            stream_rd.resume();
                                        }
                                    }
                                }
                                ClientMessage::Activate { id, token } => {
                                    let ok = started && token.len() <= 8192 && self.activate(&grant, token);
                                    let reply = ServerMessage::Result {
                                        id: id.clone(),
                                        ok,
                                        message: (!ok).then(|| "Could not accept this launch ticket. Use Connect in Outpost again.".into()),
                                        chunk: None,
                                        size: None,
                                        mime: None,
                                        files: None,
                                        deliveries: None,
                                        delivery: None,
                                        file: None,
                                        path: None,
                                    };
                                    if let Ok(t) = serde_json::to_string(&reply)
                                        && ws_tx.send(Message::Text(t.into())).await.is_err()
                                    {
                                        break 'main;
                                    }
                                }
                                ClientMessage::Send { id, data } | ClientMessage::Paste { id, data } => {
                                    if !input.allow_input(data.len()) {
                                        let _ = ws_tx.send(Message::Close(Some(CloseFrame { code: 1008, reason: "Input rate exceeded".into() }))).await;
                                        break 'main;
                                    }
                                    if !started {
                                        let reply = simple_error_result(id, "The terminal is not ready. Your draft is kept.");
                                        if let Ok(t) = serde_json::to_string(&reply) {
                                            let _ = ws_tx.send(Message::Text(t.into())).await;
                                        }
                                        continue;
                                    }
                                    if let Ok(f) = encode_control(&client_msg) {
                                        stream_wr.try_write(&f);
                                    }
                                }
                                ClientMessage::Clear { id } => {
                                    if !started {
                                        let reply = simple_error_result(id, "The terminal is not ready.");
                                        if let Ok(t) = serde_json::to_string(&reply) {
                                            let _ = ws_tx.send(Message::Text(t.into())).await;
                                        }
                                        continue;
                                    }
                                    if let Ok(f) = encode_control(&client_msg) {
                                        stream_wr.try_write(&f);
                                    }
                                }
                                ClientMessage::FileList { id }
                                | ClientMessage::FileRemove { id, .. }
                                | ClientMessage::DeliveryList { id }
                                | ClientMessage::DeliveryDelete { id, .. }
                                | ClientMessage::FileRead { id, .. }
                                | ClientMessage::InlineImageRead { id, .. }
                                | ClientMessage::ImageWrite { id, .. }
                                | ClientMessage::ImagePaste { id, .. }
                                | ClientMessage::FileWrite { id, .. }
                                | ClientMessage::FileCommit { id, .. }
                                | ClientMessage::FileCancel { id, .. } => {
                                    if !started {
                                        let reply = simple_error_result(id, "The terminal is not ready.");
                                        if let Ok(t) = serde_json::to_string(&reply) {
                                            let _ = ws_tx.send(Message::Text(t.into())).await;
                                        }
                                        continue;
                                    }
                                    if transfers.contains_key(id) {
                                        let _ = ws_tx.send(Message::Close(Some(CloseFrame { code: 1008, reason: "Duplicate attachment request ID".into() }))).await;
                                        break 'main;
                                    }
                                    if transfers.len() >= 8 {
                                        let reply = simple_error_result(id, "Too many concurrent attachment requests.");
                                        if let Ok(t) = serde_json::to_string(&reply) {
                                            let _ = ws_tx.send(Message::Text(t.into())).await;
                                        }
                                        continue;
                                    }
                                    transfers.insert(id.clone(), input.start_transfer(&client_msg));
                                    if let Ok(f) = encode_control(&client_msg) {
                                        stream_wr.try_write(&f);
                                    }
                                }
                                ClientMessage::Resize { .. } | ClientMessage::Focus { .. }
                                    if args.attachment == TerminalAttachment::Follow => {}
                                ClientMessage::History { .. } => {
                                    if started && args.window.is_some()
                                        && let Ok(f) = encode_control(&client_msg)
                                        && !stream_wr.try_write(&f)
                                    {
                                        closing_reason = Some((CloseReason::Error, "Could not load terminal history.".into()));
                                        break 'main;
                                    }
                                }
                                ClientMessage::Ping { .. }
                                | ClientMessage::Acknowledge { .. }
                                | ClientMessage::Resize { .. }
                                | ClientMessage::Scrollback { .. }
                                | ClientMessage::Focus { .. }
                                | ClientMessage::Draft { .. }
                                | ClientMessage::DeliverNow => {
                                    if let Ok(f) = encode_control(&client_msg) {
                                        if started {
                                            stream_wr.try_write(&f);
                                        } else if pending_bytes + f.len() <= MAX_INPUT_MESSAGE_BYTES && pending_frames.len() < 256 {
                                            pending_bytes += f.len();
                                            pending_frames.push(f);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // This marker follows the output it covers. Wait for the same
            // low-water point as normal flow control, without pausing input.
            if drain_requested && unacked <= HIGH_WATER_BYTES / 2 {
                let sent = encode_control(&json!({ "type": "output-drain" }))
                    .is_ok_and(|frame| stream_wr.try_write(&frame));
                if !sent {
                    closing_reason = Some((CloseReason::Error, "Could not resume terminal output.".into()));
                    break 'main;
                }
                drain_requested = false;
            }
        }

        stream_wr.end(None);
        if let Some((reason, ref msg)) = closing_reason {
            send_close_split(&mut ws_tx, reason, msg).await;
        }
        if started {
            let problem = closing_reason
                .as_ref()
                .filter(|(r, _)| matches!(r, CloseReason::Error | CloseReason::Unavailable));
            let msg = match problem {
                Some((_, m)) => format!("A terminal disconnected from {session_name}: {m}"),
                None => format!("A terminal disconnected from {session_name}"),
            };
            let mut log = LogInput::info(LogKind::Terminal, "disconnected", msg)
                .level(if problem.is_some() { LogLevel::Warning } else { LogLevel::Info })
                .machine(&machine_id, &machine_name)
                .session(&session_id, &session_name);
            if let Some((reason, _)) = closing_reason {
                let r_str = serde_json::to_value(reason)
                    .ok()
                    .and_then(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_default();
                log = log.detail("reason", LogDetailValue::String(r_str));
            }
            self.activity.record(&grant.owner, log);
        }
    }
}

fn simple_error_result(id: &str, message: &str) -> ServerMessage {
    ServerMessage::Result {
        id: id.to_owned(),
        ok: false,
        message: Some(message.to_owned()),
        chunk: None,
        size: None,
        mime: None,
        files: None,
        deliveries: None,
        delivery: None,
        file: None,
        path: None,
    }
}

fn validate_signal(sig_type: &str, payload: &Value) -> Result<Value, &'static str> {
    match sig_type {
        "open-url" => {
            let url = payload
                .get("url")
                .and_then(Value::as_str)
                .ok_or("open-url requires a url string.")?;
            if !valid_browser_url(url) {
                return Err("Only http:// and https:// URLs can be opened.");
            }
            Ok(json!({ "url": url }))
        }
        "notify" => {
            let title = payload
                .get("title")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.chars().count() <= 200)
                .ok_or("notify requires a title.")?;
            let body = payload
                .get("body")
                .and_then(Value::as_str)
                .filter(|s| s.chars().count() <= 1000);
            let mut out = json!({ "title": title });
            if let Some(b) = body {
                out["body"] = Value::String(b.to_owned());
            }
            Ok(out)
        }
        "files.changed" => Ok(json!({})),
        _ => Err("Outpost does not handle this signal type."),
    }
}

fn parse_scrollback_query(raw: Option<&str>) -> Result<Option<Scrollback>, ()> {
    let Some(raw) = raw else { return Ok(None) };
    if raw == "unlimited" {
        return Ok(Some(Scrollback::Unlimited));
    }
    if raw == "0" || (raw.starts_with(|c: char| ('1'..='9').contains(&c)) && raw.bytes().all(|b| b.is_ascii_digit())) {
        let n = raw.parse::<u32>().map_err(|_| ())?;
        let sb = Scrollback::Lines(n);
        if sb.is_valid() {
            return Ok(Some(sb));
        }
    }
    Err(())
}

async fn send_reject(socket: &mut WebSocket, reason: CloseReason, message: &str) {
    let msg = ServerMessage::Closed { reason, message: message.to_owned() };
    if let Ok(txt) = serde_json::to_string(&msg) {
        let _ = socket.send(Message::Text(txt.into())).await;
    }
    let r = serde_json::to_value(reason)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let _ = socket
        .send(Message::Close(Some(CloseFrame { code: 1000, reason: r.into() })))
        .await;
}

async fn send_close_split(
    ws_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    reason: CloseReason,
    message: &str,
) {
    let msg = ServerMessage::Closed { reason, message: message.to_owned() };
    if let Ok(txt) = serde_json::to_string(&msg) {
        let _ = ws_tx.send(Message::Text(txt.into())).await;
    }
    let r = serde_json::to_value(reason)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default();
    let _ = ws_tx
        .send(Message::Close(Some(CloseFrame { code: 1000, reason: r.into() })))
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_viewers_always_receive_the_full_live_stream() {
        use crate::auth::GrantScope;
        let direct = GrantScope(None);
        let gateway = GrantScope(Some(Owner::gateway("user".into(), "server", "login")));
        let mut query = TerminalQuery::default();
        assert_eq!(query.window(&direct), None);
        assert_eq!(query.window(&gateway), None);
        query.windowed = Some("1".into());
        assert_eq!(query.window(&direct), Some(TerminalWindow::Adaptive));
        assert_eq!(query.window(&gateway), Some(TerminalWindow::Lossless));
    }

    #[test]
    fn attachment_requires_an_explicit_mode_and_matching_dimensions() {
        let parse = |mode: &str, cols: Option<&str>, rows: Option<&str>| {
            TerminalQuery {
                mode: Some(mode.into()),
                cols: cols.map(str::to_owned),
                rows: rows.map(str::to_owned),
                ..Default::default()
            }.attachment()
        };
        assert_eq!(parse("follow", None, None), Some(TerminalAttachment::Follow));
        assert_eq!(parse("control", Some("120"), Some("40")),
                   Some(TerminalAttachment::Control { cols: 120, rows: 40 }));
        assert_eq!(parse("unknown", None, None), None);
        assert_eq!(parse("follow", Some("1"), None), None);
        assert_eq!(parse("control", None, Some("24")), None);
        assert_eq!(parse("control", Some("65537"), Some("24")), None);
        assert_eq!(parse("control", Some("0"), Some("0")), None);
    }

    fn read_at(offset: u64) -> ClientMessage {
        ClientMessage::FileRead { id: "read".into(), file: "a".repeat(32), offset }
    }

    #[test]
    fn file_read_offsets_are_independent_of_upload_limits() {
        let last = (10u64 << 30) - TERMINAL_FILE_CHUNK as u64;
        assert!(read_at(last).validate().is_ok());
        assert!(read_at(last + 1).validate().is_err());
        assert!(read_at(1 << 53).validate().is_err());
    }

    #[test]
    fn fast_download_and_upload_leave_room_for_terminal_input() {
        let now = Instant::now();
        let mut input = InputWindow::new(now);
        let chunk = "A".repeat(CHUNK_BASE64_LEN);
        let step = TERMINAL_FILE_CHUNK as u64;
        for i in 0..400 {
            assert!(input.allow_message(now));
            let request = input.start_transfer(&read_at(i * step));
            input.finish_transfer(request, true, Some(&chunk));

            assert!(input.allow_message(now));
            let request = input.start_transfer(&ClientMessage::FileWrite {
                id: "write".into(),
                transfer: "upload".into(),
                name: "sample.bin".into(),
                size: 400 * step,
                offset: i * step,
                chunk: chunk.clone(),
            });
            input.finish_transfer(request, true, None);
        }
        assert_eq!(input.messages, 2);
        assert!(input.allow_message(now));
        assert!(input.allow_input(1));
    }

    #[test]
    fn failed_short_or_late_reads_do_not_replenish_the_message_budget() {
        let now = Instant::now();
        let mut input = InputWindow::new(now);
        let read = read_at(TERMINAL_FILE_CHUNK as u64);
        let chunk = "A".repeat(CHUNK_BASE64_LEN);
        assert!(input.allow_message(now));
        let late = input.start_transfer(&read);
        let next = now + Duration::from_secs(1);
        for (ok, result) in [
            (false, Some(chunk.as_str())),
            (true, None),
            (true, Some("")),
            (true, Some("AA==")),
        ] {
            assert!(input.allow_message(next));
            let request = input.start_transfer(&read);
            input.finish_transfer(request, ok, result);
        }
        input.finish_transfer(late, true, Some(&chunk));
        for _ in 4..300 {
            assert!(input.allow_message(next));
        }
        assert!(!input.allow_message(next));
        assert!(input.allow_input(1024 * 1024));
        assert!(!input.allow_input(1));
        assert!(input.allow_message(next + Duration::from_secs(1)));
        assert!(input.allow_input(1));
    }
}
