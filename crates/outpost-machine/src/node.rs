//! `outpost-terminal node --socket run/node-<32hex>.sock`: the machine end of the single
//! multiplexed connection `outpost-server` maintains to this machine (over SSH stdio or outbound WSS).
//!
//! Speaks `NODE_MAGIC` + 5-byte `'C'`/`'D'` frames with a 4 MiB per-stream sliding credit window,
//! serves all machine RPCs and 4 stream kinds (`terminal`, `chat`, `file-read`, `file-receive`),
//! listens on `run/node-<32hex>.sock` for reverse `agent` MCP calls from running coding tools,
//! and notifies the server whenever `machine.sqlite:machine_events` advances.

use crate::db::MachineDb;
use crate::drivers::driver_status;
use crate::error::{MachineError, MachineResult};
use crate::files::{content_path, list_files, read_file, remove_file, StoredFile};
use crate::history::{
    catalog_async, read_batch_async, read_message_async, HistoryBatchItemRequest,
    HistoryReadMessageRequest,
};
use crate::installation::{
    authorize_node, read_installation, spawn_installation_watcher, valid_node_socket,
};
use crate::ipc::{self, FrameCodec, IpcListener};
use crate::launch::start_terminal;
use crate::providers::{list_providers, remove_provider, save_provider};
use crate::proxies::{list_proxies, remove_proxy, save_proxy, test_proxy};
use crate::search::list_directories;
use crate::session_view::{open_chat_view, open_terminal_view};
use crate::sessions::{
    acknowledge_session, create_session, delete_session, get_session, list_sessions,
    new_session_conversation, switch_session, terminate_session, touch_session, update_session,
};
use crate::software::{inspect_software, install_tool};
#[cfg(unix)]
use crate::ssh_bridge::install_ssh_helpers;
use crate::state::{restrict_umask, StateDir};
use crate::wsl_keepalive::WslKeepalive;
use bytes::{BufMut, Bytes, BytesMut};
use futures_util::StreamExt;
use outpost_protocol::files::{SessionFileSource, MAX_SESSION_FILE_BYTES, MAX_UPLOAD_BYTES};
use outpost_protocol::harness::DriverKind;
use outpost_protocol::frame::{Frame, FrameKind};
use outpost_protocol::machine::{
    ChatStreamArgs, FileReadArgs, FileReadReply, FileReceiveArgs, MachineMessage, RemoteError, StreamKind,
    TerminalStreamArgs, TerminalUpload, MACHINE_PROTOCOL_VERSION, NODE_MAGIC, STREAM_CHUNK_BYTES,
    STREAM_WINDOW_BYTES,
};
use outpost_protocol::osc::is_standalone_agent_tool;
use outpost_protocol::provider::ProviderInput;
use outpost_protocol::proxy::ProxyInput;
use outpost_protocol::session::{SessionInput, SessionUpdate};
use outpost_protocol::terminal::TERMINAL_PROTOCOL_VERSION;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, Mutex, Notify};
use tokio_util::codec::FramedRead;
use uuid::Uuid;

const MAX_PENDING_AGENT_CALLS: usize = 32;
const OUTBOUND_QUEUE_CAP: usize = 512;
const DEFAULT_DELIVERY_COLS: u16 = 120;
const DEFAULT_DELIVERY_ROWS: u16 = 36;

/// Credit-paced outbound byte sender for one multiplexed stream (`'D'` frames).
struct CreditPacer {
    stream_id: u32,
    out_tx: mpsc::Sender<Bytes>,
    inflight: usize,
    closed: bool,
    notify: Arc<Notify>,
}

impl CreditPacer {
    fn new(stream_id: u32, out_tx: mpsc::Sender<Bytes>) -> Arc<Mutex<Self>> {
        Arc::new(Mutex::new(Self {
            stream_id,
            out_tx,
            inflight: 0,
            closed: false,
            notify: Arc::new(Notify::new()),
        }))
    }

    async fn write_chunk(pacer: &Arc<Mutex<Self>>, data: &[u8]) -> bool {
        let mut offset = 0usize;
        while offset < data.len() {
            let end = (offset + STREAM_CHUNK_BYTES).min(data.len());
            let slice = &data[offset..end];
            offset = end;

            let (tx, frame_bytes) = loop {
                let notify = {
                    let mut guard = pacer.lock().await;
                    if guard.closed {
                        return false;
                    }
                    if guard.inflight < STREAM_WINDOW_BYTES {
                        guard.inflight += slice.len();
                        let mut payload = BytesMut::with_capacity(4 + slice.len());
                        payload.put_u32(guard.stream_id);
                        payload.extend_from_slice(slice);
                        let encoded = Frame::data(payload.freeze()).encode();
                        break (guard.out_tx.clone(), encoded);
                    }
                    guard.notify.clone()
                };
                notify.notified().await;
            };

            if tx.send(frame_bytes).await.is_err() {
                return false;
            }
        }
        true
    }

    async fn grant_credit(pacer: &Arc<Mutex<Self>>, bytes: u32) {
        let mut guard = pacer.lock().await;
        guard.inflight = guard.inflight.saturating_sub(bytes as usize);
        guard.notify.notify_waiters();
    }

    async fn close(pacer: &Arc<Mutex<Self>>) {
        let mut guard = pacer.lock().await;
        guard.closed = true;
        guard.notify.notify_waiters();
    }
}

enum StreamCommand {
    Data(Bytes),
    Close(Option<RemoteError>),
    Credit(u32),
}

struct NodeState {
    state: StateDir,
    out_tx: mpsc::Sender<Bytes>,
    streams: Mutex<HashMap<u32, mpsc::UnboundedSender<StreamCommand>>>,
    reverse_calls: Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>,
}

impl NodeState {
    async fn send_control(&self, msg: &MachineMessage) {
        if let Ok(vec) = serde_json::to_vec(msg) {
            let encoded = Frame::control(Bytes::from(vec)).encode();
            let _ = self.out_tx.send(encoded).await;
        }
    }

    async fn close_stream(&self, stream: u32, error: Option<RemoteError>, data: Option<Value>) {
        if self.streams.lock().await.remove(&stream).is_some() {
            self.send_control(&MachineMessage::Close { stream, error, data })
                .await;
        }
    }

    async fn call_server(&self, op: &str, args: Value) -> Result<Value, String> {
        let id = Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        self.reverse_calls.lock().await.insert(id.clone(), tx);
        self.send_control(&MachineMessage::Call {
            id: id.clone(),
            op: op.to_owned(),
            args,
        })
        .await;
        match tokio::time::timeout(Duration::from_secs(135), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("Outpost connection closed.".into()),
            Err(_) => {
                self.reverse_calls.lock().await.remove(&id);
                Err("Outpost tool call timed out.".into())
            }
        }
    }
}

/// Entrypoint for `outpost-terminal node --socket <socket_name>` using stdio.
pub async fn serve_node(state: StateDir, socket_name: &str) -> MachineResult<()> {
    serve_node_io(state, socket_name, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Core multiplexed node loop over arbitrary `AsyncRead` / `AsyncWrite` streams (used both by
/// stdio production entrypoint and in-process integration tests).
pub async fn serve_node_io<R, W>(
    state: StateDir,
    socket_name: &str,
    input: R,
    mut output: W,
) -> MachineResult<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    if !valid_node_socket(socket_name) {
        return Err(MachineError::bad_request("Invalid node socket"));
    }
    let owner = authorize_node(&state, socket_name)?;
    let _node_lock = state.lock("node-runtime", Duration::from_secs(15)).await?;
    if read_installation(&state)?.map(|r| r.generation) != Some(owner.generation.clone()) {
        return Err(MachineError::conflict("Ownership changed."));
    }
    #[cfg(unix)]
    let _ = install_ssh_helpers(&state);

    restrict_umask();
    let mut wsl_keepalive = WslKeepalive::start(&state, "node");
    let mut inst_changed = spawn_installation_watcher(state.clone(), owner.generation.clone());

    // Bind local reverse-agent IPC endpoint atomically.
    let (mut agent_listener, endpoint_inode) = IpcListener::bind_atomic(&state, socket_name)?;

    // Write NODE_MAGIC + initial Hello frame.
    output.write_all(NODE_MAGIC).await?;
    let hello = MachineMessage::Hello {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol: MACHINE_PROTOCOL_VERSION,
        pid: std::process::id(),
    };
    let hello_bytes = Frame::control(Bytes::from(serde_json::to_vec(&hello)?)).encode();
    output.write_all(&hello_bytes).await?;
    output.flush().await?;

    let (out_tx, mut out_rx) = mpsc::channel::<Bytes>(OUTBOUND_QUEUE_CAP);
    let writer_task = tokio::spawn(async move {
        while let Some(buf) = out_rx.recv().await {
            if output.write_all(&buf).await.is_err() {
                break;
            }
            // Drain any immediately ready frames before flushing to reduce syscalls.
            let mut batch = 0usize;
            while batch < 16 {
                match out_rx.try_recv() {
                    Ok(next) => {
                        if output.write_all(&next).await.is_err() {
                            return;
                        }
                        batch += 1;
                    }
                    Err(_) => break,
                }
            }
            if output.flush().await.is_err() {
                break;
            }
        }
    });

    let node = Arc::new(NodeState {
        state: state.clone(),
        out_tx,
        streams: Mutex::new(HashMap::new()),
        reverse_calls: Mutex::new(HashMap::new()),
    });

    // Reverse `agent` IPC accept loop (coding tools calling Outpost MCP tools via this node).
    let agent_node = node.clone();
    let agent_sem = Arc::new(tokio::sync::Semaphore::new(MAX_PENDING_AGENT_CALLS));
    let agent_task = tokio::spawn(async move {
        while let Ok(stream) = agent_listener.accept().await {
            let Ok(permit) = agent_sem.clone().try_acquire_owned() else {
                continue;
            };
            let n = agent_node.clone();
            tokio::spawn(async move {
                let _permit = permit;
                handle_agent_ipc(n, stream).await;
            });
        }
    });

    // Machine events poller: wake server whenever `machine_events.seq` advances.
    let events_node = node.clone();
    let events_task = tokio::spawn(async move {
        let mut last_seq = MachineDb::open(&events_node.state)
            .ok()
            .and_then(|db| db.latest_event_seq().ok())
            .unwrap_or(0);
        let mut interval = tokio::time::interval(Duration::from_millis(250));
        loop {
            interval.tick().await;
            if let Ok(db) = MachineDb::open(&events_node.state)
                && let Ok(seq) = db.latest_event_seq()
                && seq > last_seq
            {
                last_seq = seq;
                events_node.send_control(&MachineMessage::Events).await;
            }
        }
    });

    // Inbound framed stream from `outpost-server`.
    let mut framed_in = FramedRead::new(input, FrameCodec::new());
    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
    #[cfg(unix)]
    let mut sighup =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();

    loop {
        tokio::select! {
            _ = &mut inst_changed => break,
            _ = async {
                #[cfg(unix)]
                if let Some(ref mut s) = sigterm { s.recv().await; }
                else { std::future::pending::<()>().await; }
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            } => break,
            _ = async {
                #[cfg(unix)]
                if let Some(ref mut s) = sighup { s.recv().await; }
                else { std::future::pending::<()>().await; }
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            } => break,
            frame = framed_in.next() => {
                match frame {
                    Some(Ok(f)) => {
                        if f.kind == FrameKind::Control {
                            let Ok(msg) = serde_json::from_slice::<MachineMessage>(&f.payload) else {
                                break;
                            };
                            dispatch_message(node.clone(), msg).await;
                        } else if f.kind == FrameKind::Data && f.payload.len() >= 4 {
                            let stream_id = u32::from_be_bytes([
                                f.payload[0],
                                f.payload[1],
                                f.payload[2],
                                f.payload[3],
                            ]);
                            let data = f.payload.slice(4..);
                            if let Some(tx) = node.streams.lock().await.get(&stream_id).cloned() {
                                let _ = tx.send(StreamCommand::Data(data));
                            }
                        }
                    }
                    Some(Err(_)) | None => break,
                }
            }
        }
    }

    // Cleanup on disconnect (running session drivers outlive the node).
    events_task.abort();
    agent_task.abort();
    for (_, tx) in node.streams.lock().await.drain() {
        let _ = tx.send(StreamCommand::Close(None));
    }
    drop(node);
    let _ = tokio::time::timeout(Duration::from_secs(1), writer_task).await;
    wsl_keepalive.stop();
    // Remove the IPC socket file only if our inode wasn't replaced by a newer node.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let p = state.path(socket_name);
        if let Some(ino) = endpoint_inode
            && std::fs::metadata(&p).ok().map(|m| m.ino()) == Some(ino)
        {
            let _ = std::fs::remove_file(&p);
        }
    }
    #[cfg(not(unix))]
    let _ = endpoint_inode;
    Ok(())
}

async fn handle_agent_ipc(node: Arc<NodeState>, stream: crate::ipc::IpcStream) {
    let (rd, mut wr) = tokio::io::split(stream);
    let max_bytes = crate::mcp::MAX_AGENT_IPC_BYTES;
    let mut reader = BufReader::new(rd.take((max_bytes + 1) as u64));
    let mut line = String::new();
    let read_res = tokio::time::timeout(Duration::from_secs(90), reader.read_line(&mut line)).await;
    let Ok(Ok(n)) = read_res else {
        return;
    };
    if n == 0 {
        return;
    }
    if line.len() > max_bytes {
        let reply = json!({ "ok": false, "message": "Outpost tool call is too large." });
        if let Ok(mut out) = serde_json::to_vec(&reply) {
            out.push(b'\n');
            let _ = wr.write_all(&out).await;
            let _ = wr.shutdown().await;
        }
        return;
    }

    let reply = match serde_json::from_str::<Value>(line.trim_end()) {
        Err(_) => json!({ "ok": false, "message": "Invalid Outpost tool call." }),
        Ok(req) => {
            let session_val = req.get("session");
            let tool = req.get("tool").and_then(Value::as_str);
            let arguments = req.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let valid_session = match (session_val, tool) {
                (Some(Value::Null), Some(t)) => is_standalone_agent_tool(t),
                (Some(Value::String(sid)), Some(_)) => MachineDb::open(&node.state)
                    .ok()
                    .and_then(|db| db.session_exists(sid).ok())
                    .unwrap_or(false),
                _ => false,
            };
            if let Some(tool_name) = tool.filter(|_| valid_session) {
                let session_json = session_val.cloned().unwrap_or(Value::Null);
                match node
                    .call_server(
                        "agent",
                        json!({
                            "session": session_json,
                            "tool": tool_name,
                            "arguments": arguments,
                        }),
                    )
                    .await
                {
                    Ok(data) => json!({ "ok": true, "data": data }),
                    Err(msg) => json!({ "ok": false, "message": msg }),
                }
            } else {
                json!({ "ok": false, "message": "Reconnect this session in Outpost to use Outpost's tools." })
            }
        }
    };
    if let Ok(mut out) = serde_json::to_vec(&reply) {
        out.push(b'\n');
        let _ = wr.write_all(&out).await;
        let _ = wr.shutdown().await;
    }
}

async fn dispatch_message(node: Arc<NodeState>, msg: MachineMessage) {
    match msg {
        MachineMessage::Call { id, op, args } => {
            tokio::spawn(async move {
                match execute_rpc(&node.state, &op, args).await {
                    Ok(data) => {
                        node.send_control(&MachineMessage::Result {
                            id,
                            ok: true,
                            data: Some(data),
                            error: None,
                        })
                        .await;
                    }
                    Err(err) => {
                        node.send_control(&MachineMessage::Result {
                            id,
                            ok: false,
                            data: None,
                            error: Some(err.to_remote_error()),
                        })
                        .await;
                    }
                }
            });
        }
        MachineMessage::Result { id, ok, data, error } => {
            if let Some(tx) = node.reverse_calls.lock().await.remove(&id) {
                if ok {
                    let _ = tx.send(Ok(data.unwrap_or(Value::Null)));
                } else {
                    let msg = error
                        .map(|e| e.message)
                        .unwrap_or_else(|| "Outpost tool call failed.".into());
                    let _ = tx.send(Err(msg));
                }
            }
        }
        MachineMessage::Open { stream, kind, args } => {
            if node.streams.lock().await.contains_key(&stream) {
                node.send_control(&MachineMessage::Close {
                    stream,
                    error: Some(RemoteError {
                        message: "Invalid stream".into(),
                        status: 400,
                        details: Default::default(),
                    }),
                    data: None,
                })
                .await;
                return;
            }
            tokio::spawn(async move {
                if let Err(err) = open_stream(node.clone(), stream, kind, args).await {
                    node.streams.lock().await.remove(&stream);
                    node.send_control(&MachineMessage::Close {
                        stream,
                        error: Some(err.to_remote_error()),
                        data: None,
                    })
                    .await;
                }
            });
        }
        MachineMessage::Close { stream, error, .. } => {
            if let Some(tx) = node.streams.lock().await.get(&stream).cloned() {
                let _ = tx.send(StreamCommand::Close(error));
            }
        }
        MachineMessage::Credit { stream, bytes } => {
            if let Some(tx) = node.streams.lock().await.get(&stream).cloned() {
                let _ = tx.send(StreamCommand::Credit(bytes));
            }
        }
        MachineMessage::Hello { .. } | MachineMessage::Opened { .. } | MachineMessage::Events => {}
    }
}

async fn open_stream(
    node: Arc<NodeState>,
    stream_id: u32,
    kind: StreamKind,
    args: Value,
) -> MachineResult<()> {
    match kind {
        StreamKind::Terminal => {
            let parsed: TerminalStreamArgs = serde_json::from_value(args)?;
            let opened = open_terminal_view(&node.state, &parsed).await?;
            pipe_ipc_stream(node, stream_id, opened.stream).await;
            Ok(())
        }
        StreamKind::Chat => {
            let parsed: ChatStreamArgs = serde_json::from_value(args)?;
            let opened = open_chat_view(&node.state, &parsed).await?;
            pipe_ipc_stream(node, stream_id, opened.stream).await;
            Ok(())
        }
        StreamKind::FileRead => {
            let parsed: FileReadArgs = serde_json::from_value(args)?;
            let _ = MachineDb::open(&node.state)?.require_session(&parsed.session)?;
            let (file, path) = read_file(&node.state, &parsed.session, &parsed.file)?;
            let mut f = tokio::fs::File::open(&path).await?;
            let range = parsed.range.map(|r| r.resolve(file.size));
            let (reply, length) = if let Some(range) = range {
                f.seek(std::io::SeekFrom::Start(range.start)).await?;
                let length = range.end - range.start;
                (FileReadReply::Partial { file, range }, length)
            } else {
                let length = file.size;
                (FileReadReply::Full(file), length)
            };
            let mut f = f.take(length);
            let pacer = CreditPacer::new(stream_id, node.out_tx.clone());
            let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<StreamCommand>();
            node.streams.lock().await.insert(stream_id, cmd_tx);
            node.send_control(&MachineMessage::Opened {
                stream: stream_id,
                data: serde_json::to_value(reply)?,
            })
            .await;

            let pacer_ctrl = pacer.clone();
            let node_ctrl = node.clone();
            let ctrl_task = tokio::spawn(async move {
                while let Some(cmd) = cmd_rx.recv().await {
                    match cmd {
                        StreamCommand::Credit(n) => CreditPacer::grant_credit(&pacer_ctrl, n).await,
                        StreamCommand::Close(_) => {
                            CreditPacer::close(&pacer_ctrl).await;
                            node_ctrl.close_stream(stream_id, None, None).await;
                            break;
                        }
                        StreamCommand::Data(_) => {}
                    }
                }
            });

            let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
            let res: MachineResult<()> = loop {
                match f.read(&mut buf).await {
                    Ok(0) => break Ok(()),
                    Ok(n) => {
                        if !CreditPacer::write_chunk(&pacer, &buf[..n]).await {
                            break Ok(());
                        }
                    }
                    Err(e) => break Err(e.into()),
                }
            };
            ctrl_task.abort();
            match res {
                Ok(()) => node.close_stream(stream_id, None, None).await,
                Err(e) => node.close_stream(stream_id, Some(e.to_remote_error()), None).await,
            }
            Ok(())
        }
        StreamKind::FileReceive => {
            let parsed: FileReceiveArgs = serde_json::from_value(args)?;
            let (source, limit) = if parsed.terminal {
                (SessionFileSource::Uploaded, MAX_UPLOAD_BYTES)
            } else {
                (SessionFileSource::Received, MAX_SESSION_FILE_BYTES)
            };
            if parsed.size > limit {
                return Err(MachineError::payload_too_large("File exceeds the upload limit."));
            }
            let _ = MachineDb::open(&node.state)?.require_session(&parsed.session)?;
            let mut stored = StoredFile::create(
                &node.state,
                &parsed.session,
                &parsed.name,
                source,
            )?;
            let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<StreamCommand>();
            node.streams.lock().await.insert(stream_id, cmd_tx);
            node.send_control(&MachineMessage::Opened {
                stream: stream_id,
                data: if parsed.terminal { json!({ "terminal": true }) } else { Value::Null },
            })
            .await;

            let mut received: u64 = 0;
            let error = loop {
                match cmd_rx.recv().await {
                    Some(StreamCommand::Data(bytes)) => {
                        let len = bytes.len();
                        received += len as u64;
                        if received > parsed.size {
                            break Some(MachineError::bad_request("Upload exceeded its declared size.").to_remote_error());
                        }
                        if let Err(err) = stored.write_chunk(&bytes) {
                            break Some(err.to_remote_error());
                        }
                        node.send_control(&MachineMessage::Credit {
                            stream: stream_id,
                            bytes: len as u32,
                        })
                        .await;
                    }
                    Some(StreamCommand::Credit(_)) => {}
                    Some(StreamCommand::Close(Some(error))) => break Some(error),
                    Some(StreamCommand::Close(None)) if received == parsed.size => break None,
                    _ => break Some(MachineError::bad_request("Incomplete file upload").to_remote_error()),
                }
            };

            if let Some(error) = error {
                stored.abort();
                node.close_stream(stream_id, Some(error), None).await;
            } else {
                match stored.commit().await {
                    Ok(file) => {
                        let reply = if parsed.terminal {
                            let path = content_path(&node.state, &parsed.session, &file)
                                .to_string_lossy().into_owned();
                            crate::commands::files_changed(
                                &node.state, &parsed.session, DriverKind::Terminal, &file,
                            ).await;
                            serde_json::to_value(TerminalUpload { file, path })?
                        } else {
                            serde_json::to_value(file)?
                        };
                        node.close_stream(stream_id, None, Some(reply)).await;
                    }
                    Err(e) => {
                        node.close_stream(stream_id, Some(e.to_remote_error()), None)
                            .await;
                    }
                }
            }
            Ok(())
        }
    }
}

async fn pipe_ipc_stream(
    node: Arc<NodeState>,
    stream_id: u32,
    ipc_stream: crate::session_view::SessionStream,
) {
    let (mut rd, mut wr) = tokio::io::split(ipc_stream);
    let pacer = CreditPacer::new(stream_id, node.out_tx.clone());
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<StreamCommand>();
    node.streams.lock().await.insert(stream_id, cmd_tx);
    node.send_control(&MachineMessage::Opened {
        stream: stream_id,
        data: Value::Null,
    })
    .await;

    // Task: IPC reader -> multiplexed Data frames paced by credit window.
    let pacer_rd = pacer.clone();
    let node_rd = node.clone();
    let rd_task = tokio::spawn(async move {
        let mut buf = vec![0u8; STREAM_CHUNK_BYTES];
        loop {
            match rd.read(&mut buf).await {
                Ok(0) => {
                    node_rd.close_stream(stream_id, None, None).await;
                    break;
                }
                Ok(n) => {
                    if !CreditPacer::write_chunk(&pacer_rd, &buf[..n]).await {
                        break;
                    }
                }
                Err(e) => {
                    node_rd
                        .close_stream(
                            stream_id,
                            Some(RemoteError {
                                message: format!("The session's process is not reachable: {e}"),
                                status: 502,
                                details: Default::default(),
                            }),
                            None,
                        )
                        .await;
                    break;
                }
            }
        }
    });

    // Inbound commands from server -> IPC writer / credit grants.
    let mut queued: VecDeque<Bytes> = VecDeque::new();
    let mut queued_bytes = 0usize;
    while let Some(cmd) = cmd_rx.recv().await {
        match cmd {
            StreamCommand::Credit(bytes) => {
                CreditPacer::grant_credit(&pacer, bytes).await;
            }
            StreamCommand::Data(bytes) => {
                if queued_bytes + bytes.len() > 64 * 1024 * 1024 {
                    node.close_stream(
                        stream_id,
                        Some(RemoteError {
                            message: "The session stopped reading input.".into(),
                            status: 502,
                            details: Default::default(),
                        }),
                        None,
                    )
                    .await;
                    break;
                }
                queued_bytes += bytes.len();
                queued.push_back(bytes);
                while let Some(front) = queued.pop_front() {
                    queued_bytes = queued_bytes.saturating_sub(front.len());
                    if wr.write_all(&front).await.is_err() {
                        break;
                    }
                }
                let _ = wr.flush().await;
            }
            StreamCommand::Close(_) => {
                let _ = tokio::time::timeout(Duration::from_secs(5), wr.shutdown()).await;
                break;
            }
        }
    }

    CreditPacer::close(&pacer).await;
    rd_task.abort();
    node.close_stream(stream_id, None, None).await;
}

async fn terminal_driver_request(
    state: &StateDir,
    session_id: &str,
    message: Value,
) -> MachineResult<Value> {
    let _ = MachineDb::open(state)?.require_session(session_id)?;
    let sock = StateDir::terminal_socket_rel(session_id);
    let stopped = "The session is no longer running in a terminal.";
    let status = driver_status(state, session_id).await?;
    let Some(term) = status.terminal else {
        return Err(MachineError::conflict(stopped));
    };
    if term.protocol != TERMINAL_PROTOCOL_VERSION {
        return Err(MachineError::conflict(
            "The running terminal uses an incompatible machine service. Stop it and start it again.",
        ));
    }
    ipc::request(state, &sock, &message, Duration::from_secs(10))
        .await?
        .ok_or_else(|| MachineError::conflict(stopped))
}

async fn deliver_to_terminal(
    state: &StateDir,
    session_id: &str,
    message: Value,
    start: bool,
) -> MachineResult<Value> {
    if !start {
        let reply = terminal_driver_request(state, session_id, message).await?;
        return Ok(reply.get("delivery").cloned().unwrap_or(Value::Null));
    }
    // Validate the session before deriving a lock filename from `session_id`.
    let _ = MachineDb::open(state)?.require_session(session_id)?;
    let _sess_lock = state
        .lock(&format!("session-{session_id}"), Duration::from_secs(60))
        .await?;
    let record = MachineDb::open(state)?.require_session(session_id)?;
    let status = driver_status(state, &record.id).await?;
    let mut started_here = false;
    match (status.terminal.as_ref(), status.chat.as_ref()) {
        (Some(term), _) => {
            if term.protocol != TERMINAL_PROTOCOL_VERSION {
                return Err(MachineError::conflict(
                    "The running terminal uses an incompatible machine service. Stop it and start it again.",
                ));
            }
        }
        (None, Some(_)) => {
            return Ok(json!({ "useChat": true }));
        }
        (None, None) => {
            if !record.tool.supports_terminal() {
                return Ok(json!({ "useChat": true }));
            }
            start_terminal(
                state,
                &record,
                DEFAULT_DELIVERY_COLS,
                DEFAULT_DELIVERY_ROWS,
                None,
            )
            .await?;
            touch_session(state, &record.id).await?;
            started_here = true;
        }
    }
    let sock = StateDir::terminal_socket_rel(&record.id);
    let reply = ipc::request(state, &sock, &message, Duration::from_secs(10))
        .await?
        .ok_or_else(|| {
            MachineError::conflict(if started_here {
                "The terminal stopped before accepting the message."
            } else {
                "The session is no longer running in a terminal."
            })
        })?;
    Ok(reply.get("delivery").cloned().unwrap_or(Value::Null))
}

async fn execute_rpc(state: &StateDir, op: &str, args: Value) -> MachineResult<Value> {
    match op {
        "proxies.list" => Ok(json!({ "proxies": list_proxies(state)? })),
        "proxies.save" => {
            let input: ProxyInput = serde_json::from_value(args["input"].clone())?;
            let id = args.get("id").and_then(Value::as_str);
            Ok(serde_json::to_value(save_proxy(state, input, id).await?)?)
        }
        "proxies.remove" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            remove_proxy(state, id).await?;
            Ok(json!({}))
        }
        "proxies.test" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            Ok(serde_json::to_value(test_proxy(state, id, None).await?)?)
        }
        "providers.list" => Ok(json!({ "providers": list_providers(state)? })),
        "providers.save" => {
            let input: ProviderInput = serde_json::from_value(args["input"].clone())?;
            let id = args.get("id").and_then(Value::as_str);
            Ok(serde_json::to_value(save_provider(state, input, id).await?)?)
        }
        "providers.remove" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            remove_provider(state, id).await?;
            Ok(json!({}))
        }
        "sessions.list" => Ok(json!({ "sessions": list_sessions(state).await? })),
        "sessions.get" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            Ok(serde_json::to_value(get_session(state, id).await?)?)
        }
        "sessions.create" => {
            let input: SessionInput = serde_json::from_value(args["input"].clone())?;
            let key = args.get("creationKey").and_then(Value::as_str);
            Ok(serde_json::to_value(create_session(state, input, key).await?)?)
        }
        "sessions.update" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            let update: SessionUpdate = serde_json::from_value(args["update"].clone())?;
            Ok(serde_json::to_value(update_session(state, id, update).await?)?)
        }
        "sessions.switch" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            let conv = args.get("conversation").and_then(Value::as_str).unwrap_or("");
            let reclaim = args.get("reclaim").and_then(Value::as_bool).unwrap_or(false);
            Ok(serde_json::to_value(switch_session(state, id, conv, reclaim).await?)?)
        }
        "sessions.newConversation" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            Ok(serde_json::to_value(new_session_conversation(state, id).await?)?)
        }
        "sessions.delete" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            delete_session(state, id).await?;
            Ok(Value::Null)
        }
        "sessions.terminate" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            Ok(serde_json::to_value(terminate_session(state, id).await?)?)
        }
        "sessions.acknowledge" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            let cid = args.get("completionId").and_then(Value::as_str).unwrap_or("");
            Ok(serde_json::to_value(acknowledge_session(state, id, cid).await?)?)
        }
        "sessions.deliver" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            let start = args.get("start").and_then(Value::as_bool).unwrap_or(false);
            deliver_to_terminal(
                state,
                id,
                json!({
                    "type": "deliver",
                    "key": args.get("key"),
                    "text": args.get("text"),
                    "files": args.get("files"),
                }),
                start,
            )
            .await
        }
        "sessions.deliveries" => {
            let id = args.get("id").and_then(Value::as_str).unwrap_or("");
            let keys: Vec<String> = serde_json::from_value(args["keys"].clone())?;
            if keys.len() > 100 {
                return Err(MachineError::bad_request("Invalid delivery query"));
            }
            let request = json!({ "type": "deliveries", "keys": keys });
            match terminal_driver_request(state, id, request).await {
                Ok(reply) => Ok(reply.get("deliveries").cloned().unwrap_or(Value::Null)),
                Err(e) if e.status == 409 => {
                    // The terminal can exit between completing a turn and the next poll.
                    // Return only final receipts. A stopped process cannot make progress.
                    use outpost_protocol::machine::TerminalDeliveryState::{Done, Failed};
                    let receipts: Vec<_> = MachineDb::open(state)?.load_deliveries(id)?
                        .into_iter()
                        .filter(|item| keys.contains(&item.key) && matches!(item.state, Done | Failed))
                        .map(|item| item.to_wire())
                        .collect();
                    Ok(serde_json::to_value(receipts)?)
                }
                Err(e) => Err(e),
            }
        }
        "directories" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or("");
            Ok(serde_json::to_value(list_directories(path)?)?)
        }
        "files.list" => {
            let sid = args.get("session").and_then(Value::as_str).unwrap_or("");
            let _ = MachineDb::open(state)?.require_session(sid)?;
            Ok(serde_json::to_value(list_files(state, sid))?)
        }
        "files.remove" => {
            let sid = args.get("session").and_then(Value::as_str).unwrap_or("");
            let fid = args.get("file").and_then(Value::as_str).unwrap_or("");
            let _ = MachineDb::open(state)?.require_session(sid)?;
            remove_file(state, sid, fid).await?;
            Ok(Value::Null)
        }
        "events" => {
            let after = args.get("after").and_then(Value::as_i64);
            let db = MachineDb::open(state)?;
            Ok(serde_json::to_value(db.read_events(after, 200)?)?)
        }
        "history.catalog" => {
            let sessions = MachineDb::open(state)?.list_sessions()?;
            let after = args.get("after").and_then(Value::as_str).map(str::to_owned);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(100) as usize;
            Ok(serde_json::to_value(catalog_async(sessions, after, limit).await?)?)
        }
        "history.read" => {
            let sessions = MachineDb::open(state)?.list_sessions()?;
            let items: Vec<HistoryBatchItemRequest> = serde_json::from_value(
                args.get("sources").cloned().unwrap_or_else(|| json!([])),
            )?;
            Ok(serde_json::to_value(read_batch_async(sessions, items).await?)?)
        }
        "history.message" => {
            let sessions = MachineDb::open(state)?.list_sessions()?;
            let req: HistoryReadMessageRequest = serde_json::from_value(args)?;
            Ok(serde_json::to_value(read_message_async(sessions, req).await?)?)
        }
        "software.inspect" => {
            let ids: Vec<outpost_protocol::target::SoftwareId> = serde_json::from_value(
                args.get("ids").cloned().unwrap_or_else(|| json!([])),
            )?;
            let marker = args
                .get("marker")
                .and_then(Value::as_str)
                .ok_or_else(|| MachineError::bad_request("Missing inspection marker"))?;
            Ok(serde_json::to_value(inspect_software(state, &ids, marker).await?)?)
        }
        "software.install" => {
            let id: outpost_protocol::target::SoftwareId = serde_json::from_value(
                args.get("id").cloned().unwrap_or(Value::Null),
            )?;
            Ok(serde_json::to_value(install_tool(state, id).await?)?)
        }
        _ => Err(MachineError::bad_request("Unknown machine operation")),
    }
}
