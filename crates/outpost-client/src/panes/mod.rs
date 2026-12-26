//! Outpost session panes: each attaches one session's terminal over the server's
//! terminal WebSocket, restores its screen from the machine's checkpoint, and
//! carries input, resizes, messages, images, uploads and session files. Desktop
//! and mobile share this implementation. The web client uses shared/terminal/socket.ts.
//!
//! Each pane is a task that owns its connection and takes, in order, the commands
//! for it, the frames of its WebSocket and the answers to work it started. Work
//! that waits on the server (a message, a file, an upload) runs outside the task
//! and reaches the connection through a [`Link`].
mod activity;
#[cfg(test)]
mod conformance;
mod files;
mod protocol;
mod rendering;
mod socket;
#[cfg(test)]
mod tests;

pub use protocol::{PreviewKind, preview_kind_of, preview_limit_of, valid_terminal_token};

use super::{
    Outbox, ServiceError, ServiceEvent,
    types::{BoxFuture, DesktopLaunch, PaneHost, RecentEntry, Scrollback, SessionRef},
};
use activity::{Acknowledge, Activity};
use bytes::Bytes;
use files::{Abort, FileCache};
use protocol::{
    CloseReason, ConnectionState, Hello, Reply, SessionActivity, browser_url, terminal_size,
    valid_terminal_size,
};
use rendering::{Done, Rendering};
use serde::Deserialize;
use serde_json::{Value, json};
use socket::{Socket, WireEvent};
use std::{
    collections::BTreeMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use web_time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};
use crate::runtime::{self, AbortHandle};

/// What a command still has to do once the pane has taken it.
type Work = BoxFuture<Result<(), ServiceError>>;
/// The server's answer to a request.
type Answer = BoxFuture<Result<Reply, ServiceError>>;

fn done() -> Work {
    Box::pin(std::future::ready(Ok(())))
}

fn failed(error: impl Into<String>) -> Work {
    Box::pin(std::future::ready(Err(ServiceError::new(error))))
}

/// What other tasks see of a pane: whether it is open, and its connection.
#[derive(Default)]
struct Shared {
    open: AtomicBool,
    connection: AtomicU64,
}

impl Shared {
    fn open(&self) -> bool {
        self.open.load(Ordering::SeqCst)
    }
    fn current(&self, connection: u64) -> bool {
        self.open() && self.connection.load(Ordering::SeqCst) == connection
    }
}

/// A pane's events: the pane's ID goes first, and nothing goes once it closed.
#[derive(Clone)]
struct Events {
    pane: u64,
    outbox: Outbox,
    shared: Arc<Shared>,
}

impl Events {
    fn send(&self, event: ServiceEvent) {
        if self.shared.open() {
            self.outbox.send(event);
        }
    }
    fn emit(&self, event: &str, payload: Value) {
        if self.shared.open() {
            self.emit_always(event, payload);
        }
    }
    fn emit_always(&self, event: &str, payload: Value) {
        let mut message = json!({ "pane": self.pane });
        if let (Some(message), Value::Object(fields)) = (message.as_object_mut(), payload) {
            message.extend(fields);
        }
        self.outbox.emit(event, message);
    }
}

/// A request only for one attempt of the connection, failing with `error` otherwise.
#[derive(Clone, Copy)]
struct Guard {
    attempt: u64,
    error: &'static str,
}

struct Request {
    connection: u64,
    message: Value,
    guard: Option<Guard>,
    reply: oneshot::Sender<Result<Reply, ServiceError>>,
}

/// What a pane's task takes, in order.
enum Input {
    Command(Command, oneshot::Sender<Work>),
    PtyBytes(Bytes),
    Ack(u64),
    Resize(u16, u16),
    PasteImage {
        data: Bytes,
        mime: String,
        mode: Option<String>,
        reply: oneshot::Sender<Work>,
    },
    /// Open its session again with a fresh launch from the same or a renewed login.
    Attach(DesktopLaunch, StartPolicy, oneshot::Sender<Work>),
    Scrollback(Scrollback),
    Reconnect { start: StartPolicy },
    Close,
    Wire(u64, WireEvent),
    Request(Request),
    /// The connection's current attempt, if it is connected.
    Attempt(u64, oneshot::Sender<Option<u64>>),
    Launched(u64, StartPolicy, Result<DesktopLaunch, ServiceError>),
    Acknowledged(u64, Acknowledge, Result<(), String>),
    /// An image paste of a connection ended.
    ImagePasted(u64, u64),
    /// An upload of dropped files ended.
    Uploaded(u64),
}

/// A pane's connection, as work outside the pane's task reaches it.
#[derive(Clone)]
struct Link {
    connection: u64,
    inbox: mpsc::UnboundedSender<Input>,
    events: Events,
}

impl Link {
    /// Whether the pane is open with this connection.
    fn current(&self) -> bool {
        self.events.shared.current(self.connection)
    }
    fn send(&self, event: ServiceEvent) {
        self.events.send(event);
    }
    fn send_if_current(&self, event: ServiceEvent) {
        if self.current() {
            self.events.send(event);
        }
    }
    fn emit(&self, event: &str, payload: Value) {
        self.events.emit(event, payload);
    }
    fn emit_if_current(&self, event: &str, payload: Value) {
        if self.current() {
            self.events.emit(event, payload);
        }
    }

    /// Send a request now; the answer is awaited later.
    fn request(&self, message: Value, guard: Option<Guard>, timeout: Duration) -> Answer {
        let (reply, answer) = oneshot::channel();
        let request = Request { connection: self.connection, message, guard, reply };
        let _ = self.inbox.send(Input::Request(request));
        Box::pin(socket::answer(answer, timeout))
    }

    /// The attempt the connection is connected with, if it is.
    async fn attempt(&self) -> Option<u64> {
        let (reply, attempt) = oneshot::channel();
        self.inbox.send(Input::Attempt(self.connection, reply)).ok()?;
        attempt.await.ok().flatten()
    }
}

/// A pane command.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum Command {
    Ack { seq: u64 },
    Resize { cols: Value, rows: Value },
    History { lines: u32 },
    Focus { active: bool },
    Observe {},
    Resume {},
    Reconnect { start: StartPolicy },
    Draft { active: bool },
    Submit {
        text: String,
        #[serde(default)]
        bracketed: bool,
    },
    Clear {},
    Deliver {},
    Deliveries {
        #[serde(default)]
        seq: Option<u64>,
    },
    DeleteDelivery {
        key: String,
    },
    Files {},
    Preview { file: Value },
    InlineImage { id: Value },
    SaveFile { file: Value, path: String },
    DeleteFile { file: Value },
    DeleteFiles { files: Option<Value> },
    Upload { files: Vec<String> },
    CancelUpload {},
}

/// An open pane, as the registry knows it.
struct Entry {
    key: String,
    session: SessionRef,
    inbox: mpsc::UnboundedSender<Input>,
    shared: Arc<Shared>,
}

impl Entry {
    fn close(&self) {
        self.shared.open.store(false, Ordering::SeqCst);
        let _ = self.inbox.send(Input::Close);
    }
}

/// Permission for one connection attempt. A retry always attaches to a running process.
#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StartPolicy {
    #[default]
    AttachOnly,
    StartIfStopped,
}

/// The live remote terminal panes of every window.
pub struct Panes {
    outbox: Outbox,
    host: Arc<dyn PaneHost>,
    panes: Mutex<BTreeMap<u64, Entry>>,
}

impl Panes {
    pub fn new(outbox: Outbox, host: Arc<dyn PaneHost>) -> Arc<Self> {
        Arc::new(Self { outbox, host, panes: Mutex::new(BTreeMap::new()) })
    }

    fn registry(&self) -> std::sync::MutexGuard<'_, BTreeMap<u64, Entry>> {
        self.panes.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The session a pane shows.
    pub fn session(&self, pane: u64) -> Result<SessionRef, ServiceError> {
        self.registry()
            .get(&pane)
            .map(|entry| entry.session.clone())
            .ok_or_else(|| ServiceError::new("This pane is no longer open."))
    }

    /// Attach the pane's session again with a fresh launch.
    pub fn reconnect(&self, pane: u64, start: StartPolicy) {
        if let Some(entry) = self.registry().get(&pane) {
            let _ = entry.inbox.send(Input::Reconnect { start });
        }
    }

    pub fn set_scrollback(&self, scrollback: Scrollback) {
        for entry in self.registry().values() {
            let _ = entry.inbox.send(Input::Scrollback(scrollback));
        }
    }

    /// Quitting: close every pane's connection.
    pub fn close_all(&self) {
        for entry in std::mem::take(&mut *self.registry()).into_values() {
            entry.close();
        }
    }

    /// An account signed out: close its panes, keeping those `keep` accepts.
    pub fn remove_account(&self, keep: &(dyn Fn(&SessionRef) -> bool + Send + Sync)) {
        let sessions: Vec<(u64, SessionRef)> =
            self.registry().iter().map(|(id, entry)| (*id, entry.session.clone())).collect();
        for (id, session) in sessions {
            if keep(&session) {
                continue;
            }
            if let Some(entry) = self.registry().remove(&id) {
                entry.close();
                self.outbox.emit("paneRemoved", json!({ "pane": id }));
            }
        }
    }

    /// Whether a pane shows the session with this key.
    pub fn is_open(&self, key: &str) -> bool {
        self.registry().values().any(|entry| entry.key == key)
    }

    /// Open a pane for a launch, in `window`, or rebuilding `slot` of a reopened tab.
    /// A session a pane already shows keeps that pane, and its live connection when
    /// the launch comes from the same login.
    pub async fn attach(
        &self,
        launch: DesktopLaunch,
        start: StartPolicy,
        window: Option<u64>,
        slot: Option<u64>,
    ) -> Result<(), ServiceError> {
        if self.outbox.closing() || !self.host.owns_session(&launch.session) {
            return Ok(());
        }
        let key = launch.session.key();
        let (tool, scrollback) = (self.host.known_tool(&key), self.host.scrollback());
        let existing = {
            let mut panes = self.registry();
            match panes.iter().find(|(_, entry)| entry.key == key) {
                Some((id, entry)) => (*id, entry.inbox.clone(), entry.shared.clone()),
                None => {
                    let id = self.outbox.next_id();
                    let (inbox, received) = mpsc::unbounded_channel();
                    let shared =
                        Arc::new(Shared { open: AtomicBool::new(true), connection: AtomicU64::new(0) });
                    let session = launch.session.clone();
                    let mut opened = json!({
                        "pane": id,
                        "title": launch.title,
                        "server": launch.session.server,
                        "sessionKey": key,
                        "pendingPrompts": launch.pending_prompts,
                    });
                    if let Some(window) = window {
                        opened["window"] = window.into();
                    }
                    if let Some(tool) = tool {
                        opened["tool"] = tool.into();
                    }
                    if let Some(slot) = slot {
                        opened["slot"] = slot.into();
                    }
                    let events = Events { pane: id, outbox: self.outbox.clone(), shared: shared.clone() };
                    let mut pane = Pane::new(
                        events,
                        self.host.clone(),
                        key.clone(),
                        launch,
                        inbox.clone(),
                        start,
                    );
                    panes.insert(id, Entry { key, session, inbox, shared });
                    self.outbox.emit("opened", opened);
                    pane.set_scrollback(scrollback);
                    pane.open();
                    runtime::spawn(pane.run(received));
                    return Ok(());
                }
            }
        };
        let (pane, inbox, shared) = existing;
        if let Some(slot) = slot {
            let mut reopened = json!({ "slot": slot });
            if let Some(window) = window {
                reopened["window"] = window.into();
            }
            self.outbox.emit("reopened", reopened);
        }
        let (reply, work) = oneshot::channel();
        if inbox.send(Input::Attach(launch, start, reply)).is_ok()
            && let Ok(work) = work.await
        {
            work.await?;
        }
        if shared.open() {
            self.outbox.emit("select", json!({ "pane": pane }));
        }
        Ok(())
    }

    /// Fast typed binary terminal input (zero JSON/base64).
    pub fn handle_input(&self, pane: u64, data: Bytes) -> BoxFuture<Result<(), ServiceError>> {
        if let Some(inbox) = self.registry().get(&pane).map(|entry| entry.inbox.clone()) {
            let _ = inbox.send(Input::PtyBytes(data));
        }
        done()
    }

    /// Fast typed barrier acknowledgement (zero JSON).
    pub fn handle_ack(&self, pane: u64, seq: u64) -> BoxFuture<Result<(), ServiceError>> {
        if let Some(inbox) = self.registry().get(&pane).map(|entry| entry.inbox.clone()) {
            let _ = inbox.send(Input::Ack(seq));
        }
        done()
    }

    /// Fast typed pane resize (zero JSON).
    pub fn handle_resize(&self, pane: u64, cols: u16, rows: u16) -> BoxFuture<Result<(), ServiceError>> {
        if let Some(inbox) = self.registry().get(&pane).map(|entry| entry.inbox.clone()) {
            let _ = inbox.send(Input::Resize(cols, rows));
        }
        done()
    }

    /// Fast typed image paste carrying raw bytes (zero base64).
    pub fn handle_image(
        &self,
        pane: u64,
        data: Bytes,
        mime: String,
        mode: Option<String>,
    ) -> BoxFuture<Result<(), ServiceError>> {
        let Some(inbox) = self.registry().get(&pane).map(|entry| entry.inbox.clone()) else {
            return done();
        };
        let (reply, work) = oneshot::channel();
        let _ = inbox.send(Input::PasteImage { data, mime, mode, reply });
        Box::pin(async move {
            match work.await {
                Ok(work) => work.await,
                Err(_) => Ok(()),
            }
        })
    }

    /// A JSON pane command, applied in the order commands arrive. The
    /// future ends when it is done, with its failure, for the error window.
    pub fn handle(&self, command: Value) -> BoxFuture<Result<(), ServiceError>> {
        let Some(pane) = command["pane"].as_u64() else {
            return done();
        };
        if command["op"] == "close" {
            if let Some(entry) = self.registry().remove(&pane) {
                entry.close();
            }
            return done();
        }
        let Some(inbox) = self.registry().get(&pane).map(|entry| entry.inbox.clone()) else {
            return done();
        };
        let Ok(command) = serde_json::from_value::<Command>(command) else {
            return failed("The Outpost app sent an invalid pane command.");
        };
        let (reply, work) = oneshot::channel();
        let _ = inbox.send(Input::Command(command, reply));
        Box::pin(async move {
            match work.await {
                Ok(work) => work.await,
                Err(_) => Ok(()),
            }
        })
    }
}

/// One pane's attachment to its session, with the
/// connection it has now: its socket, rendering, activity and file cache.
struct Pane {
    events: Events,
    host: Arc<dyn PaneHost>,
    inbox: mpsc::UnboundedSender<Input>,
    key: String,
    launch: DesktopLaunch,
    focused: bool,
    drafting: bool,
    size: Option<(u16, u16)>,
    reconnecting: Option<(u64, AbortHandle)>,
    /// Files dropped on the pane, being uploaded to its machine.
    upload: Option<(u64, Abort)>,
    /// Numbers reconnects, uploads, image pastes and socket attempts.
    serial: u64,
    connection: u64,
    socket: Socket,
    rendering: Rendering,
    activity: Activity,
    files: Arc<FileCache>,
}

impl Pane {
    fn new(
        events: Events,
        host: Arc<dyn PaneHost>,
        key: String,
        launch: DesktopLaunch,
        inbox: mpsc::UnboundedSender<Input>,
        start: StartPolicy,
    ) -> Self {
        let link = Link { connection: 1, inbox: inbox.clone(), events: events.clone() };
        events.shared.connection.store(1, Ordering::SeqCst);
        Self {
            socket: Socket::new(&launch, start),
            rendering: Rendering::new(events.clone()),
            activity: Activity::default(),
            files: FileCache::new(link),
            events,
            host,
            inbox,
            key,
            launch,
            focused: false,
            drafting: false,
            size: None,
            reconnecting: None,
            upload: None,
            serial: 0,
            connection: 1,
        }
    }

    fn emit(&self, event: &str, payload: Value) {
        self.events.emit(event, payload);
    }

    fn link(&self) -> Link {
        Link { connection: self.connection, inbox: self.inbox.clone(), events: self.events.clone() }
    }

    fn next_serial(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }

    async fn run(mut self, mut inbox: mpsc::UnboundedReceiver<Input>) {
        loop {
            let wake = self.socket.next_deadline();
            let input = tokio::select! {
                input = inbox.recv() => input,
                () = runtime::sleep_until(wake.unwrap_or_else(socket::far_future)), if wake.is_some() => {
                    self.timers();
                    continue;
                }
            };
            match input {
                None | Some(Input::Close) => break,
                Some(input) => self.input(input),
            }
        }
        self.close();
    }

    fn input(&mut self, input: Input) {
        match input {
            Input::Command(command, reply) => {
                let work = self.command(command);
                let _ = reply.send(work);
            }
            Input::PtyBytes(bytes) => self.send_input(&bytes),
            Input::Ack(seq) => {
                if let Some(done) = self.rendering.ack(seq) {
                    self.done(done);
                }
            }
            Input::Resize(cols, rows) => {
                if valid_terminal_size(cols, rows) {
                    self.size = Some((cols, rows));
                    self.resize((cols, rows));
                }
            }
            Input::PasteImage { data, mime, mode, reply } => {
                let work = self.paste_image(data, mime, mode);
                let _ = reply.send(work);
            }
            Input::Attach(launch, start, reply) => {
                let work = self.attach(launch, start);
                let _ = reply.send(work);
            }
            Input::Scrollback(scrollback) => self.set_scrollback(scrollback),
            Input::Reconnect { start } => self.reconnect(start),
            Input::Wire(attempt, event) => self.wire(attempt, event),
            Input::Request(request) => self.forwarded(request),
            Input::Attempt(connection, reply) => {
                let _ = reply.send(self.socket.connected_attempt().filter(|_| connection == self.connection));
            }
            Input::Launched(serial, start, result) => self.launched(serial, start, result),
            Input::Acknowledged(connection, ack, result) => {
                if connection == self.connection
                    && let Some(notice) = self.activity.acknowledged(ack, result)
                {
                    self.emit("error", json!({ "message": notice }));
                }
            }
            Input::ImagePasted(connection, serial) => {
                if connection == self.connection
                    && self.socket.image.as_ref().is_some_and(|(s, _)| *s == serial)
                {
                    self.socket.image = None;
                }
            }
            Input::Uploaded(serial) => {
                if self.upload.as_ref().is_some_and(|(s, _)| *s == serial) {
                    self.upload = None;
                }
            }
            Input::Close => unreachable!("the pane's task ends on Close"),
        }
    }

    fn command(&mut self, command: Command) -> Work {
        match command {
            Command::Ack { seq } => {
                if let Some(done) = self.rendering.ack(seq) {
                    self.done(done);
                }
            }
            Command::Resize { cols, rows } => {
                if let Some(size) = terminal_size(&cols, &rows) {
                    self.size = Some(size);
                    self.resize(size);
                }
            }
            Command::History { lines } => self.load_history(lines),
            Command::Focus { active } => {
                self.focused = active;
                self.set_active(active);
                let ack = self.activity.set_active(active && self.socket.connected());
                self.acknowledge(ack);
            }
            Command::Observe {} => {
                let ack = self.activity.acknowledge();
                self.acknowledge(ack);
            }
            Command::Resume {} => self.resume(),
            Command::Reconnect { start } => self.reconnect(start),
            Command::Draft { active } => {
                self.drafting = active;
                self.draft(active);
            }
            Command::Submit { text, bracketed } => {
                // The wire's send operation writes exactly these bytes. Keep the
                // original editor text for confirmation, including its line endings.
                let mut data = outpost_protocol::terminal::paste_input(&text, bracketed);
                if !data.ends_with('\r') {
                    data.push('\r');
                }
                if data.len() > outpost_protocol::terminal::MAX_INPUT_MESSAGE_BYTES {
                    return failed("Messages must be 64 KiB or smaller. Your draft is kept.");
                }
                let answer = self.request(json!({ "type": "send", "data": data }), None);
                let link = self.link();
                return Box::pin(async move {
                    answer.await?.check("")?;
                    link.emit_if_current("submitted", json!({ "text": text }));
                    Ok(())
                });
            }
            Command::Clear {} => {
                let answer = self.request(json!({ "type": "clear" }), None);
                return Box::pin(async move { answer.await?.check("").map(drop) });
            }
            Command::Deliver {} => self.deliver_now(),
            Command::Deliveries { seq } => {
                let answer = self.request(json!({ "type": "delivery-list" }), None);
                let link = self.link();
                return Box::pin(async move {
                    let parsed = answer.await.and_then(|reply| {
                        let reply = reply.check("Could not load pending messages.")?;
                        let list = reply
                            .deliveries
                            .as_ref()
                            .and_then(Value::as_array)
                            .filter(|items| items.len() <= protocol::MAX_PENDING_DELIVERIES)
                            .ok_or_else(|| ServiceError::new("Invalid pending message list."))?;
                        list.iter()
                            .map(protocol::parse_pending_delivery)
                            .collect::<Result<Vec<_>, _>>()
                    });
                    match parsed {
                        Ok(deliveries) => {
                            link.emit_if_current(
                                "pendingDeliveries",
                                json!({ "deliveries": deliveries, "seq": seq }),
                            );
                        }
                        Err(error) => {
                            link.emit_if_current(
                                "pendingDeliveriesError",
                                json!({ "message": error.message, "seq": seq }),
                            );
                        }
                    }
                    Ok(())
                });
            }
            Command::DeleteDelivery { key } => {
                if !outpost_protocol::validate::is_key_id(&key) {
                    return failed("Invalid pending message ID.");
                }
                let answer = self.request(json!({ "type": "delivery-delete", "key": key }), None);
                let link = self.link();
                return Box::pin(async move {
                    match answer
                        .await
                        .and_then(|reply| reply.check("Could not delete the pending message."))
                    {
                        Ok(_) => {
                            link.emit_if_current("pendingDeliveryDeleted", json!({ "key": key }));
                        }
                        Err(error) => {
                            link.emit_if_current(
                                "pendingDeliveryDeleteError",
                                json!({ "key": key, "message": error.message }),
                            );
                        }
                    }
                    Ok(())
                });
            }
            Command::Upload { files } => return self.upload(files),
            Command::CancelUpload {} => {
                if let Some((_, abort)) = &self.upload {
                    abort.abort(files::ABORTED);
                }
            }
            Command::Files {} => {
                let answer = self.request(json!({ "type": "file-list" }), None);
                return Box::pin(files::refresh(self.link(), self.files.clone(), answer));
            }
            Command::Preview { file } => return files::preview(self.link(), &self.files, file),
            Command::InlineImage { id } => {
                let attempt = self.socket.connected_attempt();
                return files::inline_image(self.link(), attempt, id);
            }
            Command::SaveFile { file, path } => {
                return files::save(self.link(), &self.files, file, path);
            }
            Command::DeleteFile { file } => {
                let file = match protocol::parse_session_file(&file) {
                    Ok(file) => file,
                    Err(error) => return Box::pin(std::future::ready(Err(error))),
                };
                let answer = self.request(json!({ "type": "file-remove", "file": file.id }), None);
                return Box::pin(files::delete(self.link(), self.files.clone(), file, answer));
            }
            Command::DeleteFiles { files } => {
                let files = files.as_ref().and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
                let files: Result<Vec<_>, _> = files.iter().map(protocol::parse_session_file).collect();
                return match files {
                    Ok(files) => Box::pin(files::delete_all(self.link(), self.files.clone(), files)),
                    Err(error) => Box::pin(std::future::ready(Err(error))),
                };
            }
        }
        done()
    }

    /// Paste an image from the clipboard: upload it apart from typed input, then
    /// paste it into this attachment only.
    fn paste_image(&mut self, bytes: Bytes, mime: String, mode: Option<String>) -> Work {
        let mode = match mode.as_deref() {
            None | Some("attachment") => "attachment",
            Some("path") => "path",
            Some(_) => return failed("The Outpost app sent an invalid image paste."),
        };
        let mime = if mime.chars().all(|c| (' '..='~').contains(&c)) {
            mime.to_ascii_lowercase()
        } else {
            String::new()
        };
        let Some(attempt) = self.socket.connected_attempt() else {
            return failed("Connect the terminal before attaching an image.");
        };
        if self.socket.image.is_some() {
            return failed("Wait for the previous image to finish.");
        }
        let serial = self.next_serial();
        let abort = Abort::default();
        self.socket.image = Some((serial, abort.clone()));
        let link = self.link();
        Box::pin(async move {
            let timeout = runtime::spawn_abortable({
                let abort = abort.clone();
                async move {
                    runtime::sleep(Duration::from_secs(150)).await;
                    abort.abort("Image upload timed out. Try attaching it again.");
                }
            });
            let pasted = files::paste_image(&link, attempt, &abort, &bytes, &mime, mode).await;
            timeout.abort();
            let _ = link.inbox.send(Input::ImagePasted(link.connection, serial));
            let message = if pasted? == "path" { "Image path pasted" } else { "Image attached" };
            link.emit_if_current("notice", json!({ "message": message }));
            Ok(())
        })
    }

    /// Upload files dropped on the pane to its machine and paste their paths there.
    fn upload(&mut self, paths: Vec<String>) -> Work {
        if self.upload.is_some() {
            return failed("Wait for the current upload to finish, or cancel it.");
        }
        let serial = self.next_serial();
        let abort = Abort::default();
        self.upload = Some((serial, abort.clone()));
        let link = self.link();
        Box::pin(async move {
            let result = files::upload(&link, &paths, &abort).await;
            let _ = link.inbox.send(Input::Uploaded(serial));
            link.emit("upload", json!({ "done": true }));
            // Cancelling is not a failure.
            match result {
                Err(error) if !abort.aborted() => Err(error),
                _ => Ok(()),
            }
        })
    }

    /// Send the acknowledgement of a completion the person saw, and take its answer back.
    fn acknowledge(&mut self, ack: Option<Acknowledge>) {
        let Some(ack) = ack else { return };
        let answer = self.request(json!({ "type": "acknowledge", "completionId": ack.completion }), None);
        let (inbox, connection) = (self.inbox.clone(), self.connection);
        runtime::spawn(async move {
            let result = answer.await.and_then(|reply| reply.check("")).map(drop).map_err(|e| e.message);
            let _ = inbox.send(Input::Acknowledged(connection, ack, result));
        });
    }

    /// The pane has applied everything before a barrier.
    fn done(&mut self, done: Done) {
        match done {
            Done::Rendered { attempt, length } => self.rendered(attempt, length),
            Done::Ready { attempt } => self.ready(attempt),
            Done::Activity(activity) => {
                let ack = self.activity.update(Some(activity));
                self.acknowledge(ack);
            }
        }
    }

    // What the socket reports (`Handlers` in shared/terminal/socket.ts).

    fn on_state(&mut self, state: ConnectionState) {
        let ack = self.activity.set_active(self.focused && state == ConnectionState::Connected);
        self.acknowledge(ack);
        self.emit("connection", json!({ "state": state }));
    }

    fn on_hello(&mut self, hello: Hello) {
        self.emit("session", json!({ "title": hello.title, "tool": hello.tool }));
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        self.host.remember_session(RecentEntry {
            session: self.launch.session.clone(),
            id: self.key.clone(),
            title: hello.title,
            machine: Some(hello.machine),
            tool: hello.tool,
            last_connected_at: now.as_millis() as f64,
            last_activity_at: None,
        });
    }

    fn on_signal(&mut self, kind: &str, payload: &Value) {
        match kind {
            "files.changed" => self.emit("filesChanged", json!({})),
            "browser.open" if self.events.shared.open() => match browser_url(payload) {
                Ok(url) => self.events.outbox.emit("browser", json!({ "url": url })),
                Err(error) => self.emit("error", json!({ "message": error.message })),
            },
            _ => {}
        }
    }

    fn on_activity(&mut self, activity: Option<SessionActivity>) {
        match activity {
            None => {
                self.activity.update(None);
                self.emit("activity", json!({ "activity": null }));
            }
            // Apply the observation only once the native pane shows this exact activity.
            Some(activity) => {
                if let Some(ref ts) = activity.updated_at
                    && let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(ts)
                {
                    let ms = parsed.timestamp_millis();
                    if ms > 0 {
                        self.host.note_activity(&self.key, ms as f64);
                    }
                }
                let payload = json!({ "activity": activity });
                self.rendering.barrier_event(Done::Activity(activity), "activity", payload);
            }
        }
    }

    fn on_deliveries(&mut self, waiting: u64, reason: Option<String>) {
        self.emit("deliveries", json!({ "waiting": waiting, "reason": reason }));
    }

    // The pane's attachment.

    /// Close the connection and drop what it held.
    fn teardown(&mut self) {
        self.activity.dispose();
        self.close_socket();
        self.rendering.dispose();
        self.files.clear();
    }

    /// Replace the connection with a new one for `launch`, and open it.
    fn mount(&mut self, launch: DesktopLaunch, start: StartPolicy) {
        self.teardown();
        self.connection += 1;
        self.events.shared.connection.store(self.connection, Ordering::SeqCst);
        self.socket = Socket::new(&launch, start);
        self.rendering = Rendering::new(self.events.clone());
        self.activity = Activity::default();
        self.files = FileCache::new(self.link());
        let pending_prompts = launch.pending_prompts;
        self.launch = launch;
        self.emit("pendingPrompts", json!({ "pendingPrompts": pending_prompts }));
        self.set_active(self.focused);
        self.draft(self.drafting);
        self.set_scrollback(self.host.scrollback());
        self.open();
    }

    fn attach(&mut self, launch: DesktopLaunch, start: StartPolicy) -> Work {
        if let Some((_, task)) = self.reconnecting.take() {
            task.abort();
        }
        if self.launch.login_id == launch.login_id && self.socket.connected() {
            // Keep the live connection and its draft; the fresh grant is for recovery.
            self.emit("pendingPrompts", json!({ "pendingPrompts": launch.pending_prompts }));
            let answer = self.request(json!({ "type": "activate", "token": launch.token }), None);
            return Box::pin(async move { answer.await?.check("").map(drop) });
        }
        self.mount(launch, start);
        done()
    }

    /// Reconnect with a fresh launch, as cleanly as closing and reopening the pane.
    fn reconnect(&mut self, start: StartPolicy) {
        if let Some((_, task)) = self.reconnecting.take() {
            task.abort();
        }
        let serial = self.next_serial();
        self.teardown();
        self.emit("connection", json!({ "state": ConnectionState::Connecting }));
        let launch = self.host.launch(self.launch.session.clone());
        let inbox = self.inbox.clone();
        let task = runtime::spawn_abortable(async move {
            let launched = launch.await;
            let _ = inbox.send(Input::Launched(serial, start, launched));
        });
        self.reconnecting = Some((serial, task));
    }

    fn launched(&mut self, serial: u64, start: StartPolicy, launched: Result<DesktopLaunch, ServiceError>) {
        if self.events.outbox.closing()
            || !self.events.shared.open()
            || self.reconnecting.as_ref().is_none_or(|(s, _)| *s != serial)
        {
            return;
        }
        self.reconnecting = None;
        match launched {
            Ok(launch) => self.mount(launch, start),
            Err(error) => {
                let state = ConnectionState::Closed { reason: CloseReason::Error, message: error.message };
                self.emit("connection", json!({ "state": state }));
            }
        }
    }

    fn close(&mut self) {
        if let Some((_, task)) = self.reconnecting.take() {
            task.abort();
        }
        if let Some((_, abort)) = &self.upload {
            abort.abort(files::ABORTED);
        }
        self.teardown();
    }
}
