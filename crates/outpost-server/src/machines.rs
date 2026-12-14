//! Persistent multiplexed machine connections (`outpost-terminal node`) over SSH/Local/WSL
//! stdio OR outbound WebSocket streams, with 4 MiB per-stream credit windows and zero-copy framing.

use crate::auth::Owner;
use crate::error::{ServerError, ServerResult};
use crate::transport::{windows_machine_executable, CommandResult, Transport};
use axum::http::StatusCode;
use bytes::{Bytes, BytesMut};
use dashmap::DashMap;
use futures_util::future::BoxFuture;
use hmac::{Hmac, Mac};
use outpost_protocol::frame::{
    encode_control, encode_stream_data, split_stream_data, FrameDecoder, FrameKind,
};
use outpost_protocol::machine::{
    AgentCall, MachineMessage, RemoteError, StreamKind, MACHINE_PROTOCOL_VERSION, NODE_MAGIC,
    STREAM_CHUNK_BYTES, STREAM_WINDOW_BYTES,
};
use outpost_protocol::WORKSPACE_VERSION;
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use sha2::Sha256;
use std::collections::HashMap;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, Notify, Semaphore};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type HmacSha256 = Hmac<Sha256>;

const SSH_UNAVAILABLE: &str =
    "Could not connect to the machine over SSH. Check the address, SSH key and any jump host.";
const WSL_UNAVAILABLE: &str =
    "Could not connect to the WSL distribution. Check that WSL is installed and initialized.";
const OUTBOUND_OFFLINE: &str =
    "The outbound machine is offline. Check its Outpost service.";
const NO_RESPONSE: &str =
    "The machine did not answer in time. Check that it is reachable.";

pub type AgentHandler =
    Arc<dyn Fn(Owner, String, AgentCall) -> BoxFuture<'static, Result<Value, String>> + Send + Sync>;
pub type EventsHandler = Arc<dyn Fn(Owner, String) + Send + Sync>;

/// Compute stable per-(user, node) socket path pinned by the machine's enrollment.
pub fn machine_socket(secret: &str, user_id: &str, node_id: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key");
    mac.update(b"node\0");
    mac.update(user_id.as_bytes());
    mac.update(b"\0");
    mac.update(node_id.as_bytes());
    let hex = crate::db::hex_lower(&mac.finalize().into_bytes());
    format!("run/node-{}.sock", &hex[..32])
}

// ------------------------------------------------------------------------------------------------
// MachineStream: one multiplexed bidirectional byte stream with 4 MiB credit flow control
// ------------------------------------------------------------------------------------------------

pub struct StreamCloseInfo {
    pub error: Option<ServerError>,
    pub data: Option<Value>,
}

/// Deliver a small control frame (`Credit`, `Close`, `Result`) without ever silently dropping it
/// when the bounded outbound link channel is momentarily full under concurrent streaming load.
fn send_reliable(tx: &mpsc::Sender<Bytes>, frame: Bytes) {
    if let Err(mpsc::error::TrySendError::Full(frame)) = tx.try_send(frame) {
        let tx = tx.clone();
        tokio::spawn(async move {
            let _ = tx.send(frame).await;
        });
    }
}

/// Multiplexed stream opened on a [`MachineConnection`].
pub struct MachineStream {
    pub id: u32,
    pub opened: Value,
    data_rx: mpsc::UnboundedReceiver<Bytes>,
    close_rx: oneshot::Receiver<StreamCloseInfo>,
    write_tx: mpsc::Sender<Bytes>,
    paused: Arc<AtomicBool>,
    owed_credit: Arc<AtomicU32>,
    closed_local: Arc<AtomicBool>,
    send_credit: Option<Arc<Semaphore>>,
}

impl MachineStream {
    /// Receive the next data chunk from the machine (returns `None` on stream close).
    /// Automatically grants credit back unless `pause()` is active.
    pub async fn recv(&mut self) -> Option<Bytes> {
        let chunk = self.data_rx.recv().await?;
        let len = chunk.len() as u32;
        if len > 0 {
            if self.paused.load(Ordering::Relaxed) {
                self.owed_credit.fetch_add(len, Ordering::Relaxed);
            } else if let Ok(frame) =
                encode_control(&MachineMessage::Credit { stream: self.id, bytes: len })
            {
                let _ = self.write_tx.send(frame).await;
            }
        }
        Some(chunk)
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::Relaxed);
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::Relaxed);
        let owed = self.owed_credit.swap(0, Ordering::Relaxed);
        if owed > 0 {
            self.send_credit(owed);
        }
    }

    fn send_credit(&self, bytes: u32) {
        if let Ok(frame) = encode_control(&MachineMessage::Credit { stream: self.id, bytes }) {
            send_reliable(&self.write_tx, frame);
        }
    }

    /// Write raw bytes split into `<= 64 KiB` `D` frames with bounded credit-window backpressure.
    pub async fn write(&self, data: &[u8]) -> ServerResult<()> {
        if self.closed_local.load(Ordering::Relaxed) {
            return Err(ServerError::bad_gateway("Stream is closed."));
        }
        for chunk in data.chunks(STREAM_CHUNK_BYTES) {
            // A cancelled HTTP request may resume on this stream. Only
            // consume credit once the frame has entered the writer queue.
            let credit = match &self.send_credit {
                Some(sem) => Some(
                    sem.acquire_many(chunk.len() as u32)
                        .await
                        .map_err(|_| ServerError::bad_gateway("Stream is closed."))?,
                ),
                None => None,
            };
            let frame = encode_stream_data(self.id, chunk)
                .map_err(|e| ServerError::internal(e.to_string()))?;
            self.write_tx
                .send(frame)
                .await
                .map_err(|_| ServerError::bad_gateway("The connection to the machine was lost."))?;
            if let Some(credit) = credit {
                credit.forget();
            }
        }
        Ok(())
    }

    /// Non-blocking write for latency-sensitive interactive terminal frames.
    pub fn try_write(&self, data: &[u8]) -> bool {
        if self.closed_local.load(Ordering::Relaxed) {
            return false;
        }
        for chunk in data.chunks(STREAM_CHUNK_BYTES) {
            let Ok(frame) = encode_stream_data(self.id, chunk) else {
                return false;
            };
            if self.write_tx.try_send(frame).is_err() {
                return false;
            }
        }
        true
    }

    /// Send half-close (`close` control frame) to the machine reliably from sync contexts.
    pub fn end(&self, error: Option<RemoteError>) {
        if self.closed_local.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(frame) =
            encode_control(&MachineMessage::Close { stream: self.id, error, data: None })
        {
            send_reliable(&self.write_tx, frame);
        }
    }

    /// Send half-close (`close` control frame) in strict FIFO order after prior `write().await` frames.
    pub async fn end_async(&self, error: Option<RemoteError>) {
        if self.closed_local.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(frame) =
            encode_control(&MachineMessage::Close { stream: self.id, error, data: None })
        {
            let _ = self.write_tx.send(frame).await;
        }
    }

    /// Await the remote close outcome (error or final data payload, e.g. committed upload).
    pub async fn wait_close(&mut self) -> Result<Option<Value>, ServerError> {
        match (&mut self.close_rx).await {
            Ok(info) => match info.error {
                Some(e) => Err(e),
                None => Ok(info.data),
            },
            Err(_) => Err(ServerError::bad_gateway(
                "The connection to the machine was lost.",
            )),
        }
    }

    /// Take the close receiver separately when splitting read/write loops.
    pub fn split(
        self,
    ) -> (
        MachineStreamReader,
        MachineStreamWriter,
        oneshot::Receiver<StreamCloseInfo>,
    ) {
        let reader = MachineStreamReader {
            id: self.id,
            data_rx: self.data_rx,
            write_tx: self.write_tx.clone(),
            paused: self.paused,
            owed_credit: self.owed_credit,
        };
        let writer = MachineStreamWriter {
            id: self.id,
            write_tx: self.write_tx,
            closed_local: self.closed_local,
            send_credit: self.send_credit,
        };
        (reader, writer, self.close_rx)
    }
}

pub struct MachineStreamReader {
    id: u32,
    data_rx: mpsc::UnboundedReceiver<Bytes>,
    write_tx: mpsc::Sender<Bytes>,
    paused: Arc<AtomicBool>,
    owed_credit: Arc<AtomicU32>,
}

impl MachineStreamReader {
    pub async fn recv(&mut self) -> Option<Bytes> {
        let chunk = self.data_rx.recv().await?;
        let len = chunk.len() as u32;
        if len > 0 {
            if self.paused.load(Ordering::Relaxed) {
                self.owed_credit.fetch_add(len, Ordering::Relaxed);
            } else if let Ok(frame) =
                encode_control(&MachineMessage::Credit { stream: self.id, bytes: len })
            {
                let _ = self.write_tx.send(frame).await;
            }
        }
        Some(chunk)
    }

    pub fn pause(&self) {
        self.paused.store(true, Ordering::Relaxed);
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::Relaxed);
        let owed = self.owed_credit.swap(0, Ordering::Relaxed);
        if owed > 0
            && let Ok(frame) =
                encode_control(&MachineMessage::Credit { stream: self.id, bytes: owed })
        {
            send_reliable(&self.write_tx, frame);
        }
    }
}

#[derive(Clone)]
pub struct MachineStreamWriter {
    id: u32,
    write_tx: mpsc::Sender<Bytes>,
    closed_local: Arc<AtomicBool>,
    send_credit: Option<Arc<Semaphore>>,
}

impl MachineStreamWriter {
    pub async fn write(&self, data: &[u8]) -> ServerResult<()> {
        if self.closed_local.load(Ordering::Relaxed) {
            return Err(ServerError::bad_gateway("Stream is closed."));
        }
        for chunk in data.chunks(STREAM_CHUNK_BYTES) {
            if let Some(ref sem) = self.send_credit {
                let permit = sem
                    .acquire_many(chunk.len() as u32)
                    .await
                    .map_err(|_| ServerError::bad_gateway("Stream is closed."))?;
                permit.forget();
            }
            let frame = encode_stream_data(self.id, chunk)
                .map_err(|e| ServerError::internal(e.to_string()))?;
            self.write_tx
                .send(frame)
                .await
                .map_err(|_| ServerError::bad_gateway("The connection to the machine was lost."))?;
        }
        Ok(())
    }

    pub fn try_write(&self, data: &[u8]) -> bool {
        if self.closed_local.load(Ordering::Relaxed) {
            return false;
        }
        for chunk in data.chunks(STREAM_CHUNK_BYTES) {
            let Ok(frame) = encode_stream_data(self.id, chunk) else {
                return false;
            };
            if self.write_tx.try_send(frame).is_err() {
                return false;
            }
        }
        true
    }

    pub fn end(&self, error: Option<RemoteError>) {
        if self.closed_local.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(frame) =
            encode_control(&MachineMessage::Close { stream: self.id, error, data: None })
        {
            send_reliable(&self.write_tx, frame);
        }
    }

    pub async fn end_async(&self, error: Option<RemoteError>) {
        if self.closed_local.swap(true, Ordering::SeqCst) {
            return;
        }
        if let Ok(frame) =
            encode_control(&MachineMessage::Close { stream: self.id, error, data: None })
        {
            let _ = self.write_tx.send(frame).await;
        }
    }
}

// Keep `MachineStream::split` compiling cleanly by wrapping `closed_local` in `Arc`.
// Let's use `Arc<AtomicBool>` inside `MachineStream` directly:
pub fn close_info_into_result(info: StreamCloseInfo) -> Result<Option<Value>, ServerError> {
    match info.error {
        Some(e) => Err(e),
        None => Ok(info.data),
    }
}

// ------------------------------------------------------------------------------------------------
// Active link state for one MachineConnection
// ------------------------------------------------------------------------------------------------

struct OpeningStream {
    tx: oneshot::Sender<ServerResult<MachineStream>>,
    paced_send: bool,
}

struct ActiveStream {
    data_tx: mpsc::UnboundedSender<Bytes>,
    close_tx: Option<oneshot::Sender<StreamCloseInfo>>,
    send_credit: Option<Arc<Semaphore>>,
}

struct ActiveLink {
    id: u64,
    write_tx: mpsc::Sender<Bytes>,
    cancel: CancellationToken,
    started: bool,
    calls: HashMap<String, oneshot::Sender<ServerResult<Value>>>,
    opening: HashMap<u32, OpeningStream>,
    streams: HashMap<u32, ActiveStream>,
    waiters_ready: Vec<oneshot::Sender<ServerResult<()>>>,
}

impl ActiveLink {
    fn fail_all(&mut self, err: ServerError) {
        for tx in self.waiters_ready.drain(..) {
            let _ = tx.send(Err(err.clone()));
        }
        for (_, tx) in self.calls.drain() {
            let _ = tx.send(Err(err.clone()));
        }
        for (_, opening) in self.opening.drain() {
            let _ = opening.tx.send(Err(err.clone()));
        }
        for (_, mut st) in self.streams.drain() {
            if let Some(ref sem) = st.send_credit {
                sem.close();
            }
            if let Some(close_tx) = st.close_tx.take() {
                let _ = close_tx.send(StreamCloseInfo {
                    error: Some(err.clone()),
                    data: None,
                });
            }
        }
    }
}

struct ConnInner {
    transport: Option<Transport>,
    closed: bool,
    next_link_id: u64,
    next_stream_id: u32,
    link: Option<ActiveLink>,
}

pub struct MachineConnection {
    pub socket: String,
    owner: Owner,
    target_id: String,
    env: Option<HashMap<String, String>>,
    inner: Mutex<ConnInner>,
    on_agent: Mutex<Option<AgentHandler>>,
    on_events: Mutex<Option<EventsHandler>>,
    _window_marker: usize,
}

impl MachineConnection {
    pub fn new(
        socket: String,
        owner: Owner,
        target_id: String,
        transport: Option<Transport>,
        env: Option<HashMap<String, String>>,
        on_agent: Option<AgentHandler>,
        on_events: Option<EventsHandler>,
    ) -> Arc<Self> {
        Arc::new(Self {
            socket,
            owner,
            target_id,
            env,
            inner: Mutex::new(ConnInner {
                transport,
                closed: false,
                next_link_id: 1,
                next_stream_id: 1,
                link: None,
            }),
            on_agent: Mutex::new(on_agent),
            on_events: Mutex::new(on_events),
            _window_marker: STREAM_WINDOW_BYTES,
        })
    }

    pub fn set_transport(&self, transport: Option<Transport>) {
        self.inner.lock().transport = transport;
    }

    pub fn set_handlers(&self, on_agent: Option<AgentHandler>, on_events: Option<EventsHandler>) {
        if on_agent.is_some() {
            *self.on_agent.lock() = on_agent;
        }
        if on_events.is_some() {
            *self.on_events.lock() = on_events;
        }
    }

    pub fn is_connected(&self) -> bool {
        let g = self.inner.lock();
        !g.closed && g.link.as_ref().is_some_and(|l| l.started)
    }

    /// Attach an authenticated inbound WebSocket stream (outbound machine enrollment).
    pub fn register_stream<S>(self: &Arc<Self>, io: S, on_ready: Option<Box<dyn FnOnce() + Send>>)
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        self.restart();
        let (write_tx, write_rx) = mpsc::channel::<Bytes>(256);
        let cancel = CancellationToken::new();
        let link_id = {
            let mut g = self.inner.lock();
            if g.closed {
                return;
            }
            let id = g.next_link_id;
            g.next_link_id += 1;
            g.link = Some(ActiveLink {
                id,
                write_tx,
                cancel: cancel.clone(),
                started: false,
                calls: HashMap::new(),
                opening: HashMap::new(),
                streams: HashMap::new(),
                waiters_ready: Vec::new(),
            });
            id
        };

        let conn = self.clone();
        tokio::spawn(async move {
            let (mut rd, mut wr) = tokio::io::split(io);
            let cancel_w = cancel.clone();
            let writer_task = tokio::spawn(async move {
                let mut rx = write_rx;
                loop {
                    tokio::select! {
                        _ = cancel_w.cancelled() => break,
                        item = rx.recv() => {
                            let Some(bytes) = item else { break };
                            if wr.write_all(&bytes).await.is_err() {
                                break;
                            }
                            let _ = wr.flush().await;
                        }
                    }
                }
                let _ = wr.shutdown().await;
            });

            // Handshake timeout (10s).
            let handshake_done = Arc::new(Notify::new());
            let hd = handshake_done.clone();
            let c_to = conn.clone();
            let cancel_to = cancel.clone();
            tokio::spawn(async move {
                tokio::select! {
                    _ = hd.notified() => {}
                    _ = cancel_to.cancelled() => {}
                    _ = tokio::time::sleep(Duration::from_secs(10)) => {
                        c_to.drop_link(
                            link_id,
                            ServerError::machine_connection(
                                OUTBOUND_OFFLINE,
                                StatusCode::BAD_GATEWAY,
                                "The outbound machine did not finish its handshake.",
                                false,
                            ),
                        );
                    }
                }
            });

            conn.pump_reader(link_id, &mut rd, cancel.clone(), Some(handshake_done), on_ready)
                .await;
            cancel.cancel();
            writer_task.abort();
            conn.drop_link(
                link_id,
                ServerError::machine_connection(
                    OUTBOUND_OFFLINE,
                    StatusCode::BAD_GATEWAY,
                    "The outbound machine disconnected.",
                    false,
                ),
            );
        });
    }

    /// Ensure an active connection exists, spawning the transport child if needed.
    async fn ensure_connected(self: &Arc<Self>) -> ServerResult<(u64, mpsc::Sender<Bytes>)> {
        let rx_opt = {
            let mut g = self.inner.lock();
            if g.closed {
                return Err(ServerError::machine_connection(
                    "Outpost is restarting. Try again shortly.",
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Outpost is restarting. Try again shortly.",
                    false,
                ));
            }
            let has_transport = g.transport.is_some();
            if let Some(ref mut link) = g.link {
                if link.started {
                    return Ok((link.id, link.write_tx.clone()));
                }
                if !has_transport {
                    return Err(ServerError::machine_connection(
                        "The outbound machine is connecting. Try again shortly.",
                        StatusCode::SERVICE_UNAVAILABLE,
                        "The outbound machine is connecting. Try again shortly.",
                        false,
                    ));
                }
                let (tx, rx) = oneshot::channel();
                link.waiters_ready.push(tx);
                Some((rx, None))
            } else {
                let Some(transport) = g.transport.clone() else {
                    return Err(ServerError::machine_connection(
                        OUTBOUND_OFFLINE,
                        StatusCode::SERVICE_UNAVAILABLE,
                        OUTBOUND_OFFLINE,
                        false,
                    ));
                };
                let (write_tx, write_rx) = mpsc::channel::<Bytes>(256);
                let cancel = CancellationToken::new();
                let id = g.next_link_id;
                g.next_link_id += 1;
                let (tx, rx) = oneshot::channel();
                g.link = Some(ActiveLink {
                    id,
                    write_tx,
                    cancel: cancel.clone(),
                    started: false,
                    calls: HashMap::new(),
                    opening: HashMap::new(),
                    streams: HashMap::new(),
                    waiters_ready: vec![tx],
                });
                Some((rx, Some((id, transport, write_rx, cancel))))
            }
        };

        if let Some((rx, spawn_args)) = rx_opt {
            if let Some((link_id, transport, write_rx, cancel)) = spawn_args {
                self.spawn_transport_link(link_id, transport, write_rx, cancel);
            }
            rx.await.map_err(|_| {
                ServerError::machine_connection(
                    SSH_UNAVAILABLE,
                    StatusCode::BAD_GATEWAY,
                    "The connection to the machine was lost.",
                    false,
                )
            })??;
        }

        let g = self.inner.lock();
        let Some(ref link) = g.link else {
            return Err(ServerError::bad_gateway(
                "The connection to the machine was lost.",
            ));
        };
        if !link.started {
            return Err(ServerError::bad_gateway(
                "The connection to the machine was lost.",
            ));
        }
        Ok((link.id, link.write_tx.clone()))
    }

    fn spawn_transport_link(
        self: &Arc<Self>,
        link_id: u64,
        transport: Transport,
        mut write_rx: mpsc::Receiver<Bytes>,
        cancel: CancellationToken,
    ) {
        let conn = self.clone();
        tokio::spawn(async move {
            let spec = transport.machine_node_command(&conn.socket);
            let default_pub = if transport.label() == "WSL distribution" {
                WSL_UNAVAILABLE
            } else {
                SSH_UNAVAILABLE
            };

            let mut current_args = spec.args.clone();
            let mut retry = spec.retry.clone();

            loop {
                let mut cmd = Command::new(&spec.executable);
                cmd.args(&current_args)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .kill_on_drop(true);
                if let Some(ref env) = conn.env {
                    cmd.env_clear().envs(env);
                }
                #[cfg(windows)]
                {
                    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                    cmd.creation_flags(CREATE_NO_WINDOW);
                }

                let mut child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(e) => {
                        if e.kind() == std::io::ErrorKind::NotFound
                            && cfg!(windows)
                            && spec.executable == windows_machine_executable().to_string_lossy()
                        {
                            let msg = "Set up the Outpost machine service on this computer.";
                            conn.drop_link(
                                link_id,
                                ServerError::machine_connection(msg, StatusCode::BAD_GATEWAY, msg, true),
                            );
                        } else {
                            conn.drop_link(
                                link_id,
                                ServerError::machine_connection(
                                    default_pub,
                                    StatusCode::BAD_GATEWAY,
                                    format!("Could not reach the machine: {e}"),
                                    false,
                                ),
                            );
                        }
                        return;
                    }
                };

                let mut child_stdin = child.stdin.take().expect("piped stdin");
                let mut child_stdout = child.stdout.take().expect("piped stdout");
                let mut child_stderr = child.stderr.take().expect("piped stderr");

                let stderr_buf = Arc::new(Mutex::new(String::new()));
                let sb_clone = stderr_buf.clone();
                let stderr_task = tokio::spawn(async move {
                    let mut chunk = [0u8; 4096];
                    loop {
                        match child_stderr.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let text = String::from_utf8_lossy(&chunk[..n]);
                                let mut s = sb_clone.lock();
                                s.push_str(&text);
                                if s.len() > 4096 {
                                    let keep_from = s.len() - 4096;
                                    let cut = s.ceil_char_boundary(keep_from);
                                    s.drain(..cut);
                                }
                            }
                        }
                    }
                });

                // 30s connect timeout.
                let handshake_done = Arc::new(Notify::new());
                let hd = handshake_done.clone();
                let c_to = conn.clone();
                let cancel_to = cancel.clone();
                let timeout_task = tokio::spawn(async move {
                    tokio::select! {
                        _ = hd.notified() => {}
                        _ = cancel_to.cancelled() => {}
                        _ = tokio::time::sleep(Duration::from_secs(30)) => {
                            c_to.drop_link(
                                link_id,
                                ServerError::machine_connection(
                                    NO_RESPONSE,
                                    StatusCode::GATEWAY_TIMEOUT,
                                    NO_RESPONSE,
                                    false,
                                ),
                            );
                        }
                    }
                });

                let cancel_w = cancel.clone();
                let (stop_w_tx, mut stop_w_rx) = oneshot::channel::<()>();
                let mut writer_task = Some(tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            _ = cancel_w.cancelled() => break,
                            _ = &mut stop_w_rx => break,
                            item = write_rx.recv() => {
                                let Some(bytes) = item else { break };
                                if child_stdin.write_all(&bytes).await.is_err() {
                                    break;
                                }
                                let _ = child_stdin.flush().await;
                            }
                        }
                    }
                    let _ = child_stdin.shutdown().await;
                    write_rx
                }));

                let printed = conn
                    .pump_reader(link_id, &mut child_stdout, cancel.clone(), Some(handshake_done), None)
                    .await;
                timeout_task.abort();
                let _ = stop_w_tx.send(());
                let _ = child.kill().await;
                let exit_code = child.wait().await.ok().and_then(|s| s.code()).unwrap_or(1);
                let _ = stderr_task.await;
                let stderr_text = stderr_buf.lock().trim().to_owned();

                let was_started = conn
                    .inner
                    .lock()
                    .link
                    .as_ref()
                    .is_some_and(|l| l.id == link_id && l.started);

                // Retry once without OpenSSH ControlMaster on pure mux failure before handshake.
                if !was_started
                    && !cancel.is_cancelled()
                    && let Some(r) = retry.take()
                {
                    let res = CommandResult {
                        code: exit_code,
                        stdout: if printed { ".".into() } else { String::new() },
                        stderr: stderr_text.clone(),
                    };
                    if (r.when)(&res)
                        && let Some(task) = writer_task.take()
                        && let Ok(rx_back) = task.await
                    {
                        write_rx = rx_back;
                        current_args = r.args;
                        continue;
                    }
                }
                if let Some(task) = writer_task.take() {
                    task.abort();
                }

                if !was_started
                    && (exit_code == 127
                        || exit_code == 126
                        || stderr_text.contains("outpost-terminal: not found")
                        || stderr_text.contains("outpost-terminal: No such file"))
                {
                    let missing = "Outpost machine service is missing on this machine. Open Software on the machine page to install it.";
                    conn.drop_link(
                        link_id,
                        ServerError::machine_connection(missing, StatusCode::BAD_GATEWAY, missing, true),
                    );
                } else {
                    let detail = if was_started {
                        "The connection to the machine was lost.".to_owned()
                    } else {
                        stderr_text
                            .lines()
                            .last()
                            .filter(|l| !l.trim().is_empty())
                            .map(str::to_owned)
                            .unwrap_or_else(|| default_pub.to_owned())
                    };
                    conn.drop_link(
                        link_id,
                        ServerError::machine_connection(
                            default_pub,
                            StatusCode::BAD_GATEWAY,
                            detail,
                            false,
                        ),
                    );
                }
                return;
            }
        });
    }

    async fn pump_reader<R: AsyncRead + Unpin>(
        self: &Arc<Self>,
        link_id: u64,
        rd: &mut R,
        cancel: CancellationToken,
        handshake_done: Option<Arc<Notify>>,
        mut on_ready: Option<Box<dyn FnOnce() + Send>>,
    ) -> bool {
        let mut buf = vec![0u8; 64 * 1024];
        let mut prelude = BytesMut::new();
        let mut saw_magic = false;
        let mut decoder = FrameDecoder::new();
        let mut printed = false;

        loop {
            let n = tokio::select! {
                _ = cancel.cancelled() => return printed,
                res = rd.read(&mut buf) => match res {
                    Ok(0) | Err(_) => return printed,
                    Ok(n) => n,
                }
            };
            printed = true;
            let mut slice: &[u8] = &buf[..n];
            let remainder_owned: Bytes;
            if !saw_magic {
                prelude.extend_from_slice(slice);
                if let Some(pos) = find_subslice(&prelude, NODE_MAGIC) {
                    let after = pos + NODE_MAGIC.len();
                    remainder_owned = prelude.split_off(after).freeze();
                    prelude.clear();
                    saw_magic = true;
                    slice = &remainder_owned;
                } else {
                    if prelude.len() > NODE_MAGIC.len() {
                        let drop_n = prelude.len() - NODE_MAGIC.len();
                        let _ = prelude.split_to(drop_n);
                    }
                    continue;
                }
            }

            let frames = match decoder.feed(slice) {
                Ok(f) => f,
                Err(_) => {
                    self.drop_link(
                        link_id,
                        ServerError::bad_gateway("The machine sent an invalid stream."),
                    );
                    return printed;
                }
            };

            for frame in frames {
                match frame.kind {
                    FrameKind::Data => {
                        let Ok((stream_id, payload)) = split_stream_data(frame.payload) else {
                            self.drop_link(
                                link_id,
                                ServerError::bad_gateway("Unexpected machine data."),
                            );
                            return printed;
                        };
                        let tx = {
                            let g = self.inner.lock();
                            match g.link.as_ref().filter(|l| l.id == link_id && l.started) {
                                Some(l) => l.streams.get(&stream_id).map(|s| s.data_tx.clone()),
                                None => {
                                    drop(g);
                                    self.drop_link(
                                        link_id,
                                        ServerError::bad_gateway("Unexpected machine data."),
                                    );
                                    return printed;
                                }
                            }
                        };
                        if let Some(tx) = tx {
                            let _ = tx.send(payload);
                        }
                    }
                    FrameKind::Control => {
                        let msg: MachineMessage = match serde_json::from_slice(&frame.payload) {
                            Ok(m) => m,
                            Err(_) => {
                                self.drop_link(
                                    link_id,
                                    ServerError::bad_gateway("The machine sent an invalid node message."),
                                );
                                return printed;
                            }
                        };
                        if !self.handle_control(link_id, msg, &handshake_done, &mut on_ready) {
                            return printed;
                        }
                    }
                    _ => {
                        self.drop_link(
                            link_id,
                            ServerError::bad_gateway("The machine sent an invalid frame."),
                        );
                        return printed;
                    }
                }
            }
        }
    }

    fn handle_control(
        self: &Arc<Self>,
        link_id: u64,
        msg: MachineMessage,
        handshake_done: &Option<Arc<Notify>>,
        on_ready: &mut Option<Box<dyn FnOnce() + Send>>,
    ) -> bool {
        match msg {
            MachineMessage::Hello { version, protocol, .. } => {
                if let Some(n) = handshake_done {
                    n.notify_one();
                }
                if version != WORKSPACE_VERSION || protocol != MACHINE_PROTOCOL_VERSION {
                    let problem = format!(
                        "This machine runs Outpost machine service {version}; {WORKSPACE_VERSION} is required. Open Software on the machine page to install it."
                    );
                    self.drop_link(
                        link_id,
                        ServerError::machine_connection(
                            problem.clone(),
                            StatusCode::CONFLICT,
                            problem,
                            true,
                        ),
                    );
                    return false;
                }
                let waiters = {
                    let mut g = self.inner.lock();
                    let Some(ref mut link) = g.link.as_mut().filter(|l| l.id == link_id) else {
                        return false;
                    };
                    if link.started {
                        drop(g);
                        self.drop_link(
                            link_id,
                            ServerError::bad_gateway("Duplicate machine handshake."),
                        );
                        return false;
                    }
                    link.started = true;
                    std::mem::take(&mut link.waiters_ready)
                };
                for tx in waiters {
                    let _ = tx.send(Ok(()));
                }
                if let Some(cb) = on_ready.take() {
                    cb();
                }
                if let Some(ev) = self.on_events.lock().clone() {
                    ev(self.owner.clone(), self.target_id.clone());
                }
                true
            }
            MachineMessage::Result { id, ok, data, error } => {
                let waiter = {
                    let mut g = self.inner.lock();
                    let Some(link) = g.link.as_mut().filter(|l| l.id == link_id && l.started) else {
                        return false;
                    };
                    link.calls.remove(&id)
                };
                if let Some(tx) = waiter {
                    let res = if ok {
                        Ok(data.unwrap_or(Value::Null))
                    } else {
                        Err(error
                            .map(ServerError::from_remote)
                            .unwrap_or_else(|| ServerError::bad_gateway("Remote machine call failed.")))
                    };
                    let _ = tx.send(res);
                }
                true
            }
            MachineMessage::Opened { stream, data } => {
                let (waiter, write_tx) = {
                    let mut g = self.inner.lock();
                    let Some(link) = g.link.as_mut().filter(|l| l.id == link_id && l.started) else {
                        return false;
                    };
                    let wtx = link.write_tx.clone();
                    match link.opening.remove(&stream) {
                        Some(w) => {
                            let (data_tx, data_rx) = mpsc::unbounded_channel();
                            let (close_tx, close_rx) = oneshot::channel();
                            let send_credit = w
                                .paced_send
                                .then(|| Arc::new(Semaphore::new(STREAM_WINDOW_BYTES)));
                            link.streams.insert(
                                stream,
                                ActiveStream {
                                    data_tx,
                                    close_tx: Some(close_tx),
                                    send_credit: send_credit.clone(),
                                },
                            );
                            let ms = MachineStream {
                                id: stream,
                                opened: data,
                                data_rx,
                                close_rx,
                                write_tx: wtx.clone(),
                                paused: Arc::new(AtomicBool::new(false)),
                                owed_credit: Arc::new(AtomicU32::new(0)),
                                closed_local: Arc::new(AtomicBool::new(false)),
                                send_credit,
                            };
                            (Some((w.tx, ms)), wtx)
                        }
                        None => (None, wtx),
                    }
                };
                match waiter {
                    Some((tx, ms)) => {
                        if tx.send(Ok(ms)).is_err() {
                            // Caller cancelled right as it opened.
                            if let Ok(f) = encode_control(&MachineMessage::Close {
                                stream,
                                error: Some(RemoteError {
                                    status: 499,
                                    message: "The operation was cancelled.".into(),
                                    details: Default::default(),
                                }),
                                data: None,
                            }) {
                                send_reliable(&write_tx, f);
                            }
                            if let Some(ref mut l) = self.inner.lock().link
                                && l.id == link_id
                                && let Some(st) = l.streams.remove(&stream)
                                && let Some(ref sem) = st.send_credit
                            {
                                sem.close();
                            }
                        }
                    }
                    None => {
                        if let Ok(f) = encode_control(&MachineMessage::Close {
                            stream,
                            error: Some(RemoteError {
                                status: 499,
                                message: "The operation was cancelled.".into(),
                                details: Default::default(),
                            }),
                            data: None,
                        }) {
                            send_reliable(&write_tx, f);
                        }
                    }
                }
                true
            }
            MachineMessage::Close { stream, error, data } => {
                let err = error.map(ServerError::from_remote);
                let (opening_tx, active_st) = {
                    let mut g = self.inner.lock();
                    let Some(link) = g.link.as_mut().filter(|l| l.id == link_id && l.started) else {
                        return false;
                    };
                    (link.opening.remove(&stream), link.streams.remove(&stream))
                };
                if let Some(opening) = opening_tx {
                    let _ = opening.tx.send(Err(err.unwrap_or_else(|| {
                        ServerError::bad_gateway("The machine closed the stream.")
                    })));
                } else if let Some(mut st) = active_st {
                    if let Some(ref sem) = st.send_credit {
                        sem.close();
                    }
                    if let Some(close_tx) = st.close_tx.take() {
                        let _ = close_tx.send(StreamCloseInfo { error: err, data });
                    }
                }
                true
            }
            MachineMessage::Events => {
                if let Some(ev) = self.on_events.lock().clone() {
                    ev(self.owner.clone(), self.target_id.clone());
                }
                true
            }
            MachineMessage::Call { id, op, args } => {
                let write_tx = {
                    let g = self.inner.lock();
                    g.link.as_ref().filter(|l| l.id == link_id && l.started).map(|l| l.write_tx.clone())
                };
                let Some(write_tx) = write_tx else {
                    return false;
                };
                let send_reply = move |ok: bool, data: Option<Value>, err: Option<RemoteError>| {
                    if let Ok(f) = encode_control(&MachineMessage::Result { id, ok, data, error: err }) {
                        send_reliable(&write_tx, f);
                    }
                };
                if op != "agent" {
                    send_reply(
                        false,
                        None,
                        Some(RemoteError {
                            status: 400,
                            message: "Unknown request".into(),
                            details: Default::default(),
                        }),
                    );
                    return true;
                }
                let call: AgentCall = match serde_json::from_value(args) {
                    Ok(c) => c,
                    Err(_) => {
                        send_reply(
                            false,
                            None,
                            Some(RemoteError {
                                status: 400,
                                message: "Invalid agent call".into(),
                                details: Default::default(),
                            }),
                        );
                        return true;
                    }
                };
                let handler = self.on_agent.lock().clone();
                let owner = self.owner.clone();
                let target_id = self.target_id.clone();
                tokio::spawn(async move {
                    let result = match handler {
                        Some(h) => h(owner, target_id, call).await,
                        None => Err("Outpost is starting. Try again shortly.".into()),
                    };
                    match result {
                        Ok(val) => send_reply(true, Some(val), None),
                        Err(msg) => send_reply(
                            false,
                            None,
                            Some(RemoteError {
                                status: 400,
                                message: msg.chars().take(4000).collect(),
                                details: Default::default(),
                            }),
                        ),
                    }
                });
                true
            }
            MachineMessage::Credit { stream, bytes } => {
                let sem = {
                    let g = self.inner.lock();
                    g.link
                        .as_ref()
                        .filter(|l| l.id == link_id && l.started)
                        .and_then(|l| l.streams.get(&stream))
                        .and_then(|st| st.send_credit.clone())
                };
                if let Some(sem) = sem
                    && bytes > 0
                {
                    sem.add_permits(bytes as usize);
                }
                true
            }
            MachineMessage::Open { .. } => true,
        }
    }

    fn drop_link(&self, link_id: u64, err: ServerError) {
        let removed = {
            let mut g = self.inner.lock();
            if g.link.as_ref().is_some_and(|l| l.id == link_id) {
                g.link.take()
            } else {
                None
            }
        };
        if let Some(mut link) = removed {
            link.cancel.cancel();
            link.fail_all(err);
        }
    }

    /// Perform an RPC call (`op`, `args`) on this machine with timeout and optional cancellation.
    pub async fn call<T: DeserializeOwned>(
        self: &Arc<Self>,
        op: &str,
        args: Value,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<T> {
        let val = self.call_raw(op, args, timeout, cancel).await?;
        serde_json::from_value(val).map_err(|e| {
            ServerError::bad_gateway(format!("Invalid response from machine for {op}: {e}"))
        })
    }

    pub async fn call_raw(
        self: &Arc<Self>,
        op: &str,
        args: Value,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<Value> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(ServerError::cancelled("The operation was cancelled."));
        }
        let (link_id, write_tx) = self.ensure_connected().await?;
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(ServerError::cancelled("The operation was cancelled."));
        }
        let id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        {
            let mut g = self.inner.lock();
            let Some(link) = g.link.as_mut().filter(|l| l.id == link_id && l.started) else {
                return Err(ServerError::bad_gateway(
                    "The connection to the machine was lost.",
                ));
            };
            link.calls.insert(id.clone(), tx);
        }
        let frame = encode_control(&MachineMessage::Call {
            id: id.clone(),
            op: op.to_owned(),
            args,
        })
        .map_err(|e| ServerError::internal(e.to_string()))?;
        if write_tx.send(frame).await.is_err() {
            if let Some(ref mut l) = self.inner.lock().link
                && l.id == link_id
            {
                l.calls.remove(&id);
            }
            return Err(ServerError::bad_gateway(
                "The connection to the machine was lost.",
            ));
        }

        let cancel_fut = async {
            if let Some(c) = cancel {
                c.cancelled().await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            res = tokio::time::timeout(timeout, rx) => {
                match res {
                    Ok(Ok(inner)) => inner,
                    Ok(Err(_)) => Err(ServerError::bad_gateway("The connection to the machine was lost.")),
                    Err(_) => {
                        if let Some(ref mut l) = self.inner.lock().link
                            && l.id == link_id
                        {
                            l.calls.remove(&id);
                        }
                        Err(ServerError::machine_connection(
                            NO_RESPONSE,
                            StatusCode::GATEWAY_TIMEOUT,
                            NO_RESPONSE,
                            false,
                        ))
                    }
                }
            }
            _ = cancel_fut => {
                if let Some(ref mut l) = self.inner.lock().link
                    && l.id == link_id
                {
                    l.calls.remove(&id);
                }
                Err(ServerError::cancelled("The operation was cancelled."))
            }
        }
    }

    /// Open a multiplexed byte stream (`terminal`, `chat`, `file-read`, `file-receive`).
    pub async fn open(
        self: &Arc<Self>,
        kind: StreamKind,
        args: Value,
        cancel: Option<&CancellationToken>,
    ) -> ServerResult<MachineStream> {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(ServerError::cancelled("The operation was cancelled."));
        }
        let (link_id, write_tx) = self.ensure_connected().await?;
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(ServerError::cancelled("The operation was cancelled."));
        }
        let (stream_id, rx) = {
            let mut g = self.inner.lock();
            let sid = g.next_stream_id;
            g.next_stream_id = g.next_stream_id.wrapping_add(1).max(1);
            let Some(link) = g.link.as_mut().filter(|l| l.id == link_id && l.started) else {
                return Err(ServerError::bad_gateway(
                    "The connection to the machine was lost.",
                ));
            };
            let (tx, rx) = oneshot::channel();
            link.opening.insert(
                sid,
                OpeningStream {
                    tx,
                    paced_send: kind == StreamKind::FileReceive,
                },
            );
            (sid, rx)
        };
        let frame = encode_control(&MachineMessage::Open { stream: stream_id, kind, args })
            .map_err(|e| ServerError::internal(e.to_string()))?;
        if write_tx.send(frame).await.is_err() {
            if let Some(ref mut l) = self.inner.lock().link
                && l.id == link_id
            {
                l.opening.remove(&stream_id);
            }
            return Err(ServerError::bad_gateway(
                "The connection to the machine was lost.",
            ));
        }

        let cancel_fut = async {
            if let Some(c) = cancel {
                c.cancelled().await;
            } else {
                std::future::pending::<()>().await;
            }
        };

        tokio::select! {
            res = rx => match res {
                Ok(inner) => inner,
                Err(_) => Err(ServerError::bad_gateway("The connection to the machine was lost.")),
            },
            _ = cancel_fut => {
                if let Some(ref mut l) = self.inner.lock().link
                    && l.id == link_id
                {
                    l.opening.remove(&stream_id);
                }
                Err(ServerError::cancelled("The operation was cancelled."))
            }
        }
    }

    pub fn restart(&self) {
        let msg = "Outpost machine service was updated. Reconnecting…";
        let removed = self.inner.lock().link.take();
        if let Some(mut link) = removed {
            link.cancel.cancel();
            link.fail_all(ServerError::machine_connection(
                msg,
                StatusCode::SERVICE_UNAVAILABLE,
                msg,
                false,
            ));
        }
    }

    pub fn close(&self) {
        let msg = "Outpost is restarting. Try again shortly.";
        let removed = {
            let mut g = self.inner.lock();
            g.closed = true;
            g.link.take()
        };
        if let Some(mut link) = removed {
            link.cancel.cancel();
            link.fail_all(ServerError::machine_connection(
                msg,
                StatusCode::SERVICE_UNAVAILABLE,
                msg,
                false,
            ));
        }
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Lock-free `DashMap` registry of all active [`MachineConnection`]s keyed by `(user_id, target_id)`.
pub struct Machines {
    secret: String,
    env: Option<HashMap<String, String>>,
    connections: DashMap<(String, String), Arc<MachineConnection>>,
    on_agent: Mutex<Option<AgentHandler>>,
    on_events: Mutex<Option<EventsHandler>>,
}

impl Machines {
    pub fn new(secret: impl Into<String>, env: Option<HashMap<String, String>>) -> Self {
        Self {
            secret: secret.into(),
            env,
            connections: DashMap::new(),
            on_agent: Mutex::new(None),
            on_events: Mutex::new(None),
        }
    }

    pub fn configure(&self, on_agent: Option<AgentHandler>, on_events: Option<EventsHandler>) {
        if on_agent.is_some() {
            *self.on_agent.lock() = on_agent.clone();
        }
        if on_events.is_some() {
            *self.on_events.lock() = on_events.clone();
        }
        for entry in self.connections.iter() {
            entry.value().set_handlers(on_agent.clone(), on_events.clone());
        }
    }

    pub fn get(
        &self,
        owner: &Owner,
        target_id: &str,
        transport: Option<Transport>,
        node_id: &str,
    ) -> Arc<MachineConnection> {
        let key = (owner.user_id.clone(), target_id.to_owned());
        if let Some(existing) = self.connections.get(&key) {
            existing.set_transport(transport);
            return existing.clone();
        }
        let sock = machine_socket(&self.secret, &owner.user_id, node_id);
        let conn = MachineConnection::new(
            sock,
            owner.clone(),
            target_id.to_owned(),
            transport,
            self.env.clone(),
            self.on_agent.lock().clone(),
            self.on_events.lock().clone(),
        );
        self.connections.entry(key).or_insert(conn).clone()
    }

    pub fn is_connected(&self, owner_id: &str, target_id: &str) -> bool {
        self.connections
            .get(&(owner_id.to_owned(), target_id.to_owned()))
            .is_some_and(|c| c.is_connected())
    }

    pub fn forget(&self, owner: &Owner, target_id: &str) {
        let key = (owner.user_id.clone(), target_id.to_owned());
        if let Some((_, conn)) = self.connections.remove(&key) {
            conn.close();
        }
    }

    pub fn close(&self) {
        let keys: Vec<_> = self.connections.iter().map(|e| e.key().clone()).collect();
        for k in keys {
            if let Some((_, conn)) = self.connections.remove(&k) {
                conn.close();
            }
        }
    }
}

/// Convenience helper for simple `{}` args.
pub fn empty_args() -> Value {
    json!({})
}
