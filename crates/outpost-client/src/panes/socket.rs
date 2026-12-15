//! A pane's connection to its terminal (shared/terminal/socket.ts): the WebSocket
//! attempts and their reconnect policy, acknowledgements and backpressure, the
//! health probe, coalesced input and resizes, and requests with their results.
use super::{
    Answer, Guard, Input, Pane, Request, StartPolicy,
    protocol::{
        CloseReason, ConnectionState, MAX_INPUT_MESSAGE, MAX_INPUT_QUEUE, MAX_MESSAGE, PROTOCOL_VERSION,
        REQUEST_TIMEOUT, Reply, Server, parse_server, policy, random, uuid,
    },
    rendering::Done,
};
use crate::{
    ServiceError,
    types::{DesktopLaunch, Scrollback},
};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, oneshot},
    task::AbortHandle,
    time::Instant,
};
use tokio_tungstenite::tungstenite::{
    Message,
    client::IntoClientRequest,
    http::{HeaderValue, header::ORIGIN},
    protocol::WebSocketConfig,
};

// Leading-edge coalescing keeps the worst-case frame rate (input <= 100/s, resize
// <= 40/s, ack <= 100/s) under the server's 300 messages a second, without
// delaying ordinary typing.
const INPUT_COALESCE: Duration = Duration::from_millis(10);
const RESIZE_COALESCE: Duration = Duration::from_millis(25);
/// Acknowledgements wait this long to be batched, unless this many bytes are due.
const ACK_DELAY: Duration = Duration::from_millis(20);
const ACK_BATCH: usize = 64 * 1024;
/// One paste may carry this much input.
const MAX_PASTE: usize = 1024 * 1024;
/// A closing WebSocket waits this long for its close handshake.
const CLOSE_GRACE: Duration = Duration::from_secs(5);

const NOT_CONNECTED: &str = "The terminal is not connected. Your draft is kept.";

/// What a WebSocket attempt reports to its pane.
#[derive(Debug)]
pub enum WireEvent {
    Opened,
    Text(String),
    Binary(Bytes),
    Rejected(CloseReason, &'static str),
    /// The close code (1006 when the connection failed) and reason.
    Closed(u16, String),
}

/// One WebSocket attempt and what is tied to it.
struct Wire {
    id: u64,
    frames: mpsc::UnboundedSender<Message>,
    /// Bytes queued for the server and not yet written (`bufferedAmount`).
    buffered: Arc<AtomicUsize>,
    open: bool,
    task: AbortHandle,
    requested_scrollback: Option<Scrollback>,
    acknowledged: usize,
    last_ack: Option<Instant>,
    ack_at: Option<Instant>,
    last_restore_at: Instant,
    attach_at: Option<Instant>,
}

struct Probe {
    id: String,
    deadline: Instant,
}

/// A connection's state (`TerminalSocket`): it reconnects with the resume token after
/// drops; an ended session needs an explicit reconnect.
pub struct Socket {
    origin: String,
    token: String,
    scrollback: Option<Scrollback>,
    attempts: u32,
    retry_at: Option<Instant>,
    stopped: bool,
    waiting_for_size: bool,
    started: bool,
    start: StartPolicy,
    ready: bool,
    ready_at: Option<Instant>,
    received_at: Instant,
    requested_size: Option<(u16, u16)>,
    pending_resize: Option<(u16, u16)>,
    resize_at: Option<Instant>,
    last_resize_at: Option<Instant>,
    input: Vec<u8>,
    input_at: Option<Instant>,
    last_input_at: Option<Instant>,
    active: bool,
    drafting: bool,
    heartbeat_at: Option<Instant>,
    probe: Option<Probe>,
    /// An image paste in flight, aborted when the attempt ends.
    pub image: Option<(u64, super::Abort)>,
    pending: HashMap<String, oneshot::Sender<Result<Reply, ServiceError>>>,
    wire: Option<Wire>,
}

/// An instant no timer reaches.
pub fn far_future() -> Instant {
    Instant::now() + Duration::from_secs(86_400 * 365)
}

/// The answer to a request, within `timeout` of sending it.
pub async fn answer(
    answer: oneshot::Receiver<Result<Reply, ServiceError>>,
    timeout: Duration,
) -> Result<Reply, ServiceError> {
    match tokio::time::timeout(timeout, answer).await {
        Err(_) => {
            Err(ServiceError::new("Outpost did not confirm in time. Check the terminal before retrying."))
        }
        Ok(Err(_)) => Err(ServiceError::new("The terminal closed.")),
        Ok(Ok(result)) => result,
    }
}

impl Socket {
    pub fn new(launch: &DesktopLaunch, start: StartPolicy) -> Self {
        Self {
            origin: launch
                .gateway
                .as_ref()
                .map_or(&launch.session.server, |route| &route.origin)
                .clone(),
            token: launch.token.clone(),
            scrollback: None,
            attempts: 0,
            retry_at: None,
            stopped: false,
            waiting_for_size: false,
            started: false,
            start,
            ready: false,
            ready_at: None,
            received_at: Instant::now(),
            requested_size: None,
            pending_resize: None,
            resize_at: None,
            last_resize_at: None,
            input: Vec::new(),
            input_at: None,
            last_input_at: None,
            active: false,
            drafting: false,
            heartbeat_at: None,
            probe: None,
            image: None,
            pending: HashMap::new(),
            wire: None,
        }
    }

    pub fn connected(&self) -> bool {
        self.ready && self.wire.as_ref().is_some_and(|wire| wire.open)
    }

    /// The attempt this connection is connected with.
    pub fn connected_attempt(&self) -> Option<u64> {
        self.wire.as_ref().filter(|_| self.connected()).map(|wire| wire.id)
    }

    /// When the next timer is due.
    pub fn next_deadline(&self) -> Option<Instant> {
        let wire = self.wire.as_ref();
        [
            self.retry_at,
            wire.and_then(|w| w.ack_at),
            wire.and_then(|w| w.attach_at),
            self.heartbeat_at,
            self.probe.as_ref().map(|p| p.deadline),
            self.input_at,
            self.resize_at,
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn fail_pending(&mut self, message: &str) {
        for (_, reply) in self.pending.drain() {
            let _ = reply.send(Err(ServiceError::new(message)));
        }
    }
}

/// How long ago something happened; "long ago" when it never did.
fn since(at: Option<Instant>) -> Duration {
    at.map_or(Duration::MAX, |at| at.elapsed())
}

impl Pane {
    pub(super) fn load_history(&mut self, lines: u32) {
        if self.host.windowed_history() && self.socket.connected() {
            self.send(json!({ "type": "history", "lines": lines }));
        }
    }

    pub(super) fn set_scrollback(&mut self, lines: Scrollback) {
        if self.socket.scrollback == Some(lines) {
            return;
        }
        self.socket.scrollback = Some(lines);
        if self.socket.connected() {
            self.send(json!({ "type": "scrollback", "lines": lines }));
        }
    }

    /// Start an attempt, once the pane has a size to ask for.
    pub(super) fn open(&mut self) {
        if self.socket.stopped {
            return;
        }
        self.socket.started = true;
        self.socket.waiting_for_size = self.size.is_none();
        if self.socket.waiting_for_size {
            return;
        }
        self.socket.retry_at = None;
        self.detach();
        self.on_activity(None);
        // Consume start permission only after sizing. A dropped connection may
        // have missed the exit notification and must never restart the tool.
        let start = std::mem::take(&mut self.socket.start);
        let Some(url) = self.terminal_url(start) else {
            return self.fail("Invalid URL".into());
        };
        let id = self.next_serial();
        let (frames, outgoing) = mpsc::unbounded_channel();
        let buffered = Arc::new(AtomicUsize::new(0));
        let task = tokio::spawn(run_wire(
            url,
            self.socket.origin.clone(),
            self.launch.gateway.as_ref().map(|route| route.headers.clone()),
            id,
            self.inbox.clone(),
            outgoing,
            buffered.clone(),
        ));
        let now = Instant::now();
        self.socket.received_at = now;
        self.socket.ready = false;
        self.socket.requested_size = None;
        let requested = self.socket.scrollback;
        self.rendering.begin();
        self.socket.wire = Some(Wire {
            id,
            frames,
            buffered,
            open: false,
            task: task.abort_handle(),
            requested_scrollback: requested,
            acknowledged: 0,
            last_ack: None,
            ack_at: None,
            last_restore_at: now,
            attach_at: Some(now + policy::CLIENT_ATTACH),
        });
        let state = match self.socket.attempts {
            0 => ConnectionState::Connecting,
            attempt => ConnectionState::Reconnecting { attempt, message: "Reconnecting…".into() },
        };
        self.on_state(state);
    }

    fn terminal_url(&self, start: StartPolicy) -> Option<String> {
        let mut url = url::Url::parse(&self.socket.origin).ok()?.join("/api/terminal").ok()?;
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme).ok()?;
        {
            let mut query = url.query_pairs_mut();
            query.clear().append_pair("token", &self.socket.token);
            if self.host.windowed_history() {
                query.append_pair("windowed", "1");
            }
            match self.socket.scrollback {
                Some(Scrollback::Lines(lines)) => {
                    query.append_pair("scrollback", &lines.to_string());
                }
                Some(Scrollback::Unlimited) => {
                    query.append_pair("scrollback", "unlimited");
                }
                None => {}
            }
            query
                .append_pair("protocol", &PROTOCOL_VERSION.to_string())
                .append_pair("start", if start == StartPolicy::StartIfStopped { "1" } else { "0" });
            let (cols, rows) = self.size?;
            query
                .append_pair("mode", "control")
                .append_pair("cols", &cols.to_string())
                .append_pair("rows", &rows.to_string());
        }
        Some(url.into())
    }

    fn is_attempt(&self, attempt: u64) -> bool {
        self.socket.wire.as_ref().is_some_and(|wire| wire.id == attempt)
    }

    /// End an attempt once, without waiting for a stuck close handshake. Transient
    /// failures keep retrying; backoff, not a retry limit, bounds the load.
    fn lost(&mut self, attempt: u64, reason: CloseReason, message: String) {
        if !self.is_attempt(attempt) {
            return;
        }
        self.detach();
        self.on_activity(None);
        self.socket.fail_pending(
            "The connection closed before Outpost confirmed it. Check the terminal before retrying.",
        );
        if self.socket.stopped {
            return;
        }
        if reason != CloseReason::Error {
            self.socket.stopped = true;
            self.on_state(ConnectionState::Closed { reason, message });
            return;
        }
        self.socket.attempts += 1;
        let attempt = self.socket.attempts;
        self.on_state(ConnectionState::Reconnecting { attempt, message });
        // Spread recovery across clients when a server or network comes back.
        let delay = policy::RETRY_MAX.min(Duration::from_millis(500) * 2u32.pow(attempt.min(6)));
        self.socket.retry_at = Some(Instant::now() + delay.mul_f64(0.5 + random() / 2.0));
    }

    fn detach(&mut self) {
        if let Some((_, abort)) = &self.socket.image {
            abort.abort(
                "The terminal disconnected before confirming image paste. Check the draft before retrying.",
            );
        }
        let socket = &mut self.socket;
        socket.heartbeat_at = None;
        socket.input_at = None;
        socket.input.clear();
        socket.last_input_at = None;
        socket.resize_at = None;
        socket.pending_resize = None;
        socket.last_resize_at = None;
        socket.probe = None;
        socket.ready = false;
        // An open attempt closes once its frames end; a handshake is abandoned.
        if let Some(wire) = socket.wire.take()
            && !wire.open
        {
            wire.task.abort();
        }
    }

    /// A suspended computer may still think its old socket is open: probe before
    /// replacing a healthy connection.
    pub(super) fn resume(&mut self) {
        if !self.socket.started || self.socket.stopped {
            return;
        }
        let Some(wire) = &self.socket.wire else {
            return self.open();
        };
        if !self.socket.connected() {
            // Keep an attachment that is making progress. A handshake left behind by
            // sleep or network loss should not hold recovery to the attach deadline.
            let grace = if wire.open { policy::HEARTBEAT } else { policy::WAKE_PROBE };
            if self.socket.received_at.elapsed() >= grace {
                let attempt = wire.id;
                self.unresponsive(attempt);
                self.open();
            }
            return;
        }
        self.check(policy::WAKE_PROBE);
    }

    fn schedule_probe(&mut self) {
        self.socket.heartbeat_at = Some(Instant::now() + policy::HEARTBEAT);
    }

    /// Ping, unless a ping is out; a wake may shorten its deadline, never extend it.
    fn check(&mut self, timeout: Duration) {
        if !self.socket.connected() {
            return;
        }
        self.socket.heartbeat_at = None;
        let deadline = Instant::now() + timeout;
        match &mut self.socket.probe {
            Some(probe) => probe.deadline = probe.deadline.min(deadline),
            None => {
                let id = uuid();
                self.socket.probe = Some(Probe { id: id.clone(), deadline });
                self.send(json!({ "type": "ping", "id": id }));
            }
        }
    }

    fn unresponsive(&mut self, attempt: u64) {
        self.lost(attempt, CloseReason::Error, "The remote terminal service stopped responding.".into());
    }

    /// Close the connection for good, saying why.
    pub(super) fn fail(&mut self, message: String) {
        self.close_socket();
        self.on_state(ConnectionState::Closed { reason: CloseReason::Error, message });
    }

    pub(super) fn close_socket(&mut self) {
        self.socket.stopped = true;
        self.socket.retry_at = None;
        self.on_activity(None);
        self.socket.fail_pending("The terminal closed.");
        self.detach();
    }

    /// Queue a frame for the server, counting it until it is written.
    fn transmit(&mut self, frame: Message) {
        if let Some(wire) = &self.socket.wire {
            wire.buffered.fetch_add(frame.len(), Ordering::SeqCst);
            let _ = wire.frames.send(frame);
        }
    }

    fn send(&mut self, message: Value) {
        // Keep typed input and ordered commands in order, without letting background
        // acks and pings break up a burst of input.
        if !matches!(message["type"].as_str(), Some("ack" | "ping")) {
            self.flush_input();
        }
        let data = message.to_string();
        if self.can_send(data.len()) {
            self.transmit(Message::text(data));
        }
    }

    fn can_send(&mut self, bytes: usize) -> bool {
        let Some(wire) = self.socket.wire.as_ref().filter(|wire| wire.open) else {
            return false;
        };
        if bytes + wire.buffered.load(Ordering::SeqCst) > MAX_INPUT_QUEUE {
            let message = "Terminal input is backed up. Check the terminal before reconnecting; unsent input is not retried.";
            self.fail(message.into());
            return false;
        }
        true
    }

    fn send_input_bytes(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(MAX_INPUT_MESSAGE) {
            self.transmit(Message::binary(chunk.to_vec()));
        }
        self.socket.last_input_at = Some(Instant::now());
    }

    fn flush_input(&mut self) {
        self.socket.input_at = None;
        if self.socket.input.is_empty() {
            return;
        }
        let input = std::mem::take(&mut self.socket.input);
        if self.socket.connected() && self.can_send(input.len()) {
            self.send_input_bytes(&input);
        }
    }

    fn flush_resize(&mut self) {
        self.socket.resize_at = None;
        let Some(next) = self.socket.pending_resize.take() else {
            return;
        };
        if !self.socket.connected() || self.socket.requested_size == Some(next) {
            return;
        }
        self.socket.requested_size = Some(next);
        self.socket.last_resize_at = Some(Instant::now());
        self.send(json!({ "type": "resize", "cols": next.0, "rows": next.1 }));
    }

    /// Typed or pasted input for the session.
    pub(super) fn send_input(&mut self, bytes: &[u8]) {
        if !self.socket.connected() || bytes.is_empty() {
            return;
        }
        if bytes.len() > MAX_PASTE {
            return self.fail(
                "Terminal input is limited to 1 MiB at a time. Reconnect and paste smaller sections.".into(),
            );
        }
        if !self.can_send(self.socket.input.len() + bytes.len()) {
            return;
        }
        let elapsed = since(self.socket.last_input_at);
        if self.socket.input.is_empty() && elapsed >= INPUT_COALESCE {
            return self.send_input_bytes(bytes);
        }
        self.socket.input.extend_from_slice(bytes);
        let wait = INPUT_COALESCE.saturating_sub(elapsed).max(Duration::from_millis(1));
        self.socket.input_at.get_or_insert(Instant::now() + wait);
    }

    pub(super) fn resize(&mut self, size: (u16, u16)) {
        if self.socket.waiting_for_size {
            return self.open();
        }
        if !self.socket.connected() || self.socket.pending_resize.or(self.socket.requested_size) == Some(size)
        {
            return;
        }
        let elapsed = since(self.socket.last_resize_at);
        if self.socket.resize_at.is_none() && elapsed >= RESIZE_COALESCE {
            // Track requests, not rendered geometry: the machine's answer may still be
            // on its way when the person resizes back to an earlier size.
            self.socket.requested_size = Some(size);
            self.socket.last_resize_at = Some(Instant::now());
            return self.send(json!({ "type": "resize", "cols": size.0, "rows": size.1 }));
        }
        self.socket.pending_resize = Some(size);
        let wait = RESIZE_COALESCE.saturating_sub(elapsed).max(Duration::from_millis(1));
        self.socket.resize_at.get_or_insert(Instant::now() + wait);
    }

    pub(super) fn draft(&mut self, active: bool) {
        if self.socket.drafting == active {
            return;
        }
        self.socket.drafting = active;
        if self.socket.connected() {
            self.send(json!({ "type": "draft", "active": active }));
        }
    }

    pub(super) fn deliver_now(&mut self) {
        if self.socket.connected() {
            self.send(json!({ "type": "deliver-now" }));
        }
    }

    pub(super) fn set_active(&mut self, active: bool) {
        if self.socket.active == active {
            return;
        }
        self.socket.active = active;
        if !self.socket.connected() {
            return;
        }
        // Store this viewer's latest size before claiming control of the terminal.
        if let Some(size) = self.size {
            self.resize(size);
        }
        self.flush_resize();
        self.send(json!({ "type": "focus", "active": active }));
    }

    /// Send a request now (`id` is added); the answer comes within the request timeout.
    pub(super) fn request(&mut self, message: Value, guard: Option<Guard>) -> Answer {
        let (reply, answer) = oneshot::channel();
        self.send_request(message, guard, reply);
        Box::pin(self::answer(answer, REQUEST_TIMEOUT))
    }

    fn send_request(
        &mut self,
        mut message: Value,
        guard: Option<Guard>,
        reply: oneshot::Sender<Result<Reply, ServiceError>>,
    ) {
        let refusal = match guard {
            Some(guard) if self.socket.connected_attempt() != Some(guard.attempt) => Some(guard.error),
            _ if !self.socket.connected() => Some(NOT_CONNECTED),
            _ => None,
        };
        if let Some(refusal) = refusal {
            let _ = reply.send(Err(ServiceError::new(refusal)));
            return;
        }
        let id = uuid();
        message["id"] = id.clone().into();
        self.socket.pending.retain(|_, waiting| !waiting.is_closed());
        self.socket.pending.insert(id, reply);
        self.send(message);
    }

    /// A request from work outside the pane's task, for the connection it started on.
    pub(super) fn forwarded(&mut self, request: Request) {
        if request.connection != self.connection {
            let refusal = request.guard.map_or(NOT_CONNECTED, |guard| guard.error);
            let _ = request.reply.send(Err(ServiceError::new(refusal)));
            return;
        }
        self.send_request(request.message, request.guard, request.reply);
    }

    pub(super) fn timers(&mut self) {
        loop {
            let now = Instant::now();
            let due = |at: Option<Instant>| at.is_some_and(|at| at <= now);
            let wire = self.socket.wire.as_ref();
            if due(self.socket.retry_at) {
                self.socket.retry_at = None;
                self.open();
            } else if let Some(wire) = wire.filter(|w| due(w.attach_at)) {
                let deadline = wire.last_restore_at + policy::CLIENT_ATTACH;
                if deadline > now {
                    self.socket.wire.as_mut().expect("a wire").attach_at = Some(deadline);
                } else {
                    let attempt = wire.id;
                    self.lost(
                        attempt,
                        CloseReason::Error,
                        "The terminal did not become ready in time.".into(),
                    );
                }
            } else if wire.is_some_and(|w| due(w.ack_at)) {
                self.acknowledge_bytes();
            } else if due(self.socket.heartbeat_at) {
                self.socket.heartbeat_at = None;
                self.check(policy::PROBE);
            } else if let Some(wire) = wire.filter(|_| due(self.socket.probe.as_ref().map(|p| p.deadline))) {
                let attempt = wire.id;
                self.unresponsive(attempt);
            } else if due(self.socket.input_at) {
                self.flush_input();
            } else if due(self.socket.resize_at) {
                self.flush_resize();
            } else {
                return;
            }
        }
    }

    fn acknowledge_bytes(&mut self) {
        let Some(wire) = self.socket.wire.as_mut() else {
            return;
        };
        wire.ack_at = None;
        let bytes = std::mem::take(&mut wire.acknowledged);
        wire.last_ack = Some(Instant::now());
        if wire.open && bytes > 0 {
            self.send(json!({ "type": "ack", "bytes": bytes }));
        }
    }

    /// The pane has shown `length` bytes of what the attempt received.
    pub(super) fn rendered(&mut self, attempt: u64, length: usize) {
        let Some(wire) = self.socket.wire.as_mut().filter(|w| w.id == attempt && w.open) else {
            return;
        };
        wire.acknowledged += length;
        // A full history checkpoint has thousands of parts. Batch their acks with
        // live output so restoring cannot trip the server's message rate limit.
        if wire.acknowledged >= ACK_BATCH && since(wire.last_ack) >= Duration::from_millis(10) {
            self.acknowledge_bytes();
        } else {
            wire.ack_at.get_or_insert(Instant::now() + ACK_DELAY);
        }
    }

    /// The server is ready and the pane shows its checkpoint.
    pub(super) fn ready(&mut self, attempt: u64) {
        let Some(wire) = self.socket.wire.as_mut().filter(|w| w.id == attempt && w.open) else {
            return;
        };
        if self.socket.ready {
            return self.fail("Outpost sent duplicate terminal readiness.".into());
        }
        wire.attach_at = None;
        let requested = wire.requested_scrollback;
        self.socket.ready = true;
        if let Some(lines) = self.socket.scrollback.filter(|lines| Some(*lines) != requested) {
            self.send(json!({ "type": "scrollback", "lines": lines }));
        }
        self.socket.ready_at = Some(Instant::now());
        self.schedule_probe();
        self.on_state(ConnectionState::Connected);
        if let Some(size) = self.size {
            self.resize(size);
        }
        self.send(json!({ "type": "focus", "active": self.socket.active }));
        if self.socket.drafting {
            self.send(json!({ "type": "draft", "active": true }));
        }
    }

    pub(super) fn wire(&mut self, attempt: u64, event: WireEvent) {
        if !self.is_attempt(attempt) {
            return;
        }
        match event {
            WireEvent::Opened => {
                if let Some(wire) = self.socket.wire.as_mut() {
                    wire.open = true;
                }
            }
            WireEvent::Binary(bytes) => {
                self.socket.received_at = Instant::now();
                let done = Done::Rendered { attempt, length: bytes.len() };
                if let Err(reason) = self.rendering.output(bytes, done) {
                    self.fail(reason);
                }
            }
            WireEvent::Text(text) => {
                self.socket.received_at = Instant::now();
                self.text(attempt, &text);
            }
            WireEvent::Rejected(reason, message) => self.lost(attempt, reason, message.into()),
            WireEvent::Closed(code, reason) => {
                let (reason, message) = if code == 1008 {
                    let message =
                        if reason.is_empty() { "Terminal input was rejected.".into() } else { reason };
                    (CloseReason::Unavailable, message)
                } else {
                    (CloseReason::Error, "The connection to Outpost was lost.".into())
                };
                self.lost(attempt, reason, message);
            }
        }
    }

    fn text(&mut self, attempt: u64, text: &str) {
        let Some(message) = parse_server(text) else {
            return self.fail(
                "Outpost sent an invalid terminal message. Reload this terminal before reconnecting.".into(),
            );
        };
        match message {
            Server::Hello(hello) => {
                self.socket.token = hello.resume.clone();
                self.on_hello(hello);
            }
            Server::Restore(part) => {
                if let Some(wire) = self.socket.wire.as_mut() {
                    wire.last_restore_at = self.socket.received_at;
                }
                match self
                    .rendering
                    .restore_checkpoint(
                        part,
                        Done::Rendered { attempt, length: text.len() },
                        self.host.windowed_history(),
                    )
                {
                    Ok(Some(done)) => self.done(done),
                    Ok(None) => {}
                    Err(reason) => self.fail(reason),
                }
            }
            Server::Geometry { cols, rows } => {
                if let Err(reason) =
                    self.rendering
                        .geometry(cols, rows, Done::Rendered { attempt, length: text.len() })
                {
                    self.fail(reason);
                }
            }
            Server::Clear => {
                if let Err(reason) =
                    self.rendering
                        .clear(Done::Rendered { attempt, length: text.len() })
                {
                    self.fail(reason);
                }
            }
            Server::Ready => {
                if let Err(reason) = self.rendering.flush(Done::Ready { attempt }) {
                    self.fail(reason);
                }
            }
            Server::Activity(activity) => self.on_activity(Some(activity)),
            Server::Deliveries { waiting, reason } => self.on_deliveries(waiting, reason),
            Server::Result(id, reply) => {
                if self.socket.probe.as_ref().is_some_and(|probe| probe.id == id) {
                    if !reply.ok {
                        return self.unresponsive(attempt);
                    }
                    self.socket.probe = None;
                    if since(self.socket.ready_at) >= policy::STABLE {
                        self.socket.attempts = 0;
                    }
                    return self.schedule_probe();
                }
                if let Some(waiting) = self.socket.pending.remove(&id) {
                    let _ = waiting.send(Ok(reply));
                }
            }
            Server::Signal(kind, payload) => self.on_signal(&kind, &payload),
            Server::Closed(reason, message) => self.lost(attempt, reason, message),
            Server::Other => {}
        }
    }
}

/// One WebSocket attempt: connect, then carry frames both ways until either side ends.
async fn run_wire(
    url: String,
    origin: String,
    gateway: Option<reqwest::header::HeaderMap>,
    attempt: u64,
    inbox: mpsc::UnboundedSender<Input>,
    mut frames: mpsc::UnboundedReceiver<Message>,
    buffered: Arc<AtomicUsize>,
) {
    let report = |event| {
        let _ = inbox.send(Input::Wire(attempt, event));
    };
    let Ok(mut request) = url.into_client_request() else {
        return report(WireEvent::Closed(1006, String::new()));
    };
    let routed = gateway.is_some();
    if let Some(headers) = gateway {
        request.headers_mut().extend(headers);
    }
    if let Ok(origin) = HeaderValue::from_str(&origin) {
        request.headers_mut().insert(ORIGIN, origin);
    }
    let config =
        WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    // A redirect is a failed upgrade: it is never followed. Disable Nagle so
    // interactive keystrokes do not stall on Windows's 200ms delayed ACK.
    let socket = match tokio_tungstenite::connect_async_with_config(request, Some(config), true).await {
        Ok((socket, _)) => socket,
        // A retry with the same login and policy revision cannot fix an
        // admission rejection. Keep retrying transient failures, including 503.
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) if routed => {
            let event = match response.status().as_u16() {
                401 => WireEvent::Rejected(CloseReason::Expired, "Sign in to the Gateway again."),
                403 | 412 => WireEvent::Rejected(
                    CloseReason::Unavailable,
                    "Refresh your server list and review Gateway access.",
                ),
                426 => WireEvent::Rejected(CloseReason::Outdated, "Update Outpost before reconnecting."),
                _ => WireEvent::Closed(1006, String::new()),
            };
            return report(event);
        }
        Err(_) => return report(WireEvent::Closed(1006, String::new())),
    };
    report(WireEvent::Opened);
    let (mut sink, mut stream) = socket.split();
    let write = async {
        while let Some(frame) = frames.recv().await {
            let length = frame.len();
            if sink.send(frame).await.is_err() {
                // The reader reports how the connection ended.
                return std::future::pending().await;
            }
            buffered.fetch_sub(length, Ordering::SeqCst);
        }
        // The pane let go of this attempt.
        let _ = tokio::time::timeout(CLOSE_GRACE, sink.close()).await;
    };
    let read = async {
        let mut closed = (1006, String::new());
        while let Some(Ok(message)) = stream.next().await {
            match message {
                Message::Text(text) => report(WireEvent::Text(text.as_str().to_owned())),
                Message::Binary(bytes) => report(WireEvent::Binary(bytes)),
                Message::Close(Some(frame)) => closed = (frame.code.into(), frame.reason.as_str().to_owned()),
                Message::Close(None) => closed = (1005, String::new()),
                Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
        closed
    };
    tokio::select! {
        () = write => {}
        (code, reason) = read => report(WireEvent::Closed(code, reason)),
    }
}
