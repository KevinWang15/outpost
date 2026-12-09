//! Shared multiplexed `ChatLink` to one session's `chat-serve` (or `TerminalChat`) host on a machine.
//! Mirrors `ChatJournal`, fans out `LinkEvent`s to all viewers & `ChatHub`, correlates requests
//! with ambiguity-safe `unknown` reporting, probes liveness, retries transient errors, and
//! auto-disposes after 60s idle.

use crate::machines::{close_info_into_result, MachineStreamWriter};
use crate::sessions::{SessionClient, TargetContext};
use outpost_protocol::activity::ActivityState;
use outpost_protocol::chat::{
    ChatEntry, ChatHostMessage, ChatHostRequest, ChatHostState, ChatInfo, ChatJournal,
    ChatJournalSnapshot, LinkState, CHAT_HOST_PROTOCOL_VERSION,
};
use outpost_protocol::frame::{encode_control, FrameDecoder, FrameKind};
use outpost_protocol::terminal::PROBE_TIMEOUT_MS;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const UNANSWERED: &str = "The chat did not confirm this. Check before retrying.";
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
const RETRY_DELAYS_MS: [u64; 5] = [1_000, 2_000, 5_000, 10_000, 30_000];

#[derive(Debug, Clone)]
pub enum LinkEvent {
    Journal,
    Entry(Box<ChatEntry>),
    Info(Box<ChatInfo>),
    Link { state: LinkState, message: Option<String> },
}

#[derive(Debug, Clone)]
pub struct LinkResult {
    pub ok: bool,
    pub message: Option<String>,
    pub data: Option<Value>,
    pub unknown: bool,
}

type OnSentCallback = Box<dyn FnOnce(String) + Send>;

struct PendingRequest {
    request: ChatHostRequest,
    sent_instance: Option<String>,
    on_sent: Option<OnSentCallback>,
    reply: oneshot::Sender<LinkResult>,
}

struct LinkInner {
    journal: ChatJournal,
    info: Option<ChatInfo>,
    state: LinkState,
    message: Option<String>,
    instance: Option<String>,
    writer: Option<MachineStreamWriter>,
    stream_cancel: Option<CancellationToken>,
    stream_gen: u64,
    holds: HashSet<String>,
    listeners: usize,
    pending: HashMap<String, PendingRequest>,
    failures: usize,
    disposed: bool,
    idle_gen: u64,
    retry_cancel: Option<CancellationToken>,
}

pub type LinkChangedHook = Arc<dyn Fn(&Arc<ChatLink>, LinkEvent) + Send + Sync>;
pub type LinkDisposedHook = Arc<dyn Fn(&Arc<ChatLink>) + Send + Sync>;

pub struct ChatLink {
    pub key: String,
    ctx: TargetContext,
    session_id: String,
    sessions: SessionClient,
    probe_timeout: Duration,
    on_changed: LinkChangedHook,
    on_disposed: LinkDisposedHook,
    events_tx: broadcast::Sender<LinkEvent>,
    inner: Mutex<LinkInner>,
}

pub struct LinkSubscription {
    link: Arc<ChatLink>,
    pub rx: broadcast::Receiver<LinkEvent>,
}

impl Drop for LinkSubscription {
    fn drop(&mut self) {
        let mut g = self.link.inner.lock();
        g.listeners = g.listeners.saturating_sub(1);
        drop(g);
        self.link.schedule_idle();
    }
}

impl ChatLink {
    pub fn new(
        key: String,
        ctx: TargetContext,
        session_id: String,
        probe_timeout: Option<Duration>,
        on_changed: LinkChangedHook,
        on_disposed: LinkDisposedHook,
    ) -> Arc<Self> {
        let (events_tx, _) = broadcast::channel(512);
        Arc::new(Self {
            key,
            ctx,
            session_id,
            sessions: SessionClient,
            probe_timeout: probe_timeout.unwrap_or_else(|| Duration::from_millis(PROBE_TIMEOUT_MS)),
            on_changed,
            on_disposed,
            events_tx,
            inner: Mutex::new(LinkInner {
                journal: ChatJournal::default(),
                info: None,
                state: LinkState::Starting,
                message: None,
                instance: None,
                writer: None,
                stream_cancel: None,
                stream_gen: 0,
                holds: HashSet::new(),
                listeners: 0,
                pending: HashMap::new(),
                failures: 0,
                disposed: false,
                idle_gen: 0,
                retry_cancel: None,
            }),
        })
    }

    pub fn state(&self) -> LinkState {
        self.inner.lock().state
    }

    pub fn message(&self) -> Option<String> {
        self.inner.lock().message.clone()
    }

    pub fn info(&self) -> Option<ChatInfo> {
        self.inner.lock().info.clone()
    }

    pub fn instance(&self) -> Option<String> {
        self.inner.lock().instance.clone()
    }

    pub fn journal_snapshot(&self) -> ChatJournalSnapshot {
        self.inner.lock().journal.snapshot()
    }

    pub fn journal_entries(&self) -> Vec<ChatEntry> {
        self.inner.lock().journal.entries().iter().cloned().collect()
    }

    pub fn subscribe(self: &Arc<Self>) -> LinkSubscription {
        let rx = self.events_tx.subscribe();
        {
            let mut g = self.inner.lock();
            g.listeners += 1;
            g.idle_gen += 1;
        }
        LinkSubscription { link: self.clone(), rx }
    }

    pub fn hold(self: &Arc<Self>, reason: &str) {
        let mut g = self.inner.lock();
        g.holds.insert(reason.to_owned());
        g.idle_gen += 1;
    }

    pub fn release(self: &Arc<Self>, reason: &str) {
        {
            let mut g = self.inner.lock();
            g.holds.remove(reason);
        }
        self.schedule_idle();
    }

    fn is_needed(g: &LinkInner) -> bool {
        let busy = g.info.as_ref().is_some_and(|i| {
            matches!(i.activity.state, ActivityState::Working | ActivityState::Waiting)
                || i.state == ChatHostState::Starting
        });
        g.listeners > 0 || !g.holds.is_empty() || busy
    }

    fn schedule_idle(self: &Arc<Self>) {
        let generation = {
            let mut g = self.inner.lock();
            g.idle_gen += 1;
            if g.disposed || Self::is_needed(&g) {
                return;
            }
            g.idle_gen
        };
        let this = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(IDLE_TIMEOUT).await;
            let should_dispose = {
                let g = this.inner.lock();
                !g.disposed && g.idle_gen == generation && !Self::is_needed(&g)
            };
            if should_dispose {
                this.dispose();
            }
        });
    }

    pub fn ensure(self: &Arc<Self>, start: bool) {
        let (stream_gen, cancel) = {
            let mut g = self.inner.lock();
            if g.disposed {
                return;
            }
            if g.stream_cancel.is_some()
                && !matches!(g.state, LinkState::Stopped | LinkState::Unavailable)
            {
                return;
            }
            if let Some(rc) = g.retry_cancel.take() {
                rc.cancel();
            }
            g.stream_gen += 1;
            let generation = g.stream_gen;
            let cancel = CancellationToken::new();
            g.stream_cancel = Some(cancel.clone());
            g.state = LinkState::Starting;
            g.message = None;
            (generation, cancel)
        };
        self.emit(LinkEvent::Link { state: LinkState::Starting, message: None });

        let this = self.clone();
        tokio::spawn(async move {
            this.run_stream(stream_gen, start, cancel).await;
        });
    }

    async fn run_stream(
        self: &Arc<Self>,
        stream_gen: u64,
        start: bool,
        cancel: CancellationToken,
    ) {
        let opened = tokio::select! {
            _ = cancel.cancelled() => return,
            res = self.sessions.chat_attach(&self.ctx, &self.session_id, start) => res,
        };
        let stream = match opened {
            Ok(s) => s,
            Err(err) => {
                self.handle_closed(stream_gen, err.message, Some(err.status.as_u16()));
                return;
            }
        };

        let (mut rd, wr, mut close_rx) = stream.split();
        {
            let mut g = self.inner.lock();
            if g.disposed || g.stream_gen != stream_gen {
                wr.end(None);
                return;
            }
            g.writer = Some(wr.clone());
        }

        if let Ok(frame) = encode_control(&ChatHostRequest::Hello {
            protocol: CHAT_HOST_PROTOCOL_VERSION,
        }) {
            wr.try_write(&frame);
        }

        let mut decoder = FrameDecoder::new();
        let mut heard = Instant::now();
        let mut probe_id: Option<String> = None;
        let tick_ms = (self.probe_timeout.as_millis() as u64 / 6).max(50);
        let mut watch = tokio::time::interval(Duration::from_millis(tick_ms));
        watch.tick().await;

        let close_reason: (String, Option<u16>) = loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    wr.end(None);
                    return;
                }
                _ = watch.tick() => {
                    let quiet = heard.elapsed();
                    let is_live = self.inner.lock().state == LinkState::Live;
                    if !is_live {
                        if quiet > self.probe_timeout * 2 {
                            wr.end(None);
                            break ("The chat did not start in time.".into(), None);
                        }
                    } else if quiet > self.probe_timeout {
                        wr.end(None);
                        break ("The chat stopped responding.".into(), None);
                    } else if quiet > self.probe_timeout / 2 && probe_id.is_none() {
                        let pid = Uuid::new_v4().to_string();
                        probe_id = Some(pid.clone());
                        if let Ok(f) = encode_control(&ChatHostRequest::Ping { id: pid }) {
                            wr.try_write(&f);
                        }
                    }
                }
                info = &mut close_rx => {
                    let (msg, status) = match info {
                        Ok(ci) => match close_info_into_result(ci) {
                            Err(e) => (e.message, Some(e.status.as_u16())),
                            Ok(_) => ("The connection to the chat was lost.".into(), None),
                        },
                        Err(_) => ("The connection to the chat was lost.".into(), None),
                    };
                    break (msg, status);
                }
                chunk = rd.recv() => {
                    let Some(bytes) = chunk else {
                        break ("The connection to the chat was lost.".into(), None);
                    };
                    heard = Instant::now();
                    let frames = match decoder.feed(&bytes) {
                        Ok(f) => f,
                        Err(_) => {
                            wr.end(None);
                            break ("The machine sent an invalid chat stream.".into(), Some(502));
                        }
                    };
                    let mut fatal: Option<(String, Option<u16>)> = None;
                    for f in frames {
                        if f.kind != FrameKind::Control {
                            fatal = Some(("The machine sent an invalid chat stream.".into(), Some(502)));
                            break;
                        }
                        let msg: ChatHostMessage = match serde_json::from_slice(&f.payload) {
                            Ok(m) => m,
                            Err(_) => {
                                fatal = Some(("The machine sent an invalid chat stream.".into(), Some(502)));
                                break;
                            }
                        };
                        let is_live = self.inner.lock().state == LinkState::Live;
                        let bad_handshake = match &msg {
                            ChatHostMessage::Welcome { protocol, .. } => {
                                *protocol != CHAT_HOST_PROTOCOL_VERSION
                            }
                            _ => !is_live,
                        };
                        if bad_handshake {
                            let err_msg = match msg {
                                ChatHostMessage::Error { message } => message,
                                _ => "Invalid chat handshake. Install the current Outpost machine service and restart this chat.".into(),
                            };
                            fatal = Some((err_msg, Some(409)));
                            break;
                        }
                        if let ChatHostMessage::Result { ref id, .. } = msg
                            && probe_id.as_deref() == Some(id.as_str())
                        {
                            probe_id = None;
                            continue;
                        }
                        if !self.handle_message(stream_gen, msg) {
                            fatal = Some(("Reconnecting for fresh journal snapshot.".into(), None));
                            break;
                        }
                    }
                    if let Some(f) = fatal {
                        wr.end(None);
                        break f;
                    }
                }
            }
        };

        self.handle_closed(stream_gen, close_reason.0, close_reason.1);
    }

    fn handle_message(self: &Arc<Self>, stream_gen: u64, msg: ChatHostMessage) -> bool {
        match msg {
            ChatHostMessage::Welcome { instance, info, journal, .. } => {
                let to_send: Vec<(ChatHostRequest, Option<OnSentCallback>, String)> = {
                    let mut g = self.inner.lock();
                    if g.disposed || g.stream_gen != stream_gen {
                        return false;
                    }
                    g.failures = 0;
                    g.journal.load(journal);
                    g.info = Some(info);
                    g.instance = Some(instance.clone());
                    g.state = LinkState::Live;
                    g.message = None;
                    let mut out = Vec::new();
                    for p in g.pending.values_mut() {
                        if p.sent_instance.is_none() {
                            p.sent_instance = Some(instance.clone());
                            out.push((p.request.clone(), p.on_sent.take(), instance.clone()));
                        }
                    }
                    out
                };
                self.emit(LinkEvent::Link { state: LinkState::Live, message: None });
                self.emit(LinkEvent::Journal);
                let writer = self.inner.lock().writer.clone();
                if let Some(wr) = writer {
                    for (req, on_sent, inst) in to_send {
                        if let Ok(f) = encode_control(&req) {
                            wr.try_write(&f);
                        }
                        if let Some(cb) = on_sent {
                            cb(inst);
                        }
                    }
                }
                true
            }
            ChatHostMessage::Entry { entry } => {
                let accepted = {
                    let mut g = self.inner.lock();
                    if g.disposed || g.stream_gen != stream_gen {
                        return false;
                    }
                    g.journal.accept(entry.clone())
                };
                if !accepted {
                    return false;
                }
                self.emit(LinkEvent::Entry(Box::new(entry)));
                true
            }
            ChatHostMessage::Info { info } => {
                {
                    let mut g = self.inner.lock();
                    if g.disposed || g.stream_gen != stream_gen {
                        return false;
                    }
                    g.info = Some(info.clone());
                }
                self.emit(LinkEvent::Info(Box::new(info)));
                self.schedule_idle();
                true
            }
            ChatHostMessage::Result { id, ok, message, data } => {
                let pending = self.inner.lock().pending.remove(&id);
                if let Some(p) = pending {
                    let _ = p.reply.send(LinkResult { ok, message, data, unknown: false });
                }
                true
            }
            ChatHostMessage::Error { message } => {
                self.inner.lock().message = Some(message);
                true
            }
            ChatHostMessage::Status(_) => true,
        }
    }

    fn handle_closed(self: &Arc<Self>, stream_gen: u64, message: String, status: Option<u16>) {
        let (state_change, retry_delay_ms, settle_list) = {
            let mut g = self.inner.lock();
            if g.disposed || g.stream_gen != stream_gen {
                return;
            }
            g.writer = None;
            g.stream_cancel = None;

            let mut settle_list: Vec<(oneshot::Sender<LinkResult>, LinkResult)> = Vec::new();
            let sent_ids: Vec<String> = g
                .pending
                .iter()
                .filter(|(_, p)| p.sent_instance.is_some())
                .map(|(k, _)| k.clone())
                .collect();
            for id in sent_ids {
                if let Some(p) = g.pending.remove(&id) {
                    settle_list.push((
                        p.reply,
                        LinkResult {
                            ok: false,
                            message: Some(UNANSWERED.into()),
                            data: None,
                            unknown: true,
                        },
                    ));
                }
            }

            let ended = g
                .info
                .as_ref()
                .is_some_and(|i| matches!(i.state, ChatHostState::Exited | ChatHostState::Failed));
            let (next_state, next_msg, retry_ms) = if status == Some(410) || ended {
                let msg = g
                    .info
                    .as_ref()
                    .and_then(|i| i.error.clone())
                    .or_else(|| if status == Some(410) { Some(message) } else { None });
                (LinkState::Stopped, msg, None)
            } else if let Some(st) = status
                && (400..500).contains(&st)
                && st != 408
                && st != 429
            {
                (LinkState::Unavailable, g.message.clone().or(Some(message)), None)
            } else if Self::is_needed(&g) {
                let delay = RETRY_DELAYS_MS[g.failures.min(RETRY_DELAYS_MS.len() - 1)];
                g.failures += 1;
                (LinkState::Starting, Some(message), Some(delay))
            } else {
                (LinkState::Stopped, None, None)
            };

            let changed = g.state != next_state || g.message != next_msg;
            g.state = next_state;
            g.message = next_msg.clone();

            if matches!(next_state, LinkState::Stopped | LinkState::Unavailable) {
                let fail_msg = g
                    .message
                    .clone()
                    .unwrap_or_else(|| "The session is not running in chat. Start it first.".into());
                for (_, p) in g.pending.drain() {
                    settle_list.push((
                        p.reply,
                        LinkResult {
                            ok: false,
                            message: Some(fail_msg.clone()),
                            data: None,
                            unknown: false,
                        },
                    ));
                }
            }
            (
                if changed { Some((next_state, next_msg)) } else { None },
                retry_ms,
                settle_list,
            )
        };

        for (tx, res) in settle_list {
            let _ = tx.send(res);
        }
        if let Some((st, msg)) = state_change {
            self.emit(LinkEvent::Link { state: st, message: msg });
        }
        if let Some(delay) = retry_delay_ms {
            let rc = CancellationToken::new();
            self.inner.lock().retry_cancel = Some(rc.clone());
            let this = self.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = rc.cancelled() => {}
                    _ = tokio::time::sleep(Duration::from_millis(delay)) => {
                        this.ensure(false);
                    }
                }
            });
        }
        self.schedule_idle();
    }

    pub async fn request(
        self: &Arc<Self>,
        request: ChatHostRequest,
        req_id: String,
        timeout: Duration,
        on_sent: Option<OnSentCallback>,
    ) -> LinkResult {
        let (tx, rx) = oneshot::channel::<LinkResult>();
        let immediate_send: Option<(MachineStreamWriter, String, Option<OnSentCallback>)> = {
            let mut g = self.inner.lock();
            if g.disposed || matches!(g.state, LinkState::Stopped | LinkState::Unavailable) {
                return LinkResult {
                    ok: false,
                    message: Some(
                        g.message
                            .clone()
                            .unwrap_or_else(|| "The session is not running in chat. Start it first.".into()),
                    ),
                    data: None,
                    unknown: false,
                };
            }
            if g.state == LinkState::Live
                && let (Some(wr), Some(inst)) = (g.writer.clone(), g.instance.clone())
            {
                g.pending.insert(
                    req_id.clone(),
                    PendingRequest {
                        request: request.clone(),
                        sent_instance: Some(inst.clone()),
                        on_sent: None,
                        reply: tx,
                    },
                );
                Some((wr, inst, on_sent))
            } else {
                g.pending.insert(
                    req_id.clone(),
                    PendingRequest {
                        request: request.clone(),
                        sent_instance: None,
                        on_sent,
                        reply: tx,
                    },
                );
                None
            }
        };

        if let Some((wr, inst, cb)) = immediate_send {
            if let Ok(f) = encode_control(&request) {
                wr.try_write(&f);
            }
            if let Some(cb) = cb {
                cb(inst);
            }
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => LinkResult {
                ok: false,
                message: Some("The chat closed.".into()),
                data: None,
                unknown: false,
            },
            Err(_) => {
                let removed = self.inner.lock().pending.remove(&req_id);
                let was_sent = removed.is_some_and(|p| p.sent_instance.is_some());
                LinkResult {
                    ok: false,
                    message: Some(if was_sent {
                        UNANSWERED.into()
                    } else {
                        "The chat did not start in time.".into()
                    }),
                    data: None,
                    unknown: was_sent,
                }
            }
        }
    }

    pub fn dispose(self: &Arc<Self>) {
        let settle_list = {
            let mut g = self.inner.lock();
            if g.disposed {
                return;
            }
            g.disposed = true;
            g.idle_gen += 1;
            if let Some(sc) = g.stream_cancel.take() {
                sc.cancel();
            }
            if let Some(rc) = g.retry_cancel.take() {
                rc.cancel();
            }
            if let Some(wr) = g.writer.take() {
                wr.end(None);
            }
            let mut out = Vec::new();
            for (_, p) in g.pending.drain() {
                let was_sent = p.sent_instance.is_some();
                out.push((
                    p.reply,
                    LinkResult {
                        ok: false,
                        message: Some(if was_sent {
                            UNANSWERED.into()
                        } else {
                            "The chat closed.".into()
                        }),
                        data: None,
                        unknown: was_sent,
                    },
                ));
            }
            out
        };
        for (tx, res) in settle_list {
            let _ = tx.send(res);
        }
        (self.on_disposed)(self);
    }

    fn emit(self: &Arc<Self>, event: LinkEvent) {
        (self.on_changed)(self, event.clone());
        let _ = self.events_tx.send(event);
    }
}
