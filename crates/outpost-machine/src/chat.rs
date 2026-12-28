//! `outpost-terminal chat-serve`: persistent ACP v1 client host owning one managed
//! session's coding agent, prompt queue, compacting `ChatJournal`, permissions,
//! activity state, loopback proxy tunnel, and multi-viewer IPC streaming.

use crate::activity::{make_activity, same_activity, save_activity};
use crate::db::{record_event_best_effort, MachineDb};
use crate::error::{MachineError, MachineResult};
use crate::files::{content_path, file_link, files_dir};
use crate::ipc::{FrameCodec, IpcListener, IpcStream};
use crate::launch::ChatServeConfig;
use crate::processes::platform_command;
use crate::proxies::open_session_proxy;
use crate::sessions::follow_conversation;
use crate::state::{
    ensure_private_dir, now_iso, read_stdin_json_bounded, restrict_umask, sha256_hex, StateDir,
};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use bytes::Bytes;
use futures_util::StreamExt;
use outpost_protocol::activity::{ActivityState, BlockedKind, SessionActivity};
use outpost_protocol::chat::{
    bounded_value, AgentIdentity, ChatEntryBody, ChatHostMessage, ChatHostState, ChatHostStatus,
    ChatInfo, ChatJournal, ChatOrigin, ChatUsage, HistoryPhase, InstructionsStatus, NoticeLevel,
    CHAT_HOST_IDLE_MS, CHAT_HOST_PROTOCOL_VERSION, CHAT_MAX_FILES, CHAT_MAX_IMAGE_BYTES,
    CHAT_MAX_QUEUE,
};
use outpost_protocol::files::{is_session_file_id, SessionFile};
use outpost_protocol::frame::{Frame, FrameKind, MAX_FRAME_BYTES};
use outpost_protocol::harness::DriverKind;
use outpost_protocol::machine::MachineEvent;
use outpost_protocol::validate::{is_key_id, is_uuid_lower};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::time::Instant;
use tokio_util::codec::FramedRead;
use uuid::Uuid;

const ACP_PROTOCOL_VERSION: u32 = 1;
const VIEWER_MAX_PENDING_BYTES: usize = 64 * 1024 * 1024;

/// Extract the `SessionFile` embedded in an Outpost ACP `resource_link` block.
pub fn linked_file(block: &Value) -> Option<SessionFile> {
    if block.get("type").and_then(Value::as_str) != Some("resource_link") {
        return None;
    }
    let file_val = block
        .get("_meta")
        .and_then(|m| m.get("outpost"))
        .and_then(|o| o.get("file"))?;
    serde_json::from_value(file_val.clone()).ok()
}

/// Strip inline image/audio/blob bytes from a prompt block before storing it in `ChatJournal`.
pub fn journal_block(block: &Value) -> Value {
    let Some(obj) = block.as_object() else {
        return bounded_value(block.clone(), 0);
    };
    let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
    if kind == "image" || kind == "audio" {
        let omitted = obj.get("data").and_then(Value::as_str).map(|s| s.len()).unwrap_or(0);
        let mut next = obj.clone();
        next.insert("data".into(), Value::String(String::new()));
        let mut meta = next
            .get("_meta")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        meta.insert("outpost".into(), json!({ "omittedBytes": omitted }));
        next.insert("_meta".into(), Value::Object(meta));
        return Value::Object(next);
    }
    if kind == "resource"
        && let Some(res) = obj.get("resource").and_then(Value::as_object)
        && res.contains_key("blob")
    {
        let mut next = obj.clone();
        let mut next_res = res.clone();
        next_res.insert("blob".into(), Value::String(String::new()));
        next.insert("resource".into(), Value::Object(next_res));
        return Value::Object(next);
    }
    bounded_value(block.clone(), 0)
}

/// Keep message text as sent, images the agent produced up to 5 MiB, and bounded tool reports.
fn kept_update(update: Value) -> Value {
    let Some(obj) = update.as_object() else {
        return update;
    };
    let kind = obj.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
    if kind == "agent_thought_chunk" {
        return update;
    }
    if kind == "user_message_chunk" || kind == "agent_message_chunk" {
        if let Some(content) = obj.get("content") {
            let ctype = content.get("type").and_then(Value::as_str).unwrap_or("");
            let keep = ctype == "text"
                || (kind == "agent_message_chunk"
                    && ctype == "image"
                    && content
                        .get("data")
                        .and_then(Value::as_str)
                        .is_some_and(|d| d.len() <= CHAT_MAX_IMAGE_BYTES));
            if keep {
                return update;
            }
            let mut next = obj.clone();
            next.insert("content".into(), journal_block(content));
            return Value::Object(next);
        }
        return update;
    }
    bounded_value(update, 0)
}

fn describe_rpc_error(code: Option<i64>, message: &str, data: Option<&Value>) -> String {
    let details = data
        .and_then(|d| d.get("details"))
        .and_then(Value::as_str)
        .map(|s| format!(": {s}"))
        .unwrap_or_default();
    let full = if code == Some(-32000) {
        format!("Sign in to this coding tool on the machine first{details}")
    } else {
        format!("{message}{details}")
    };
    full.chars().take(2000).collect()
}

fn valid_launch(config: &ChatServeConfig) -> bool {
    let valid_sock = config
        .socket
        .strip_prefix("chats/")
        .and_then(|s| s.strip_suffix(".sock"))
        .is_some_and(is_uuid_lower);
    valid_sock
        && is_uuid_lower(&config.session)
        && !config.command.is_empty()
        && config.command.iter().all(|p| !p.is_empty())
        && Path::new(&config.cwd).is_absolute()
        && config.resume.as_ref().is_none_or(|r| r.len() <= 256)
        && config
            .instructions
            .as_ref()
            .is_none_or(|s| s.len() <= 32_000)
        && config.model.as_ref().is_none_or(|m| m.len() <= 200)
        && config.reasoning_effort.as_ref().is_none_or(|e| e.len() <= 64)
        && config.mode.as_ref().is_none_or(|m| m.len() <= 200)
}

fn validate_prompt(prompt: Option<&Value>, files: Option<&Value>) -> Result<(Vec<Value>, Vec<String>), String> {
    let Some(blocks) = prompt.and_then(Value::as_array) else {
        return Err("Invalid message.".into());
    };
    if blocks.len() > 64 {
        return Err("Invalid message.".into());
    }
    let Some(file_arr) = files.and_then(Value::as_array) else {
        return Err("Invalid attachments.".into());
    };
    if file_arr.len() > CHAT_MAX_FILES {
        return Err(format!("Attach at most {CHAT_MAX_FILES} files at once."));
    }
    let mut file_ids = Vec::with_capacity(file_arr.len());
    let mut seen_files = HashSet::new();
    for item in file_arr {
        let Some(id) = item.as_str().filter(|s| is_session_file_id(s)) else {
            return Err("Invalid attachments.".into());
        };
        if seen_files.insert(id.to_owned()) {
            file_ids.push(id.to_owned());
        }
    }
    let mut text_len = 0usize;
    let mut clean_blocks = Vec::with_capacity(blocks.len());
    for block in blocks {
        let Some(obj) = block.as_object() else {
            return Err("Invalid message.".into());
        };
        if obj.get("type").and_then(Value::as_str) != Some("text") {
            return Err("Invalid message.".into());
        }
        let Some(t) = obj.get("text").and_then(Value::as_str) else {
            return Err("Invalid message.".into());
        };
        text_len += t.len();
        clean_blocks.push(block.clone());
    }
    if text_len > 256 * 1024 {
        return Err("Messages must fit within 256 KiB of text.".into());
    }
    if text_len == 0 && file_ids.is_empty() {
        return Err("Write a message first.".into());
    }
    Ok((clean_blocks, file_ids))
}

#[derive(Debug)]
enum WriterCmd {
    Packet(Bytes),
    Shutdown,
}

struct ViewerWriter {
    tx: mpsc::UnboundedSender<WriterCmd>,
    queued_bytes: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
    ending: bool,
}

impl ViewerWriter {
    fn spawn(mut wr: tokio::io::WriteHalf<IpcStream>) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<WriterCmd>();
        let queued_bytes = Arc::new(AtomicUsize::new(0));
        let closed = Arc::new(AtomicBool::new(false));
        let qb = queued_bytes.clone();
        let cl = closed.clone();
        tokio::spawn(async move {
            while let Some(cmd) = rx.recv().await {
                match cmd {
                    WriterCmd::Packet(bytes) => {
                        let len = bytes.len();
                        let ok = tokio::time::timeout(
                            Duration::from_secs(30),
                            wr.write_all(&bytes),
                        )
                        .await;
                        qb.fetch_sub(len, Ordering::SeqCst);
                        if !matches!(ok, Ok(Ok(()))) {
                            break;
                        }
                    }
                    WriterCmd::Shutdown => {
                        let _ = wr.flush().await;
                        let _ = wr.shutdown().await;
                        break;
                    }
                }
            }
            cl.store(true, Ordering::SeqCst);
        });
        Self { tx, queued_bytes, closed, ending: false }
    }

    fn send_json(&mut self, msg: &Value) {
        if self.ending || self.closed.load(Ordering::Relaxed) {
            return;
        }
        let Ok(payload) = serde_json::to_vec(msg) else {
            return;
        };
        if payload.len() > MAX_FRAME_BYTES {
            let err_payload = serde_json::to_vec(
                &json!({ "type": "error", "message": "This conversation is too large to send." }),
            )
            .unwrap_or_default();
            let _ = self
                .tx
                .send(WriterCmd::Packet(Frame::control(Bytes::from(err_payload)).encode()));
            self.end();
            return;
        }
        let packet = Frame::control(Bytes::from(payload)).encode();
        let len = packet.len();
        let prev = self.queued_bytes.fetch_add(len, Ordering::SeqCst);
        if prev + len > VIEWER_MAX_PENDING_BYTES {
            self.queued_bytes.fetch_sub(len, Ordering::SeqCst);
            self.closed.store(true, Ordering::SeqCst);
            self.end();
            return;
        }
        if self.tx.send(WriterCmd::Packet(packet)).is_err() {
            self.queued_bytes.fetch_sub(len, Ordering::SeqCst);
            self.closed.store(true, Ordering::SeqCst);
        }
    }

    fn send_msg(&mut self, msg: &ChatHostMessage) {
        if let Ok(v) = serde_json::to_value(msg) {
            self.send_json(&v);
        }
    }

    fn end(&mut self) {
        if self.ending {
            return;
        }
        self.ending = true;
        let _ = self.tx.send(WriterCmd::Shutdown);
    }
}

struct ViewerConn {
    greeted: bool,
    connected_at: Instant,
    writer: ViewerWriter,
}

struct QueuedTurn {
    turn: String,
    key: Option<String>,
    origin: ChatOrigin,
    prompt: Vec<Value>,
}

struct PendingPermission {
    turn: String,
    options: Vec<Value>,
    rpc_id: Value,
}

type AcpWaiterErr = (Option<i64>, String, Option<Value>);
type AcpWaiters = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, AcpWaiterErr>>>>>;

/// Lightweight bidirectional NDJSON JSON-RPC 2.0 transport to the ACP agent child process.
#[derive(Clone)]
struct AcpTransport {
    write_tx: mpsc::UnboundedSender<String>,
    waiters: AcpWaiters,
    next_id: Arc<AtomicU64>,
    closed: Arc<AtomicBool>,
}

impl AcpTransport {
    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        if self.closed.load(Ordering::Relaxed) {
            return Err("The coding tool closed its connection.".into());
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = oneshot::channel();
        self.waiters.lock().await.insert(id, tx);
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let Ok(line) = serde_json::to_string(&msg) else {
            self.waiters.lock().await.remove(&id);
            return Err("Failed to serialize ACP request.".into());
        };
        if self.write_tx.send(line).is_err() {
            self.waiters.lock().await.remove(&id);
            return Err("The coding tool closed its input.".into());
        }
        match rx.await {
            Ok(Ok(val)) => Ok(val),
            Ok(Err((code, msg, data))) => Err(describe_rpc_error(code, &msg, data.as_ref())),
            Err(_) => Err("The coding tool closed its connection.".into()),
        }
    }

    fn notify(&self, method: &str, params: Value) {
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        if let Ok(line) = serde_json::to_string(&msg) {
            let _ = self.write_tx.send(line);
        }
    }

    fn reply_result(&self, id: Value, result: Value) {
        let msg = json!({ "jsonrpc": "2.0", "id": id, "result": result });
        if let Ok(line) = serde_json::to_string(&msg) {
            let _ = self.write_tx.send(line);
        }
    }

    fn reply_error(&self, id: Value, code: i64, message: &str) {
        let msg = json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } });
        if let Ok(line) = serde_json::to_string(&msg) {
            let _ = self.write_tx.send(line);
        }
    }
}

enum ChatEvent {
    Accepted(IpcStream),
    Frame(u64, Frame),
    Disconnected(u64),
    AgentStderr(String),
    AgentNotification { method: String, params: Value },
    AgentRequest { id: Value, method: String, params: Value },
    AgentStdoutClosed,
    AgentExited { code: Option<i32>, signal: Option<i32> },
    OpenReady {
        agent_info: AgentIdentity,
        images: bool,
        instructions: InstructionsStatus,
        lifecycle: Value,
        session_id: String,
        modes: Option<Value>,
        config: Vec<Value>,
        warnings: Vec<String>,
        resumed: bool,
    },
    OpenHistoryPhase(HistoryPhase),
    OpenFailed(String),
    TurnFinished {
        turn: String,
        stop_reason: String,
        error: Option<String>,
        connection_closed: bool,
    },
    ViewerActionDone {
        conn_id: u64,
        req_id: String,
        ok: bool,
        message: Option<String>,
        new_config: Option<Vec<Value>>,
        new_mode: Option<String>,
        started_new: Option<(String, Option<Value>, Vec<Value>)>,
    },
    FlushInfo,
    IdleTimeout,
    ConnectionCloseGrace,
    StopRequested,
}

/// Entrypoint for `outpost-terminal chat-serve` (reads JSON config from stdin).
pub async fn serve_chat(state: StateDir) -> MachineResult<()> {
    restrict_umask();
    let config: ChatServeConfig = read_stdin_json_bounded(1024 * 1024)?;
    serve_chat_with_config(state, config, Duration::from_millis(CHAT_HOST_IDLE_MS)).await
}

/// Run the persistent ACP chat host daemon until stopped, idle, or agent exits.
pub async fn serve_chat_with_config(
    state: StateDir,
    config: ChatServeConfig,
    idle_duration: Duration,
) -> MachineResult<()> {
    if !valid_launch(&config) {
        return Err(MachineError::bad_request("Invalid chat configuration"));
    }

    ensure_private_dir(&state.path("chats"))?;
    let mut listener = IpcListener::bind(&state, &config.socket)?;

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel::<ChatEvent>();
    let accept_tx = ev_tx.clone();
    let accept_task = tokio::spawn(async move {
        while let Ok(stream) = listener.accept().await {
            if accept_tx.send(ChatEvent::Accepted(stream)).is_err() {
                break;
            }
        }
    });

    // OS signal handlers: ignore SIGHUP; clean stop on SIGTERM/SIGINT.
    let sig_tx = ev_tx.clone();
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            let mut sighup =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup()).ok();
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            let mut sigint =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();
            loop {
                tokio::select! {
                    _ = async {
                        if let Some(ref mut s) = sighup { s.recv().await; }
                        else { std::future::pending::<()>().await; }
                    } => {}
                    _ = async {
                        if let Some(ref mut s) = sigterm { s.recv().await; }
                        else { std::future::pending::<()>().await; }
                    } => { let _ = sig_tx.send(ChatEvent::StopRequested); break; }
                    _ = async {
                        if let Some(ref mut s) = sigint { s.recv().await; }
                        else { std::future::pending::<()>().await; }
                    } => { let _ = sig_tx.send(ChatEvent::StopRequested); break; }
                }
            }
        }
        #[cfg(not(unix))]
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = sig_tx.send(ChatEvent::StopRequested);
        }
    });

    record_event_best_effort(
        &state,
        MachineEvent::Started {
            at: now_iso(),
            session: config.session.clone(),
            driver: DriverKind::Chat,
        },
    );

    let instance = Uuid::new_v4().to_string();
    let mut journal = ChatJournal::default();
    let mut seen: Vec<String> = MachineDb::open(&state)
        .ok()
        .and_then(|db| db.read_activity(&config.session).ok().flatten())
        .map(|(_, s)| s)
        .unwrap_or_default();
    let mut activity_at = now_iso();
    let mut info = ChatInfo {
        native_terminal: None,
        state: ChatHostState::Starting,
        error: None,
        agent: None,
        native_id: config.resume.clone(),
        modes: None,
        config: Vec::new(),
        commands: Vec::new(),
        usage: None,
        images: false,
        instructions: InstructionsStatus::None,
        activity: make_activity(ActivityState::Idle, None, None, Some(activity_at.clone()), None, None),
    };

    let mut queue: VecDeque<QueuedTurn> = VecDeque::new();
    let mut key_order: VecDeque<String> = VecDeque::new();
    let mut keys: HashMap<String, String> = HashMap::new();
    let mut running: Option<QueuedTurn> = None;
    let mut last_turn: Option<String> = None;
    let mut unseen: Option<(String, String)> = None;
    let mut failure: Option<String> = None;
    let mut lifecycle: Option<Value> = None;
    let mut session_id = String::new();
    let mut stderr_tail = String::new();
    let mut loading = false;
    let ended = false;
    let mut exit_code: Option<i32> = None;

    let mut permissions: HashMap<String, PendingPermission> = HashMap::new();
    let mut conns: HashMap<u64, ViewerConn> = HashMap::new();
    let mut next_conn_id: u64 = 1;

    let mut info_timer: Option<tokio::task::JoinHandle<()>> = None;
    let mut idle_timer: Option<tokio::task::JoinHandle<()>> = None;
    let mut close_grace_timer: Option<tokio::task::JoinHandle<()>> = None;

    // Optional loopback proxy for this host's lifetime.
    let proxy = match config.proxy.as_deref() {
        Some(pid) => match open_session_proxy(&state, pid).await {
            Ok(p) => Some(p),
            Err(e) => {
                let _ = ev_tx.send(ChatEvent::OpenFailed(e.message));
                None
            }
        },
        None => None,
    };

    // Spawn the ACP agent subprocess + background initialization handshake.
    let mut child_handle: Option<Child> = None;
    let mut transport: Option<AcpTransport> = None;

    if config.proxy.is_none() || proxy.is_some() {
        let mut agent_env = config.env.clone();
        if let Some(ref p) = proxy
            && let Ok(pe) = p.environment()
        {
            for (k, v) in pe {
                agent_env.insert(k, v);
            }
        }
        let (prog, argv) = platform_command(Path::new(&config.command[0]), &config.command[1..]);
        let mut cmd = Command::new(&prog);
        cmd.args(&argv)
            .current_dir(&config.cwd)
            .env_clear()
            .envs(&agent_env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(false);
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        match cmd.spawn() {
            Err(err) => {
                let _ = ev_tx.send(ChatEvent::OpenFailed(format!(
                    "Could not start the coding tool: {err}"
                )));
            }
            Ok(mut child) => {
                let mut stdin = child.stdin.take().expect("piped stdin");
                let stdout = child.stdout.take().expect("piped stdout");
                let mut stderr = child.stderr.take().expect("piped stderr");

                // Forward & buffer stderr.
                let err_tx = ev_tx.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    loop {
                        match stderr.read(&mut buf).await {
                            Ok(0) | Err(_) => break,
                            Ok(n) => {
                                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                                eprint!("{text}");
                                let _ = err_tx.send(ChatEvent::AgentStderr(text));
                            }
                        }
                    }
                });

                // Stdin writer task.
                let (write_tx, mut write_rx) = mpsc::unbounded_channel::<String>();
                tokio::spawn(async move {
                    while let Some(mut line) = write_rx.recv().await {
                        line.push('\n');
                        if stdin.write_all(line.as_bytes()).await.is_err() {
                            break;
                        }
                        let _ = stdin.flush().await;
                    }
                    let _ = stdin.shutdown().await;
                });

                let waiters: AcpWaiters = Arc::new(Mutex::new(HashMap::new()));
                let closed = Arc::new(AtomicBool::new(false));
                let tp = AcpTransport {
                    write_tx,
                    waiters: waiters.clone(),
                    next_id: Arc::new(AtomicU64::new(0)),
                    closed: closed.clone(),
                };

                // Stdout NDJSON reader task.
                let out_tx = ev_tx.clone();
                let w_read = waiters.clone();
                let c_read = closed.clone();
                tokio::spawn(async move {
                    let mut reader = BufReader::new(stdout);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line).await {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                let trimmed = line.trim();
                                if trimmed.is_empty() {
                                    continue;
                                }
                                let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) else {
                                    continue;
                                };
                                let has_id = obj.contains_key("id");
                                let has_method = obj.get("method").and_then(Value::as_str).is_some();
                                if has_id && !has_method {
                                    if let Some(id_num) = obj.get("id").and_then(Value::as_u64)
                                        && let Some(tx) = w_read.lock().await.remove(&id_num)
                                    {
                                        if let Some(err) = obj.get("error") {
                                            let code = err.get("code").and_then(Value::as_i64);
                                            let msg = err
                                                .get("message")
                                                .and_then(Value::as_str)
                                                .unwrap_or("ACP error")
                                                .to_owned();
                                            let data = err.get("data").cloned();
                                            let _ = tx.send(Err((code, msg, data)));
                                        } else {
                                            let _ = tx.send(Ok(obj.get("result").cloned().unwrap_or(Value::Null)));
                                        }
                                    }
                                } else if has_id && has_method {
                                    let id = obj["id"].clone();
                                    let method = obj["method"].as_str().unwrap_or("").to_owned();
                                    let params = obj.get("params").cloned().unwrap_or(Value::Null);
                                    let _ = out_tx.send(ChatEvent::AgentRequest { id, method, params });
                                } else if has_method {
                                    let method = obj["method"].as_str().unwrap_or("").to_owned();
                                    let params = obj.get("params").cloned().unwrap_or(Value::Null);
                                    let _ = out_tx.send(ChatEvent::AgentNotification { method, params });
                                }
                            }
                        }
                    }
                    c_read.store(true, Ordering::SeqCst);
                    let mut wg = w_read.lock().await;
                    for (_, tx) in wg.drain() {
                        let _ = tx.send(Err((None, "The coding tool closed its connection.".into(), None)));
                    }
                    let _ = out_tx.send(ChatEvent::AgentStdoutClosed);
                });

                // Spawn initialize + session/new or session/load handshake.
                let tp_init = tp.clone();
                let cfg_init = config.clone();
                let st_init = state.clone();
                let init_tx = ev_tx.clone();
                tokio::spawn(async move {
                    let res = run_agent_handshake(&st_init, &cfg_init, &tp_init, &init_tx).await;
                    match res {
                        Ok(ready_ev) => {
                            let _ = init_tx.send(ready_ev);
                        }
                        Err(msg) => {
                            let _ = init_tx.send(ChatEvent::OpenFailed(msg));
                        }
                    }
                });

                transport = Some(tp);
                child_handle = Some(child);
            }
        }
    }

    // Periodic 1s timer to prune un-greeted connections after 10s AND reap child exit.
    let mut housekeep = tokio::time::interval(Duration::from_millis(250));

    let derive_activity = |info: &ChatInfo,
                           activity_at: &str,
                           permissions: &HashMap<String, PendingPermission>,
                           running: &Option<QueuedTurn>,
                           queue: &VecDeque<QueuedTurn>,
                           failure: &Option<String>,
                           unseen: &Option<(String, String)>|
     -> SessionActivity {
        let ts = Some(activity_at.to_owned());
        if info.state == ChatHostState::Failed
            || (info.state == ChatHostState::Exited && info.error.is_some())
        {
            return make_activity(ActivityState::Error, None, None, ts, None, info.error.clone());
        }
        if info.state == ChatHostState::Exited {
            return make_activity(ActivityState::Idle, None, None, ts, None, None);
        }
        if !permissions.is_empty() {
            return make_activity(
                ActivityState::Waiting,
                Some(BlockedKind::Permission),
                None,
                ts,
                None,
                Some("Waiting for your approval".into()),
            );
        }
        if running.is_some() || !queue.is_empty() {
            return make_activity(ActivityState::Working, None, None, ts, None, None);
        }
        if let Some(err) = failure {
            return make_activity(ActivityState::Error, None, None, ts, None, Some(err.clone()));
        }
        if let Some((_, cid)) = unseen {
            return make_activity(ActivityState::Finished, None, None, ts, Some(cid.clone()), None);
        }
        make_activity(ActivityState::Idle, None, None, ts, None, None)
    };

    let broadcast_msg = |conns: &mut HashMap<u64, ViewerConn>, msg: &ChatHostMessage| {
        if let Ok(val) = serde_json::to_value(msg) {
            for conn in conns.values_mut() {
                if conn.greeted {
                    conn.writer.send_json(&val);
                }
            }
        }
    };

    let make_status = |conns: &HashMap<u64, ViewerConn>,
                       info: &ChatInfo,
                       revision: u64|
     -> ChatHostMessage {
        let clients = conns.values().filter(|c| c.greeted).count();
        ChatHostMessage::Status(ChatHostStatus {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            protocol: CHAT_HOST_PROTOCOL_VERSION,
            pid: std::process::id(),
            clients,
            revision,
            state: info.state,
            native_id: info.native_id.clone(),
            activity: info.activity.clone(),
        })
    };

    let schedule_rest = |ended: bool,
                         info: &ChatInfo,
                         conns: &HashMap<u64, ViewerConn>,
                         idle_timer: &mut Option<tokio::task::JoinHandle<()>>,
                         ev_tx: &mpsc::UnboundedSender<ChatEvent>| {
        if let Some(h) = idle_timer.take() {
            h.abort();
        }
        let resting = info.state == ChatHostState::Ready
            && matches!(info.activity.state, ActivityState::Idle | ActivityState::Error)
            && !conns.values().any(|c| c.greeted);
        if ended || !resting {
            return;
        }
        let tx = ev_tx.clone();
        *idle_timer = Some(tokio::spawn(async move {
            tokio::time::sleep(idle_duration).await;
            let _ = tx.send(ChatEvent::IdleTimeout);
        }));
    };

    let notify_info = |now: bool,
                       info: &ChatInfo,
                       conns: &mut HashMap<u64, ViewerConn>,
                       info_timer: &mut Option<tokio::task::JoinHandle<()>>,
                       ev_tx: &mpsc::UnboundedSender<ChatEvent>| {
        if now {
            if let Some(h) = info_timer.take() {
                h.abort();
            }
            broadcast_msg(conns, &ChatHostMessage::Info { info: info.clone() });
        } else if info_timer.is_none() {
            let tx = ev_tx.clone();
            *info_timer = Some(tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let _ = tx.send(ChatEvent::FlushInfo);
            }));
        }
    };

    let record_entry = |journal: &mut ChatJournal,
                        conns: &mut HashMap<u64, ViewerConn>,
                        body: ChatEntryBody| {
        let entry = journal.record(body, now_iso());
        broadcast_msg(conns, &ChatHostMessage::Entry { entry });
    };

    // Pump the next queued prompt onto the ACP connection if ready and idle.
    let pump_queue = |ended: bool,
                      info: &mut ChatInfo,
                      activity_at: &mut String,
                      seen: &[String],
                      running: &mut Option<QueuedTurn>,
                      last_turn: &mut Option<String>,
                      queue: &mut VecDeque<QueuedTurn>,
                      permissions: &HashMap<String, PendingPermission>,
                      failure: &Option<String>,
                      unseen: &Option<(String, String)>,
                      transport: &Option<AcpTransport>,
                      session_id: &str,
                      journal: &mut ChatJournal,
                      conns: &mut HashMap<u64, ViewerConn>,
                      info_timer: &mut Option<tokio::task::JoinHandle<()>>,
                      idle_timer: &mut Option<tokio::task::JoinHandle<()>>,
                      ev_tx: &mpsc::UnboundedSender<ChatEvent>| {
        if ended || running.is_some() || info.state != ChatHostState::Ready {
            return;
        }
        let Some(tp) = transport.clone() else {
            return;
        };
        let Some(next) = queue.pop_front() else {
            return;
        };
        let turn_id = next.turn.clone();
        let prompt_blocks = inline_prompt_images(&state, &config.session, info.images, &next.prompt);
        *last_turn = Some(turn_id.clone());
        *running = Some(next);
        record_entry(journal, conns, ChatEntryBody::Started { turn: turn_id.clone() });

        let next_act = derive_activity(info, activity_at, permissions, running, queue, failure, unseen);
        if !same_activity(&next_act, &info.activity) {
            *activity_at = now_iso();
            info.activity = derive_activity(info, activity_at, permissions, running, queue, failure, unseen);
            save_activity(&state, &config.session, &info.activity, seen);
            notify_info(true, info, conns, info_timer, ev_tx);
            schedule_rest(ended, info, conns, idle_timer, ev_tx);
        }

        let sid = session_id.to_owned();
        let tx = ev_tx.clone();
        tokio::spawn(async move {
            let res = tp
                .request(
                    "session/prompt",
                    json!({ "sessionId": sid, "prompt": prompt_blocks }),
                )
                .await;
            let closed = tp.closed.load(Ordering::Relaxed);
            match res {
                Ok(val) => {
                    let stop_reason = val
                        .get("stopReason")
                        .and_then(Value::as_str)
                        .unwrap_or("end_turn")
                        .to_owned();
                    let _ = tx.send(ChatEvent::TurnFinished {
                        turn: turn_id,
                        stop_reason,
                        error: None,
                        connection_closed: false,
                    });
                }
                Err(msg) => {
                    let _ = tx.send(ChatEvent::TurnFinished {
                        turn: turn_id,
                        stop_reason: "error".into(),
                        error: Some(msg),
                        connection_closed: closed,
                    });
                }
            }
        });
    };

    // Main authoritative event loop.
    loop {
        tokio::select! {
            _ = housekeep.tick() => {
                // Poll child process exit without blocking.
                if let Some(ref mut ch) = child_handle
                    && let Ok(Some(status)) = ch.try_wait()
                {
                    let code = status.code();
                    #[cfg(unix)]
                    let sig = std::os::unix::process::ExitStatusExt::signal(&status);
                    #[cfg(not(unix))]
                    let sig: Option<i32> = None;
                    let _ = ev_tx.send(ChatEvent::AgentExited { code, signal: sig });
                    child_handle = None;
                }
                // Drop un-greeted connections older than 10s.
                let now = Instant::now();
                let stale: Vec<u64> = conns
                    .iter()
                    .filter(|(_, c)| !c.greeted && now.duration_since(c.connected_at) >= Duration::from_secs(10))
                    .map(|(&id, _)| id)
                    .collect();
                for id in stale {
                    if let Some(mut c) = conns.remove(&id) {
                        c.writer.end();
                    }
                }
            }
            maybe_ev = ev_rx.recv() => {
                let Some(ev) = maybe_ev else { break; };
                match ev {
                    ChatEvent::Accepted(stream) => {
                        let conn_id = next_conn_id;
                        next_conn_id += 1;
                        let (rd, wr) = tokio::io::split(stream);
                        let writer = ViewerWriter::spawn(wr);
                        conns.insert(conn_id, ViewerConn { greeted: false, connected_at: Instant::now(), writer });
                        let tx = ev_tx.clone();
                        tokio::spawn(async move {
                            let mut framed = FramedRead::new(rd, FrameCodec::new());
                            while let Some(item) = framed.next().await {
                                match item {
                                    Ok(frame) => {
                                        if tx.send(ChatEvent::Frame(conn_id, frame)).is_err() {
                                            break;
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                            let _ = tx.send(ChatEvent::Disconnected(conn_id));
                        });
                    }
                    ChatEvent::Disconnected(conn_id) => {
                        conns.remove(&conn_id);
                        schedule_rest(ended, &info, &conns, &mut idle_timer, &ev_tx);
                    }
                    ChatEvent::AgentStderr(chunk) => {
                        stderr_tail.push_str(&chunk);
                        if stderr_tail.len() > 8192 {
                            let start = stderr_tail.len() - 8192;
                            let mut idx = start;
                            while !stderr_tail.is_char_boundary(idx) {
                                idx += 1;
                            }
                            stderr_tail.drain(..idx);
                        }
                    }
                    ChatEvent::OpenHistoryPhase(phase) => {
                        loading = phase == HistoryPhase::Begin;
                        record_entry(&mut journal, &mut conns, ChatEntryBody::History { phase });
                    }
                    ChatEvent::OpenReady {
                        agent_info,
                        images,
                        instructions,
                        lifecycle: lc,
                        session_id: sid,
                        modes,
                        config: cfg_opts,
                        warnings,
                        resumed,
                    } => {
                        info.agent = Some(agent_info);
                        info.images = images;
                        info.instructions = instructions;
                        info.modes = modes;
                        info.config = cfg_opts;
                        info.native_id = Some(sid.clone());
                        lifecycle = Some(lc);
                        session_id = sid.clone();
                        if !resumed {
                            let _ = follow_conversation(&state, &config.session, DriverKind::Chat, &sid, true).await;
                        }
                        for w in warnings {
                            record_entry(&mut journal, &mut conns, ChatEntryBody::Notice {
                                level: NoticeLevel::Warning,
                                text: w,
                                turn: None,
                            });
                        }
                        if let Some(ref tp) = transport {
                            for warning in apply_initial_choices(tp, &session_id, &config, &mut info).await {
                                record_entry(&mut journal, &mut conns, ChatEntryBody::Notice {
                                    level: NoticeLevel::Warning,
                                    text: warning,
                                    turn: None,
                                });
                            }
                        }
                        info.state = ChatHostState::Ready;
                        activity_at = now_iso();
                        info.activity = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                        save_activity(&state, &config.session, &info.activity, &seen);
                        notify_info(true, &info, &mut conns, &mut info_timer, &ev_tx);
                        schedule_rest(ended, &info, &conns, &mut idle_timer, &ev_tx);
                        pump_queue(
                            ended, &mut info, &mut activity_at, &seen, &mut running, &mut last_turn,
                            &mut queue, &permissions, &failure, &unseen, &transport, &session_id,
                            &mut journal, &mut conns, &mut info_timer, &mut idle_timer, &ev_tx,
                        );
                    }
                    ChatEvent::OpenFailed(message) => {
                        let msg = format_exit_message(&stderr_tail, &message);
                        eprintln!("outpost: {msg}");
                        failure = Some(msg.clone());
                        info.error = Some(msg.clone());
                        end_running_turn(
                            &mut running,
                            &mut permissions,
                            &transport,
                            "error",
                            Some(msg.clone()),
                            &config.session,
                            &mut unseen,
                            &mut failure,
                            &mut journal,
                            &mut conns,
                        );
                        for item in queue.drain(..) {
                            record_entry(&mut journal, &mut conns, ChatEntryBody::Unqueued { turn: item.turn });
                        }
                        record_entry(&mut journal, &mut conns, ChatEntryBody::Notice {
                            level: NoticeLevel::Error,
                            text: msg,
                            turn: None,
                        });
                        info.state = if info.state == ChatHostState::Ready {
                            ChatHostState::Exited
                        } else {
                            ChatHostState::Failed
                        };
                        activity_at = now_iso();
                        info.activity = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                        save_activity(&state, &config.session, &info.activity, &seen);
                        notify_info(true, &info, &mut conns, &mut info_timer, &ev_tx);
                        exit_code = Some(1);
                        break;
                    }
                    ChatEvent::AgentStdoutClosed => {
                        if !ended && close_grace_timer.is_none() {
                            let tx = ev_tx.clone();
                            close_grace_timer = Some(tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_secs(1)).await;
                                let _ = tx.send(ChatEvent::ConnectionCloseGrace);
                            }));
                        }
                    }
                    ChatEvent::ConnectionCloseGrace => {
                        if !ended {
                            let _ = ev_tx.send(ChatEvent::OpenFailed("The coding tool closed its connection.".into()));
                        }
                    }
                    ChatEvent::AgentExited { code, signal } => {
                        if let Some(h) = close_grace_timer.take() {
                            h.abort();
                        }
                        if !ended {
                            let how = match signal {
                                Some(sig) => format!("was stopped by signal {sig}"),
                                None => format!("exited with status {}", code.map(|c| c.to_string()).unwrap_or_else(|| "unknown".into())),
                            };
                            exit_code = code;
                            let _ = ev_tx.send(ChatEvent::OpenFailed(format!("The coding tool {how}.")));
                        }
                    }
                    ChatEvent::AgentNotification { method, params } => {
                        if method == "session/update"
                            && let Some(update) = params.get("update").cloned()
                        {
                            let kind = update.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
                            match kind {
                                "available_commands_update" => {
                                    let cmds = update
                                        .get("availableCommands")
                                        .cloned()
                                        .map(|v| bounded_value(v, 0))
                                        .and_then(|v| v.as_array().cloned())
                                        .unwrap_or_default();
                                    info.commands = cmds;
                                    notify_info(false, &info, &mut conns, &mut info_timer, &ev_tx);
                                }
                                "current_mode_update" => {
                                    if let Some(mid) = update.get("currentModeId").and_then(Value::as_str)
                                        && let Some(ref mut modes) = info.modes
                                        && let Some(obj) = modes.as_object_mut()
                                    {
                                        obj.insert("currentModeId".into(), Value::String(mid.to_owned()));
                                        notify_info(false, &info, &mut conns, &mut info_timer, &ev_tx);
                                    }
                                }
                                "config_option_update" => {
                                    let opts = update
                                        .get("configOptions")
                                        .cloned()
                                        .map(|v| bounded_value(v, 0))
                                        .and_then(|v| v.as_array().cloned())
                                        .unwrap_or_default();
                                    info.config = opts;
                                    notify_info(false, &info, &mut conns, &mut info_timer, &ev_tx);
                                }
                                "session_info_update" => {}
                                "usage_update" => {
                                    let used = update.get("used").and_then(Value::as_u64).unwrap_or(0);
                                    let size = update.get("size").and_then(Value::as_u64).unwrap_or(0);
                                    let cost = update.get("cost").cloned().filter(|v| !v.is_null());
                                    info.usage = Some(ChatUsage { used, size, cost });
                                    notify_info(false, &info, &mut conns, &mut info_timer, &ev_tx);
                                }
                                _ => {
                                    let turn = if loading {
                                        None
                                    } else {
                                        running.as_ref().map(|r| r.turn.clone())
                                    };
                                    record_entry(&mut journal, &mut conns, ChatEntryBody::Update {
                                        turn,
                                        update: kept_update(update),
                                    });
                                }
                            }
                        }
                    }
                    ChatEvent::AgentRequest { id, method, params } => {
                        if method == "session/request_permission" {
                            let active_turn = running
                                .as_ref()
                                .map(|r| r.turn.clone())
                                .or_else(|| last_turn.clone());
                            if let Some(turn) = active_turn {
                                let perm_id = Uuid::new_v4().to_string();
                                let options: Vec<Value> = params
                                    .get("options")
                                    .and_then(Value::as_array)
                                    .map(|arr| {
                                        arr.iter()
                                            .take(16)
                                            .map(|o| bounded_value(o.clone(), 0))
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let tool_call = bounded_value(
                                    params.get("toolCall").cloned().unwrap_or(Value::Null),
                                    0,
                                );
                                permissions.insert(
                                    perm_id.clone(),
                                    PendingPermission {
                                        turn: turn.clone(),
                                        options: options.clone(),
                                        rpc_id: id,
                                    },
                                );
                                record_entry(&mut journal, &mut conns, ChatEntryBody::Permission {
                                    turn,
                                    id: perm_id,
                                    tool_call,
                                    options,
                                });
                                let next_act = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                                if !same_activity(&next_act, &info.activity) {
                                    activity_at = now_iso();
                                    info.activity = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                                    save_activity(&state, &config.session, &info.activity, &seen);
                                    notify_info(true, &info, &mut conns, &mut info_timer, &ev_tx);
                                    schedule_rest(ended, &info, &conns, &mut idle_timer, &ev_tx);
                                }
                            } else if let Some(ref tp) = transport {
                                tp.reply_result(id, json!({ "outcome": { "outcome": "cancelled" } }));
                            }
                        } else if let Some(ref tp) = transport {
                            tp.reply_error(id, -32601, "Method not supported");
                        }
                    }
                    ChatEvent::TurnFinished { turn, stop_reason, error, connection_closed } => {
                        if connection_closed {
                            continue;
                        }
                        if running.as_ref().is_some_and(|r| r.turn == turn) {
                            end_running_turn(
                                &mut running,
                                &mut permissions,
                                &transport,
                                &stop_reason,
                                error,
                                &config.session,
                                &mut unseen,
                                &mut failure,
                                &mut journal,
                                &mut conns,
                            );
                            let next_act = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                            if !same_activity(&next_act, &info.activity) {
                                activity_at = now_iso();
                                info.activity = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                                save_activity(&state, &config.session, &info.activity, &seen);
                                notify_info(true, &info, &mut conns, &mut info_timer, &ev_tx);
                                schedule_rest(ended, &info, &conns, &mut idle_timer, &ev_tx);
                            }
                            pump_queue(
                                ended, &mut info, &mut activity_at, &seen, &mut running, &mut last_turn,
                                &mut queue, &permissions, &failure, &unseen, &transport, &session_id,
                                &mut journal, &mut conns, &mut info_timer, &mut idle_timer, &ev_tx,
                            );
                        }
                    }
                    ChatEvent::ViewerActionDone { conn_id, req_id, ok, message, new_config, new_mode, started_new } => {
                        if let Some(cfg_opts) = new_config {
                            info.config = cfg_opts;
                            notify_info(true, &info, &mut conns, &mut info_timer, &ev_tx);
                        }
                        if let Some(mid) = new_mode
                            && let Some(ref mut modes) = info.modes
                            && let Some(obj) = modes.as_object_mut()
                        {
                            obj.insert("currentModeId".into(), Value::String(mid));
                            notify_info(true, &info, &mut conns, &mut info_timer, &ev_tx);
                        }
                        if let Some((new_sid, modes, cfg_opts)) = started_new {
                            let _ = follow_conversation(&state, &config.session, DriverKind::Chat, &new_sid, false).await;
                            session_id = new_sid.clone();
                            info.native_id = Some(new_sid);
                            info.modes = modes;
                            info.config = cfg_opts;
                            unseen = None;
                            failure = None;
                            record_entry(&mut journal, &mut conns, ChatEntryBody::Notice {
                                level: NoticeLevel::Info,
                                text: "Started a new conversation.".into(),
                                turn: None,
                            });
                            if let Some(ref tp) = transport {
                                for warning in apply_initial_choices(tp, &session_id, &config, &mut info).await {
                                    record_entry(&mut journal, &mut conns, ChatEntryBody::Notice {
                                        level: NoticeLevel::Warning,
                                        text: warning,
                                        turn: None,
                                    });
                                }
                            }
                            activity_at = now_iso();
                            info.activity = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                            save_activity(&state, &config.session, &info.activity, &seen);
                            notify_info(true, &info, &mut conns, &mut info_timer, &ev_tx);
                            schedule_rest(ended, &info, &conns, &mut idle_timer, &ev_tx);
                        }
                        if let Some(conn) = conns.get_mut(&conn_id) {
                            conn.writer.send_msg(&ChatHostMessage::Result {
                                id: req_id,
                                ok,
                                message,
                                data: None,
                            });
                        }
                    }
                    ChatEvent::FlushInfo => {
                        info_timer = None;
                        broadcast_msg(&mut conns, &ChatHostMessage::Info { info: info.clone() });
                    }
                    ChatEvent::IdleTimeout => {
                        idle_timer = None;
                        let resting = info.state == ChatHostState::Ready
                            && matches!(info.activity.state, ActivityState::Idle | ActivityState::Error)
                            && !conns.values().any(|c| c.greeted);
                        if resting {
                            eprintln!("outpost: stopped while idle with no viewers");
                            let _ = ev_tx.send(ChatEvent::StopRequested);
                        }
                    }
                    ChatEvent::StopRequested => {
                        if !ended {
                            end_running_turn(
                                &mut running,
                                &mut permissions,
                                &transport,
                                "cancelled",
                                None,
                                &config.session,
                                &mut unseen,
                                &mut failure,
                                &mut journal,
                                &mut conns,
                            );
                            info.state = ChatHostState::Exited;
                            activity_at = now_iso();
                            info.activity = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                            save_activity(&state, &config.session, &info.activity, &seen);
                            notify_info(true, &info, &mut conns, &mut info_timer, &ev_tx);
                            exit_code = None;
                            break;
                        }
                    }
                    ChatEvent::Frame(conn_id, frame) => {
                        let Some(greeted) = conns.get(&conn_id).map(|c| c.greeted) else {
                            continue;
                        };
                        if frame.kind != FrameKind::Control {
                            if let Some(c) = conns.get_mut(&conn_id) {
                                c.writer.send_msg(&ChatHostMessage::Error { message: "Invalid chat frame".into() });
                                c.writer.end();
                            }
                            continue;
                        }
                        let Ok(Value::Object(msg)) = serde_json::from_slice::<Value>(&frame.payload) else {
                            if let Some(c) = conns.get_mut(&conn_id) {
                                c.writer.send_msg(&ChatHostMessage::Error { message: "Invalid chat request".into() });
                                c.writer.end();
                            }
                            continue;
                        };
                        let msg_type = msg.get("type").and_then(Value::as_str).unwrap_or("");

                        if !greeted {
                            match msg_type {
                                "status" => {
                                    let status = make_status(&conns, &info, config.revision);
                                    if let Some(c) = conns.get_mut(&conn_id) {
                                        c.writer.send_msg(&status);
                                        c.writer.end();
                                    }
                                }
                                "seen" => {
                                    if let Some(cid) = msg.get("completionId").and_then(Value::as_str)
                                        && mark_seen(cid, &mut unseen, &mut seen)
                                    {
                                        activity_at = now_iso();
                                        info.activity = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                                        save_activity(&state, &config.session, &info.activity, &seen);
                                        notify_info(true, &info, &mut conns, &mut info_timer, &ev_tx);
                                        schedule_rest(ended, &info, &conns, &mut idle_timer, &ev_tx);
                                    }
                                    let status = make_status(&conns, &info, config.revision);
                                    if let Some(c) = conns.get_mut(&conn_id) {
                                        c.writer.send_msg(&status);
                                        c.writer.end();
                                    }
                                }
                                "stop" => {
                                    if let Some(c) = conns.get_mut(&conn_id) {
                                        c.writer.send_json(&json!({ "type": "result", "ok": true }));
                                        c.writer.end();
                                    }
                                    let _ = ev_tx.send(ChatEvent::StopRequested);
                                }
                                "file" => {
                                    let parsed = msg
                                        .get("file")
                                        .cloned()
                                        .and_then(|v| serde_json::from_value::<SessionFile>(v).ok());
                                    if let Some(file) = parsed {
                                        let turn = running.as_ref().map(|r| r.turn.clone());
                                        record_entry(&mut journal, &mut conns, ChatEntryBody::File { turn, file });
                                        if let Some(c) = conns.get_mut(&conn_id) {
                                            c.writer.send_json(&json!({ "type": "result", "ok": true }));
                                            c.writer.end();
                                        }
                                    } else if let Some(c) = conns.get_mut(&conn_id) {
                                        c.writer.send_msg(&ChatHostMessage::Error { message: "Invalid session file".into() });
                                        c.writer.end();
                                    }
                                }
                                "hello" => {
                                    let proto = msg.get("protocol").and_then(Value::as_u64);
                                    if proto != Some(u64::from(CHAT_HOST_PROTOCOL_VERSION)) {
                                        if let Some(c) = conns.get_mut(&conn_id) {
                                            c.writer.send_msg(&ChatHostMessage::Error {
                                                message: "Chat host protocol mismatch; install the current Outpost machine service and restart this chat".into(),
                                            });
                                            c.writer.end();
                                        }
                                        continue;
                                    }
                                    if let Some(c) = conns.get_mut(&conn_id) {
                                        c.greeted = true;
                                        c.writer.send_msg(&ChatHostMessage::Welcome {
                                            protocol: CHAT_HOST_PROTOCOL_VERSION,
                                            instance: instance.clone(),
                                            info: info.clone(),
                                            journal: journal.snapshot(),
                                        });
                                    }
                                    schedule_rest(ended, &info, &conns, &mut idle_timer, &ev_tx);
                                }
                                _ => {
                                    if let Some(c) = conns.get_mut(&conn_id) {
                                        c.writer.send_msg(&ChatHostMessage::Error { message: "Say hello first".into() });
                                        c.writer.end();
                                    }
                                }
                            }
                            continue;
                        }

                        // Greeted viewer requests.
                        let req_id_opt = msg.get("id").and_then(Value::as_str).filter(|s| is_key_id(s));
                        if msg_type == "ping" {
                            if let Some(id) = req_id_opt
                                && let Some(c) = conns.get_mut(&conn_id)
                            {
                                c.writer.send_msg(&ChatHostMessage::Result {
                                    id: id.to_owned(),
                                    ok: true,
                                    message: None,
                                    data: None,
                                });
                            }
                            continue;
                        }
                        let Some(req_id) = req_id_opt.map(str::to_owned) else {
                            if let Some(c) = conns.get_mut(&conn_id) {
                                c.writer.send_msg(&ChatHostMessage::Error { message: "A chat request ID is required".into() });
                                c.writer.end();
                            }
                            continue;
                        };

                        match msg_type {
                            "prompt" => {
                                if ended || matches!(info.state, ChatHostState::Failed | ChatHostState::Exited) {
                                    reply_fail(&mut conns, conn_id, req_id, "The coding tool stopped. Start the session again to continue.");
                                    continue;
                                }
                                let key_val = msg.get("key");
                                let key = match key_val {
                                    None | Some(Value::Null) => None,
                                    Some(Value::String(s)) if is_key_id(s) => Some(s.clone()),
                                    _ => {
                                        reply_fail(&mut conns, conn_id, req_id, "Invalid message key.");
                                        continue;
                                    }
                                };
                                let origin: ChatOrigin = match msg
                                    .get("origin")
                                    .cloned()
                                    .and_then(|v| serde_json::from_value::<ChatOrigin>(v).ok())
                                    .filter(|o| o.validate().is_ok())
                                {
                                    Some(o) => o,
                                    None => {
                                        reply_fail(&mut conns, conn_id, req_id, "Invalid message origin.");
                                        continue;
                                    }
                                };
                                let (mut content, file_ids) = match validate_prompt(msg.get("prompt"), msg.get("files")) {
                                    Ok(pair) => pair,
                                    Err(err) => {
                                        reply_fail(&mut conns, conn_id, req_id, &err);
                                        continue;
                                    }
                                };
                                let mut link_err = None;
                                for fid in file_ids {
                                    match file_link(&state, &config.session, &fid) {
                                        Ok(link) => content.push(link),
                                        Err(_) => {
                                            link_err = Some("An attached file is no longer in this session. Attach it again.");
                                            break;
                                        }
                                    }
                                }
                                if let Some(err) = link_err {
                                    reply_fail(&mut conns, conn_id, req_id, err);
                                    continue;
                                }
                                if let Some(ref k) = key
                                    && let Some(existing_turn) = keys.get(k)
                                {
                                    reply_ok(&mut conns, conn_id, req_id, Some(json!({ "turn": existing_turn, "duplicate": true })));
                                    continue;
                                }
                                if queue.len() >= CHAT_MAX_QUEUE {
                                    reply_fail(&mut conns, conn_id, req_id, "Too many queued messages. Wait for the current ones.");
                                    continue;
                                }
                                let turn = Uuid::new_v4().to_string();
                                if let Some(ref k) = key {
                                    keys.insert(k.clone(), turn.clone());
                                    key_order.push_back(k.clone());
                                    if key_order.len() > 1024
                                        && let Some(oldest) = key_order.pop_front()
                                    {
                                        keys.remove(&oldest);
                                    }
                                }
                                let journal_prompt: Vec<Value> = content.iter().map(journal_block).collect();
                                queue.push_back(QueuedTurn {
                                    turn: turn.clone(),
                                    key: key.clone(),
                                    origin: origin.clone(),
                                    prompt: content,
                                });
                                record_entry(&mut journal, &mut conns, ChatEntryBody::Queued {
                                    turn: turn.clone(),
                                    key,
                                    origin,
                                    prompt: journal_prompt,
                                });
                                let next_act = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                                if !same_activity(&next_act, &info.activity) {
                                    activity_at = now_iso();
                                    info.activity = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                                    save_activity(&state, &config.session, &info.activity, &seen);
                                    notify_info(true, &info, &mut conns, &mut info_timer, &ev_tx);
                                    schedule_rest(ended, &info, &conns, &mut idle_timer, &ev_tx);
                                }
                                reply_ok(&mut conns, conn_id, req_id, Some(json!({ "turn": turn, "duplicate": false })));
                                pump_queue(
                                    ended, &mut info, &mut activity_at, &seen, &mut running, &mut last_turn,
                                    &mut queue, &permissions, &failure, &unseen, &transport, &session_id,
                                    &mut journal, &mut conns, &mut info_timer, &mut idle_timer, &ev_tx,
                                );
                            }
                            "cancel" => {
                                let (Some(run), Some(tp)) = (&running, &transport) else {
                                    reply_fail(&mut conns, conn_id, req_id, "Nothing is running.");
                                    continue;
                                };
                                tp.notify("session/cancel", json!({ "sessionId": session_id }));
                                let turn = run.turn.clone();
                                resolve_turn_permissions(&turn, &mut permissions, &transport, &mut journal, &mut conns);
                                let next_act = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                                if !same_activity(&next_act, &info.activity) {
                                    activity_at = now_iso();
                                    info.activity = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                                    save_activity(&state, &config.session, &info.activity, &seen);
                                    notify_info(true, &info, &mut conns, &mut info_timer, &ev_tx);
                                    schedule_rest(ended, &info, &conns, &mut idle_timer, &ev_tx);
                                }
                                reply_ok(&mut conns, conn_id, req_id, None);
                            }
                            "unqueue" => {
                                let turn_arg = msg.get("turn").and_then(Value::as_str).unwrap_or("");
                                if let Some(pos) = queue.iter().position(|q| q.turn == turn_arg) {
                                    let removed = queue.remove(pos).unwrap();
                                    if let Some(ref k) = removed.key {
                                        keys.remove(k);
                                    }
                                    record_entry(&mut journal, &mut conns, ChatEntryBody::Unqueued { turn: removed.turn });
                                    let next_act = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                                    if !same_activity(&next_act, &info.activity) {
                                        activity_at = now_iso();
                                        info.activity = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                                        save_activity(&state, &config.session, &info.activity, &seen);
                                        notify_info(true, &info, &mut conns, &mut info_timer, &ev_tx);
                                        schedule_rest(ended, &info, &conns, &mut idle_timer, &ev_tx);
                                    }
                                    reply_ok(&mut conns, conn_id, req_id, None);
                                } else {
                                    reply_fail(&mut conns, conn_id, req_id, "This message already started.");
                                }
                            }
                            "permission" => {
                                let req_key = msg.get("request").and_then(Value::as_str).unwrap_or("");
                                let option_id = msg.get("optionId").and_then(Value::as_str).map(str::to_owned);
                                let valid_opt = permissions.get(req_key).map(|p| {
                                    option_id.as_ref().is_none_or(|oid| {
                                        p.options
                                            .iter()
                                            .any(|o| o.get("optionId").and_then(Value::as_str) == Some(oid.as_str()))
                                    })
                                });
                                match valid_opt {
                                    None => reply_fail(&mut conns, conn_id, req_id, "This request was already answered."),
                                    Some(false) => reply_fail(&mut conns, conn_id, req_id, "Choose one of the offered options."),
                                    Some(true) => {
                                        let pending = permissions.remove(req_key).unwrap();
                                        if let Some(ref tp) = transport {
                                            let outcome = match &option_id {
                                                Some(oid) => json!({ "outcome": { "outcome": "selected", "optionId": oid } }),
                                                None => json!({ "outcome": { "outcome": "cancelled" } }),
                                            };
                                            tp.reply_result(pending.rpc_id, outcome);
                                        }
                                        record_entry(&mut journal, &mut conns, ChatEntryBody::Resolved {
                                            turn: pending.turn,
                                            id: req_key.to_owned(),
                                            option_id,
                                        });
                                        let next_act = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                                        if !same_activity(&next_act, &info.activity) {
                                            activity_at = now_iso();
                                            info.activity = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                                            save_activity(&state, &config.session, &info.activity, &seen);
                                            notify_info(true, &info, &mut conns, &mut info_timer, &ev_tx);
                                            schedule_rest(ended, &info, &conns, &mut idle_timer, &ev_tx);
                                        }
                                        reply_ok(&mut conns, conn_id, req_id, None);
                                    }
                                }
                            }
                            "config" => {
                                let Some(tp) = transport.clone().filter(|_| info.state == ChatHostState::Ready) else {
                                    reply_fail(&mut conns, conn_id, req_id, "The coding tool is not ready.");
                                    continue;
                                };
                                let Some(config_id) = msg.get("configId").and_then(Value::as_str).map(str::to_owned) else {
                                    reply_fail(&mut conns, conn_id, req_id, "Invalid setting.");
                                    continue;
                                };
                                let val = msg.get("value").cloned().unwrap_or(Value::Null);
                                let params = match val {
                                    Value::Bool(b) => json!({
                                        "sessionId": session_id,
                                        "configId": config_id,
                                        "type": "boolean",
                                        "value": b,
                                    }),
                                    Value::String(s) => json!({
                                        "sessionId": session_id,
                                        "configId": config_id,
                                        "value": s,
                                    }),
                                    _ => {
                                        reply_fail(&mut conns, conn_id, req_id, "Invalid setting.");
                                        continue;
                                    }
                                };
                                let tx = ev_tx.clone();
                                tokio::spawn(async move {
                                    match tp.request("session/set_config_option", params).await {
                                        Ok(res) => {
                                            let opts = res
                                                .get("configOptions")
                                                .cloned()
                                                .map(|v| bounded_value(v, 0))
                                                .and_then(|v| v.as_array().cloned())
                                                .unwrap_or_default();
                                            let _ = tx.send(ChatEvent::ViewerActionDone {
                                                conn_id,
                                                req_id,
                                                ok: true,
                                                message: None,
                                                new_config: Some(opts),
                                                new_mode: None,
                                                started_new: None,
                                            });
                                        }
                                        Err(e) => {
                                            let _ = tx.send(ChatEvent::ViewerActionDone {
                                                conn_id,
                                                req_id,
                                                ok: false,
                                                message: Some(e),
                                                new_config: None,
                                                new_mode: None,
                                                started_new: None,
                                            });
                                        }
                                    }
                                });
                            }
                            "mode" => {
                                let Some(tp) = transport.clone().filter(|_| info.state == ChatHostState::Ready) else {
                                    reply_fail(&mut conns, conn_id, req_id, "The coding tool is not ready.");
                                    continue;
                                };
                                let Some(mode_id) = msg.get("modeId").and_then(Value::as_str).map(str::to_owned) else {
                                    reply_fail(&mut conns, conn_id, req_id, "Invalid mode.");
                                    continue;
                                };
                                let sid = session_id.clone();
                                let tx = ev_tx.clone();
                                tokio::spawn(async move {
                                    match tp
                                        .request("session/set_mode", json!({ "sessionId": sid, "modeId": mode_id }))
                                        .await
                                    {
                                        Ok(_) => {
                                            let _ = tx.send(ChatEvent::ViewerActionDone {
                                                conn_id,
                                                req_id,
                                                ok: true,
                                                message: None,
                                                new_config: None,
                                                new_mode: Some(mode_id),
                                                started_new: None,
                                            });
                                        }
                                        Err(e) => {
                                            let _ = tx.send(ChatEvent::ViewerActionDone {
                                                conn_id,
                                                req_id,
                                                ok: false,
                                                message: Some(e),
                                                new_config: None,
                                                new_mode: None,
                                                started_new: None,
                                            });
                                        }
                                    }
                                });
                            }
                            "seen" => {
                                if let Some(cid) = msg.get("completionId").and_then(Value::as_str)
                                    && mark_seen(cid, &mut unseen, &mut seen)
                                {
                                    activity_at = now_iso();
                                    info.activity = derive_activity(&info, &activity_at, &permissions, &running, &queue, &failure, &unseen);
                                    save_activity(&state, &config.session, &info.activity, &seen);
                                    notify_info(true, &info, &mut conns, &mut info_timer, &ev_tx);
                                    schedule_rest(ended, &info, &conns, &mut idle_timer, &ev_tx);
                                }
                                reply_ok(&mut conns, conn_id, req_id, None);
                            }
                            "new" => {
                                let (Some(tp), Some(lc)) = (
                                    transport.clone().filter(|_| info.state == ChatHostState::Ready),
                                    lifecycle.clone(),
                                ) else {
                                    reply_fail(&mut conns, conn_id, req_id, "The coding tool is not ready.");
                                    continue;
                                };
                                if running.is_some() || !queue.is_empty() {
                                    reply_fail(&mut conns, conn_id, req_id, "Wait for the current messages to finish first.");
                                    continue;
                                }
                                let tx = ev_tx.clone();
                                tokio::spawn(async move {
                                    match tp.request("session/new", lc).await {
                                        Ok(res) => {
                                            let new_sid = res
                                                .get("sessionId")
                                                .and_then(Value::as_str)
                                                .unwrap_or("")
                                                .to_owned();
                                            let modes = res.get("modes").cloned().filter(|v| !v.is_null());
                                            let opts = res
                                                .get("configOptions")
                                                .and_then(Value::as_array)
                                                .cloned()
                                                .unwrap_or_default();
                                            let _ = tx.send(ChatEvent::ViewerActionDone {
                                                conn_id,
                                                req_id,
                                                ok: true,
                                                message: None,
                                                new_config: None,
                                                new_mode: None,
                                                started_new: Some((new_sid, modes, opts)),
                                            });
                                        }
                                        Err(e) => {
                                            let _ = tx.send(ChatEvent::ViewerActionDone {
                                                conn_id,
                                                req_id,
                                                ok: false,
                                                message: Some(e),
                                                new_config: None,
                                                new_mode: None,
                                                started_new: None,
                                            });
                                        }
                                    }
                                });
                            }
                            "note" => {
                                let level = match msg.get("level").and_then(Value::as_str) {
                                    Some("warning") => NoticeLevel::Warning,
                                    Some("error") => NoticeLevel::Error,
                                    _ => NoticeLevel::Info,
                                };
                                let Some(text) = msg.get("text").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) else {
                                    reply_fail(&mut conns, conn_id, req_id, "Invalid note.");
                                    continue;
                                };
                                record_entry(&mut journal, &mut conns, ChatEntryBody::Notice {
                                    level,
                                    text: text.chars().take(4096).collect(),
                                    turn: None,
                                });
                                reply_ok(&mut conns, conn_id, req_id, None);
                            }
                            _ => {
                                if let Some(c) = conns.get_mut(&conn_id) {
                                    c.writer.send_msg(&ChatHostMessage::Error { message: "Unknown chat request".into() });
                                    c.writer.end();
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Graceful shutdown.
    record_event_best_effort(
        &state,
        MachineEvent::Exited {
            at: now_iso(),
            session: config.session.clone(),
            driver: DriverKind::Chat,
            code: exit_code,
        },
    );
    if let Some(h) = info_timer.take() {
        h.abort();
    }
    if let Some(h) = idle_timer.take() {
        h.abort();
    }
    if let Some(h) = close_grace_timer.take() {
        h.abort();
    }
    accept_task.abort();
    broadcast_msg(&mut conns, &ChatHostMessage::Info { info: info.clone() });
    for (_, mut c) in conns {
        c.writer.end();
    }
    let _ = std::fs::remove_file(state.path(&config.socket));
    if let Some(p) = proxy {
        p.close();
    }
    drop(transport);
    if let Some(mut child) = child_handle {
        #[cfg(unix)]
        if let Some(pid) = child.id() {
            unsafe {
                libc::kill(pid as libc::pid_t, libc::SIGTERM);
            }
        }
        if tokio::time::timeout(Duration::from_secs(3), child.wait())
            .await
            .is_err()
        {
            let _ = child.kill().await;
            let _ = child.wait().await;
        }
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    Ok(())
}

async fn run_agent_handshake(
    state: &StateDir,
    config: &ChatServeConfig,
    tp: &AcpTransport,
    ev_tx: &mpsc::UnboundedSender<ChatEvent>,
) -> Result<ChatEvent, String> {
    let init_fut = tp.request(
        "initialize",
        json!({
            "protocolVersion": ACP_PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false,
                "_meta": { "terminal_output_delta": true },
            },
            "clientInfo": {
                "name": "outpost",
                "title": "Outpost",
                "version": env!("CARGO_PKG_VERSION"),
            },
        }),
    );
    let initialized = tokio::time::timeout(Duration::from_secs(60), init_fut)
        .await
        .map_err(|_| "The coding tool did not start its Agent Client Protocol server.".to_owned())??;

    let caps = initialized.get("agentCapabilities").cloned().unwrap_or_else(|| json!({}));
    let instructions_text = config
        .instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // Some harnesses load the instructions via their native launch configuration.
    let supports_instructions = caps
        .get("sessionCapabilities")
        .and_then(|s| s.get("systemPrompt"))
        .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));
    let agent_info_raw = initialized.get("agentInfo");
    let agent_info = AgentIdentity {
        name: agent_info_raw
            .and_then(|a| a.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("agent")
            .to_owned(),
        title: agent_info_raw
            .and_then(|a| a.get("title"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        version: agent_info_raw
            .and_then(|a| a.get("version"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    };
    let images = caps
        .get("promptCapabilities")
        .and_then(|p| p.get("image"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let instructions = match (instructions_text, supports_instructions || config.instructions_configured) {
        (None, _) => InstructionsStatus::None,
        (Some(_), true) => InstructionsStatus::Applied,
        (Some(_), false) => InstructionsStatus::Unsupported,
    };

    let supports_dirs = caps
        .get("sessionCapabilities")
        .and_then(|s| s.get("additionalDirectories"))
        .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));
    let session_files_dir = files_dir(state, &config.session);
    if supports_dirs {
        let _ = ensure_private_dir(&session_files_dir);
    }

    let supports_http = caps
        .get("mcpCapabilities")
        .and_then(|m| m.get("http"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut skipped_http: Vec<String> = Vec::new();
    let mut filtered_mcp: Vec<Value> = Vec::new();
    for server in &config.mcp_servers {
        let is_http = server.get("type").is_some();
        if is_http && !supports_http {
            if let Some(name) = server.get("name").and_then(Value::as_str) {
                skipped_http.push(name.to_owned());
            }
        } else {
            filtered_mcp.push(server.clone());
        }
    }

    let mut lc = Map::new();
    lc.insert("cwd".into(), Value::String(config.cwd.clone()));
    if supports_dirs {
        lc.insert(
            "additionalDirectories".into(),
            json!([session_files_dir.to_string_lossy()]),
        );
    }
    lc.insert("mcpServers".into(), Value::Array(filtered_mcp));
    if let Some(text) = instructions_text
        && supports_instructions && !config.instructions_configured
    {
        lc.insert(
            "systemPrompt".into(),
            json!({ "mode": "append", "content": [{ "type": "text", "text": text }] }),
        );
    }
    let lifecycle = Value::Object(lc.clone());

    let mut warnings = Vec::new();
    let (session_id, modes, cfg_opts, resumed) = if let Some(ref resume_id) = config.resume {
        let can_load = caps
            .get("loadSession")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !can_load {
            return Err("This coding tool cannot reopen conversations over ACP.".into());
        }
        let _ = ev_tx.send(ChatEvent::OpenHistoryPhase(HistoryPhase::Begin));
        let mut load_params = lc;
        load_params.insert("sessionId".into(), Value::String(resume_id.clone()));
        let loaded_res = tp.request("session/load", Value::Object(load_params)).await;
        let _ = ev_tx.send(ChatEvent::OpenHistoryPhase(HistoryPhase::End));
        let loaded = loaded_res?;
        let modes = loaded.get("modes").cloned().filter(|v| !v.is_null());
        let opts = loaded
            .get("configOptions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        (resume_id.clone(), modes, opts, true)
    } else {
        let created = tp.request("session/new", lifecycle.clone()).await?;
        let sid = created
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if sid.is_empty() {
            return Err("The coding tool returned an empty session ID.".into());
        }
        let modes = created.get("modes").cloned().filter(|v| !v.is_null());
        let opts = created
            .get("configOptions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        (sid, modes, opts, false)
    };

    if instructions_text.is_some() && !supports_instructions && !config.instructions_configured {
        warnings.push(
            "This coding tool does not support session instructions over ACP; they were not applied."
                .into(),
        );
    }
    if !skipped_http.is_empty() {
        let verb = if skipped_http.len() > 1 { "were" } else { "was" };
        warnings.push(format!(
            "This coding tool cannot connect to MCP servers by URL over ACP; {} {verb} not added.",
            skipped_http.join(", ")
        ));
    }

    Ok(ChatEvent::OpenReady {
        agent_info,
        images,
        instructions,
        lifecycle,
        session_id,
        modes,
        config: cfg_opts,
        warnings,
        resumed,
    })
}

async fn apply_initial_choices(
    tp: &AcpTransport,
    session_id: &str,
    config: &ChatServeConfig,
    info: &mut ChatInfo,
) -> Vec<String> {
    let mut warnings = Vec::new();
    for (category, wanted) in [
        ("model", config.model.as_deref()),
        ("mode", config.mode.as_deref()),
        ("thought_level", config.reasoning_effort.as_deref()),
    ] {
        let Some(wanted) = wanted else { continue };
        match select_choice(tp, session_id, category, wanted, info).await {
            Ok(Some(problem)) => warnings.push(problem),
            Ok(None) => {}
            Err(err) => warnings.push(err),
        }
    }
    warnings
}

async fn select_choice(
    tp: &AcpTransport,
    session_id: &str,
    category: &str,
    wanted: &str,
    info: &mut ChatInfo,
) -> Result<Option<String>, String> {
    if let Some(option) = info.config.iter().find(|item| {
        item.get("category").and_then(Value::as_str) == Some(category)
            && item.get("type").and_then(Value::as_str) == Some("select")
    }) {
        let config_id = option.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
        let current_val = option.get("currentValue").and_then(Value::as_str).unwrap_or("");
        let mut choices: Vec<(String, String)> = Vec::new();
        if let Some(opts) = option.get("options").and_then(Value::as_array) {
            for item in opts {
                if let Some(group_opts) = item.get("options").and_then(Value::as_array) {
                    for g in group_opts {
                        if let (Some(v), Some(n)) = (
                            g.get("value").and_then(Value::as_str),
                            g.get("name").and_then(Value::as_str),
                        ) {
                            choices.push((v.to_owned(), n.to_owned()));
                        }
                    }
                } else if let (Some(v), Some(n)) = (
                    item.get("value").and_then(Value::as_str),
                    item.get("name").and_then(Value::as_str),
                ) {
                    choices.push((v.to_owned(), n.to_owned()));
                }
            }
        }
        let label = if category == "thought_level" {
            "reasoning effort"
        } else {
            category
        };
        let alt_synonym = if category == "thought_level" {
            match wanted.to_ascii_lowercase().as_str() {
                "none" => Some("off"),
                "off" => Some("none"),
                _ => None,
            }
        } else {
            None
        };
        let found = choices
            .iter()
            .find(|(v, _)| v == wanted)
            .or_else(|| {
                (category == "thought_level")
                    .then(|| choices.iter().find(|(v, _)| v.eq_ignore_ascii_case(wanted)))
                    .flatten()
            })
            .or_else(|| choices.iter().find(|(_, n)| n.eq_ignore_ascii_case(wanted)))
            .or_else(|| {
                alt_synonym.and_then(|alt| {
                    choices
                        .iter()
                        .find(|(v, _)| v.eq_ignore_ascii_case(alt))
                        .or_else(|| choices.iter().find(|(_, n)| n.eq_ignore_ascii_case(alt)))
                })
            });
        let Some((val, _)) = found else {
            let names: Vec<&str> = choices.iter().map(|(_, n)| n.as_str()).collect();
            let suffix = if names.is_empty() {
                String::new()
            } else {
                format!(" ({})", names.join(", "))
            };
            return Ok(Some(format!(
                "The {label} {wanted} is not one this coding tool offers{suffix}; it was not selected."
            )));
        };
        if val == current_val {
            return Ok(None);
        }
        let res = tp
            .request(
                "session/set_config_option",
                json!({ "sessionId": session_id, "configId": config_id, "value": val }),
            )
            .await?;
        info.config = res
            .get("configOptions")
            .cloned()
            .map(|v| bounded_value(v, 0))
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        return Ok(None);
    }

    if category == "mode"
        && let Some(ref mut modes) = info.modes
        && let Some(avail) = modes.get("availableModes").and_then(Value::as_array)
    {
        let choices: Vec<(String, String)> = avail
            .iter()
            .filter_map(|m| {
                Some((
                    m.get("id").and_then(Value::as_str)?.to_owned(),
                    m.get("name").and_then(Value::as_str)?.to_owned(),
                ))
            })
            .collect();
        let found = choices
            .iter()
            .find(|(id, _)| id == wanted)
            .or_else(|| choices.iter().find(|(_, n)| n.eq_ignore_ascii_case(wanted)));
        let Some((mode_id, _)) = found else {
            let names: Vec<&str> = choices.iter().map(|(_, n)| n.as_str()).collect();
            let suffix = if names.is_empty() {
                String::new()
            } else {
                format!(" ({})", names.join(", "))
            };
            return Ok(Some(format!(
                "The mode {wanted} is not one this coding tool offers{suffix}; it was not selected."
            )));
        };
        if modes.get("currentModeId").and_then(Value::as_str) == Some(mode_id.as_str()) {
            return Ok(None);
        }
        tp.request(
            "session/set_mode",
            json!({ "sessionId": session_id, "modeId": mode_id }),
        )
        .await?;
        if let Some(obj) = modes.as_object_mut() {
            obj.insert("currentModeId".into(), Value::String(mode_id.clone()));
        }
        return Ok(None);
    }

    let label = if category == "thought_level" {
        "reasoning effort"
    } else {
        category
    };
    Ok(Some(format!(
        "This coding tool offers no {label} choice over ACP; {wanted} was not selected."
    )))
}

fn inline_prompt_images(
    state: &StateDir,
    session_id: &str,
    images_enabled: bool,
    prompt: &[Value],
) -> Vec<Value> {
    if !images_enabled {
        return prompt.to_vec();
    }
    let mut out = Vec::with_capacity(prompt.len());
    for block in prompt {
        if let Some(file) = linked_file(block)
            && file.media_type.is_image()
            && file.size <= CHAT_MAX_IMAGE_BYTES as u64
            && let Ok(bytes) = std::fs::read(content_path(state, session_id, &file))
        {
            out.push(json!({
                "type": "image",
                "mimeType": file.media_type,
                "data": STANDARD.encode(&bytes),
            }));
        }
        out.push(block.clone());
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn end_running_turn(
    running: &mut Option<QueuedTurn>,
    permissions: &mut HashMap<String, PendingPermission>,
    transport: &Option<AcpTransport>,
    stop_reason: &str,
    error: Option<String>,
    session_id: &str,
    unseen: &mut Option<(String, String)>,
    failure: &mut Option<String>,
    journal: &mut ChatJournal,
    conns: &mut HashMap<u64, ViewerConn>,
) {
    let Some(run) = running.take() else {
        return;
    };
    resolve_turn_permissions(&run.turn, permissions, transport, journal, conns);
    let entry = journal.record(
        ChatEntryBody::Ended {
            turn: run.turn.clone(),
            stop_reason: stop_reason.to_owned(),
            error: error.clone(),
        },
        now_iso(),
    );
    if let Ok(val) = serde_json::to_value(&ChatHostMessage::Entry { entry }) {
        for c in conns.values_mut() {
            if c.greeted {
                c.writer.send_json(&val);
            }
        }
    }
    if stop_reason != "cancelled" && !matches!(run.origin, ChatOrigin::Channel { .. }) {
        let cid = sha256_hex(format!("{session_id}:{}", run.turn).as_bytes());
        *unseen = Some((run.turn, cid));
    }
    *failure = if stop_reason == "error" { error } else { None };
}

fn resolve_turn_permissions(
    turn: &str,
    permissions: &mut HashMap<String, PendingPermission>,
    transport: &Option<AcpTransport>,
    journal: &mut ChatJournal,
    conns: &mut HashMap<u64, ViewerConn>,
) {
    let ids: Vec<String> = permissions
        .iter()
        .filter(|(_, p)| p.turn == turn)
        .map(|(id, _)| id.clone())
        .collect();
    for id in ids {
        if let Some(p) = permissions.remove(&id) {
            if let Some(tp) = transport {
                tp.reply_result(p.rpc_id, json!({ "outcome": { "outcome": "cancelled" } }));
            }
            let entry = journal.record(
                ChatEntryBody::Resolved {
                    turn: p.turn,
                    id,
                    option_id: None,
                },
                now_iso(),
            );
            if let Ok(val) = serde_json::to_value(&ChatHostMessage::Entry { entry }) {
                for c in conns.values_mut() {
                    if c.greeted {
                        c.writer.send_json(&val);
                    }
                }
            }
        }
    }
}

fn mark_seen(
    completion_id: &str,
    unseen: &mut Option<(String, String)>,
    seen: &mut Vec<String>,
) -> bool {
    let matches = unseen.as_ref().is_some_and(|(_, cid)| cid == completion_id);
    if !matches {
        return false;
    }
    seen.push(completion_id.to_owned());
    if seen.len() > 64 {
        let drain = seen.len() - 64;
        seen.drain(..drain);
    }
    *unseen = None;
    true
}

fn format_exit_message(stderr_tail: &str, fallback: &str) -> String {
    let lines: Vec<&str> = stderr_tail.trim().lines().collect();
    let tail = lines
        .iter()
        .rev()
        .take(3)
        .copied()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n");
    let tail = tail.trim();
    let full = if tail.is_empty() {
        fallback.to_owned()
    } else {
        format!("{fallback} {tail}")
    };
    full.chars().take(2000).collect()
}

fn reply_ok(conns: &mut HashMap<u64, ViewerConn>, conn_id: u64, id: String, data: Option<Value>) {
    if let Some(c) = conns.get_mut(&conn_id) {
        c.writer.send_msg(&ChatHostMessage::Result { id, ok: true, message: None, data });
    }
}

fn reply_fail(conns: &mut HashMap<u64, ViewerConn>, conn_id: u64, id: String, message: &str) {
    if let Some(c) = conns.get_mut(&conn_id) {
        c.writer.send_msg(&ChatHostMessage::Result {
            id,
            ok: false,
            message: Some(message.to_owned()),
            data: None,
        });
    }
}
