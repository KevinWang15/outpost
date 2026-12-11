//! `outpost-terminal serve`: persistent PTY daemon owning one terminal session's coding tool,
//! authoritative `HeadlessTerm`, OSC 7501 activity, message delivery queue, native clipboard,
//! loopback proxy tunnel, inline image store, and multi-viewer Checkpoint v1 streaming.

use crate::activity::{is_user_input, TerminalActivity};
use crate::clipboard::{configure_clipboard_env, paste_terminal_image, TerminalClipboard};
use crate::db::{record_event_best_effort, MachineDb, StoredSession, TranscriptMark};
use crate::delivery::{now_ms, Deliveries, DeliveryStatus, TranscriptAnswer};
use crate::error::{MachineError, MachineResult};
use crate::files::{list_files, read_file_chunk, remove_file, save_session_image};
use crate::harnesses::{get_harness, Harness, HistoryMessageKind, HistoryMessageRole};
use crate::inline_images::{InlineImageRewriter, InlineImageStore, TerminalImages, TerminalUploads};
use crate::ipc::{FrameCodec, IpcListener, IpcStream};
use crate::launch::TerminalServeConfig;
use crate::processes::{end_tree, terminal_runner};
use crate::proxies::open_session_proxy;
use crate::sessions::follow_conversation;
use crate::state::{now_iso, read_stdin_json_bounded, restrict_umask, StateDir};
use crate::stores::{visit_lines, Scan, ScanCache};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use bytes::Bytes;
use futures_util::StreamExt;
use outpost_protocol::chat::CHAT_MAX_FILES;
use outpost_protocol::files::{is_session_file_id, SessionFile};
use outpost_protocol::frame::{Frame, FrameKind};
use outpost_protocol::harness::{DriverKind, HarnessId, HarnessImagePaste};
use outpost_protocol::machine::MachineEvent;
use outpost_protocol::terminal::{
    valid_terminal_size, ImagePasteDelivery, ImagePasteMode, Scrollback, MAX_INPUT_MESSAGE_BYTES,
    TERMINAL_PROTOCOL_VERSION,
};
use outpost_protocol::validate::{is_hex_lower, is_key_id};
use outpost_vt::headless::{scrollback_to_lines, HeadlessTerm, DEFAULT_HISTORY};
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot};
use tokio_util::codec::FramedRead;
use uuid::Uuid;

const OUTPUT_QUIET_MS: u64 = 50;
const OUTPUT_DRAIN_MS: u64 = 1_000;
const VIEWER_MAX_PENDING_BYTES: usize = 8 * 1024 * 1024;
const SIGNAL_TIMEOUT_SECS: u64 = 12;
const MAX_CONCURRENT_FILE_READS: usize = 4;

/// RAII permit tracking an in-flight checkpoint restore; always decrements on drop
/// even if the connection fails or closes before `FinishRestore` is flushed.
#[derive(Debug)]
struct RestoreGuard(Arc<AtomicUsize>);

impl RestoreGuard {
    fn acquire(counter: Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter)
    }
}

impl Drop for RestoreGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Debug)]
enum WriterItem {
    Packet(Bytes),
    FinishRestore(RestoreGuard),
    Shutdown,
}

/// Non-blocking bounded writer handle for one connected IPC socket (viewer or one-shot helper).
struct ConnWriter {
    tx: mpsc::UnboundedSender<WriterItem>,
    queued_bytes: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
    ending: bool,
}

impl ConnWriter {
    fn spawn(mut writer: tokio::io::WriteHalf<IpcStream>) -> Self {
        let (tx, mut rx) = mpsc::unbounded_channel::<WriterItem>();
        let queued_bytes = Arc::new(AtomicUsize::new(0));
        let closed = Arc::new(AtomicBool::new(false));
        let qb = queued_bytes.clone();
        let cl = closed.clone();

        tokio::spawn(async move {
            while let Some(item) = rx.recv().await {
                match item {
                    WriterItem::Packet(bytes) => {
                        let len = bytes.len();
                        let res = tokio::time::timeout(
                            Duration::from_secs(30),
                            writer.write_all(&bytes),
                        )
                        .await;
                        qb.fetch_sub(len, Ordering::SeqCst);
                        if !matches!(res, Ok(Ok(()))) {
                            break;
                        }
                    }
                    WriterItem::FinishRestore(_guard) => {
                        let _ = writer.flush().await;
                        // `_guard` drops here, releasing the restoring slot.
                    }
                    WriterItem::Shutdown => {
                        let _ = writer.flush().await;
                        let _ = writer.shutdown().await;
                        break;
                    }
                }
            }
            cl.store(true, Ordering::SeqCst);
        });

        Self { tx, queued_bytes, closed, ending: false }
    }

    fn send_packet(&self, packet: Bytes) {
        if self.ending || self.closed.load(Ordering::Relaxed) {
            return;
        }
        let len = packet.len();
        let prev = self.queued_bytes.fetch_add(len, Ordering::SeqCst);
        if prev + len > VIEWER_MAX_PENDING_BYTES {
            self.queued_bytes.fetch_sub(len, Ordering::SeqCst);
            self.closed.store(true, Ordering::SeqCst);
            let _ = self.tx.send(WriterItem::Shutdown);
            return;
        }
        if self.tx.send(WriterItem::Packet(packet)).is_err() {
            self.queued_bytes.fetch_sub(len, Ordering::SeqCst);
            self.closed.store(true, Ordering::SeqCst);
        }
    }

    fn send_control(&self, msg: &Value) {
        if let Ok(vec) = serde_json::to_vec(msg) {
            self.send_packet(Frame::control(Bytes::from(vec)).encode());
        }
    }

    fn mark_restore_end(&self, guard: RestoreGuard) {
        let _ = self.tx.send(WriterItem::FinishRestore(guard));
    }

    fn end(&mut self) {
        if self.ending {
            return;
        }
        self.ending = true;
        let _ = self.tx.send(WriterItem::Shutdown);
    }

    fn end_viewer(&mut self) {
        if self.ending {
            return;
        }
        self.send_control(&json!({ "type": "exit", "reason": "ended" }));
        self.ending = true;
        let _ = self.tx.send(WriterItem::Shutdown);
    }
}

struct ViewerState {
    cols: u16,
    rows: u16,
    active: bool,
    scrollback: Option<Scrollback>,
    images: TerminalImages,
    uploads: TerminalUploads,
    file_reads: usize,
}

struct ConnState {
    writer: ConnWriter,
    attached: bool,
}

struct PendingSignal {
    caller_conn_id: u64,
    deadline: Instant,
}

enum LoopMsg {
    Accepted(IpcStream),
    Frame(u64, Frame),
    Disconnected(u64),
    PtyOutput(Bytes),
    PtyReaderEof,
    ChildExited(Option<i32>),
    ReleaseHeldInput,
    PasteSendKey {
        reply_tx: oneshot::Sender<MachineResult<()>>,
    },
    PasteWritePath {
        image: crate::inline_images::TerminalImage,
        reply_tx: oneshot::Sender<MachineResult<()>>,
    },
    PasteFinished {
        conn_id: u64,
        req_id: String,
        result: MachineResult<ImagePasteDelivery>,
    },
    FileCommitDone {
        conn_id: u64,
        req_id: String,
        result: MachineResult<(SessionFile, String)>,
    },
    FileRemoveDone {
        conn_id: u64,
        req_id: String,
        result: MachineResult<()>,
    },
    FileReadDone {
        conn_id: u64,
        req_id: String,
        result: MachineResult<Vec<u8>>,
    },
    ClipboardOsc52(Vec<u8>),
    StopRequested,
}

/// Entrypoint for `outpost-terminal serve` (reads JSON config from stdin).
pub async fn serve_terminal(state: StateDir) -> MachineResult<()> {
    restrict_umask();
    let config: TerminalServeConfig = read_stdin_json_bounded(1024 * 1024)?;
    serve_terminal_with_config(state, config).await
}

/// Run the persistent terminal daemon for `config` until the coding tool exits or is stopped.
pub async fn serve_terminal_with_config(
    state: StateDir,
    config: TerminalServeConfig,
) -> MachineResult<()> {
    if !valid_terminal_size(config.cols, config.rows)
        || !config.socket.starts_with("terminals/")
        || !config.socket.ends_with(".sock")
        || config.command.is_empty()
    {
        return Err(MachineError::bad_request("Invalid session configuration"));
    }

    let record: StoredSession = MachineDb::open(&state)?.require_session(&config.session)?;
    let adapter = get_harness(record.tool);
    let image_strategy = adapter.definition().image_paste;

    // Channel for all main-loop events.
    let (loop_tx, mut loop_rx) = mpsc::unbounded_channel::<LoopMsg>();

    // Optional native session clipboard.
    let clipboard: Option<Arc<TerminalClipboard>> = if image_strategy == HarnessImagePaste::Clipboard
    {
        let cb_tx = loop_tx.clone();
        let on_copy: Arc<dyn Fn(Vec<u8>) + Send + Sync> = Arc::new(move |osc52| {
            let _ = cb_tx.send(LoopMsg::ClipboardOsc52(osc52));
        });
        TerminalClipboard::open(&state, config.env.get("PATH").map(String::as_str), Some(on_copy))
            .await
            .map(Arc::new)
    } else {
        None
    };

    // Optional per-session loopback proxy CONNECT listener.
    let proxy = match config.proxy.as_deref() {
        Some(proxy_id) => Some(open_session_proxy(&state, proxy_id).await?),
        None => None,
    };

    let mut agent_env = config.env.clone();
    if let Some(ref p) = proxy
        && let Ok(proxy_env) = p.environment()
    {
        for (k, v) in proxy_env {
            agent_env.insert(k, v);
        }
    }
    if let Some(ref cb) = clipboard {
        configure_clipboard_env(&mut agent_env, cb.x11_env());
    }

    // Spawn the child process inside a native PTY (setsid + TIOCSCTTY on Unix, ConPTY on Windows).
    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: config.rows,
            cols: config.cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| MachineError::internal(format!("Could not open PTY: {e}")))?;

    let mut cmd = CommandBuilder::new(&config.command[0]);
    for arg in &config.command[1..] {
        cmd.arg(arg);
    }
    cmd.cwd(&config.cwd);
    cmd.env_clear();
    for (k, v) in &agent_env {
        cmd.env(k, v);
    }

    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| MachineError::internal(format!("Could not clone PTY reader: {e}")))?;
    let mut writer = pair
        .master
        .take_writer()
        .map_err(|e| MachineError::internal(format!("Could not take PTY writer: {e}")))?;
    let mut child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| MachineError::internal(format!("Could not start terminal command: {e}")))?;
    drop(pair.slave);
    let child_pid = child.process_id();
    let mut pty_master: Box<dyn MasterPty + Send> = pair.master;

    // Dedicated OS thread for blocking PTY writes (never stalls Tokio).
    let (pty_write_tx, pty_write_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(512);
    std::thread::Builder::new()
        .name("outpost-pty-writer".into())
        .spawn(move || {
            for bytes in pty_write_rx {
                if writer.write_all(&bytes).and_then(|_| writer.flush()).is_err() {
                    break;
                }
            }
        })
        .map_err(|e| MachineError::internal(format!("Could not spawn PTY writer thread: {e}")))?;

    // Dedicated OS thread for blocking PTY reads.
    let read_tx = loop_tx.clone();
    std::thread::Builder::new()
        .name("outpost-pty-reader".into())
        .spawn(move || {
            let mut buf = [0u8; 16 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if read_tx
                            .send(LoopMsg::PtyOutput(Bytes::copy_from_slice(&buf[..n])))
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let _ = read_tx.send(LoopMsg::PtyReaderEof);
        })
        .map_err(|e| MachineError::internal(format!("Could not spawn PTY reader thread: {e}")))?;

    // Dedicated OS thread waiting directly on `child.wait()` (never waits for PTY slave EOF
    // held open by orphaned background descendants).
    let exit_tx = loop_tx.clone();
    std::thread::Builder::new()
        .name("outpost-pty-wait".into())
        .spawn(move || {
            let code = match child.wait() {
                Ok(status) => Some(status.exit_code() as i32),
                Err(_) => None,
            };
            let _ = exit_tx.send(LoopMsg::ChildExited(code));
        })
        .map_err(|e| MachineError::internal(format!("Could not spawn child waiter thread: {e}")))?;

    // Bind local IPC endpoint.
    let mut listener = IpcListener::bind(&state, &config.socket)?;
    let accept_tx = loop_tx.clone();
    let accept_task = tokio::spawn(async move {
        while let Ok(stream) = listener.accept().await {
            if accept_tx.send(LoopMsg::Accepted(stream)).is_err() {
                break;
            }
        }
    });

    // OS signal handlers (ignore SIGHUP; stop cleanly on SIGTERM/SIGINT).
    let sig_tx = loop_tx.clone();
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
                    } => {
                        // SIGHUP ignored: SSH/client lifetime never owns a persistent terminal daemon.
                    }
                    _ = async {
                        if let Some(ref mut s) = sigterm { s.recv().await; }
                        else { std::future::pending::<()>().await; }
                    } => {
                        let _ = sig_tx.send(LoopMsg::StopRequested);
                        break;
                    }
                    _ = async {
                        if let Some(ref mut s) = sigint { s.recv().await; }
                        else { std::future::pending::<()>().await; }
                    } => {
                        let _ = sig_tx.send(LoopMsg::StopRequested);
                        break;
                    }
                }
            }
        }
        #[cfg(not(unix))]
        {
            if tokio::signal::ctrl_c().await.is_ok() {
                let _ = sig_tx.send(LoopMsg::StopRequested);
            }
        }
    });

    record_event_best_effort(
        &state,
        MachineEvent::Started {
            at: now_iso(),
            session: record.id.clone(),
            driver: DriverKind::Terminal,
        },
    );

    // Authoritative terminal & session state.
    let mut term = HeadlessTerm::new(config.cols, config.rows, config.scrollback);
    let mut inline_store = InlineImageStore::default();
    let mut inline_rewriter = InlineImageRewriter::default();
    let mut activity = TerminalActivity::new(
        state.clone(),
        record.id.clone(),
        config.conversation.clone(),
    );
    let mut deliveries = Deliveries::load(state.clone(), record.id.clone());

    let restoring_count = Arc::new(AtomicUsize::new(0));
    let mut next_conn_id: u64 = 1;
    let mut conns: HashMap<u64, ConnState> = HashMap::new();
    // Ordered list of viewer IDs (most recently activated/attached at back).
    let mut viewer_order: VecDeque<u64> = VecDeque::new();
    let mut viewers: HashMap<u64, ViewerState> = HashMap::new();
    let mut controller: Option<u64> = None;
    let mut pending_signals: HashMap<String, PendingSignal> = HashMap::new();

    let mut held_input: Option<Vec<Vec<u8>>> = None;
    let mut next_image_paste = Instant::now();
    let mut child_exited = false;
    let mut drain_deadline: Option<Instant> = None;
    let mut last_output_at = Instant::now();

    let mut tick_interval = tokio::time::interval(Duration::from_millis(500));
    let mut drain_poll = tokio::time::interval(Duration::from_millis(25));

    // Helper closures for PTY writes, broadcasts, and resize.
    let write_pty = |bytes: Vec<u8>,
                     held: &mut Option<Vec<Vec<u8>>>,
                     child_exited: bool,
                     pty_tx: &std::sync::mpsc::SyncSender<Vec<u8>>| {
        if let Some(buf) = held.as_mut() {
            buf.push(bytes);
        } else if !child_exited {
            let _ = pty_tx.try_send(bytes);
        }
    };

    let broadcast_viewers =
        |packet: Bytes, conns: &HashMap<u64, ConnState>, viewers: &HashMap<u64, ViewerState>| {
            for &vid in viewers.keys() {
                if let Some(c) = conns.get(&vid) {
                    c.writer.send_packet(packet.clone());
                }
            }
        };

    let broadcast_control =
        |msg: &Value, conns: &HashMap<u64, ConnState>, viewers: &HashMap<u64, ViewerState>| {
            if let Ok(vec) = serde_json::to_vec(msg) {
                let pkt = Frame::control(Bytes::from(vec)).encode();
                broadcast_viewers(pkt, conns, viewers);
            }
        };

    let active_viewer_id = |order: &VecDeque<u64>, viewers: &HashMap<u64, ViewerState>| -> Option<u64> {
        order
            .iter()
            .rev()
            .copied()
            .find(|id| viewers.get(id).is_some_and(|v| v.active))
    };

    let resize_term = |cols: u16,
                       rows: u16,
                       child_exited: bool,
                       term: &mut HeadlessTerm,
                       pty_master: &mut Box<dyn MasterPty + Send>,
                       conns: &HashMap<u64, ConnState>,
                       viewers: &HashMap<u64, ViewerState>| {
        if child_exited || !valid_terminal_size(cols, rows) {
            return;
        }
        if term.resize(cols, rows) {
            broadcast_control(
                &json!({ "type": "geometry", "cols": cols, "rows": rows }),
                conns,
                viewers,
            );
            let _ = pty_master.resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            });
        }
    };

    let current_delivery_mode = || {
        MachineDb::open(&state)
            .ok()
            .and_then(|db| db.get_session(&record.id).ok().flatten())
            .map(|s| s.delivery)
            .unwrap_or(outpost_protocol::session::DeliveryMode::Manual)
    };

    let run_delivery_tick = |deliveries: &mut Deliveries,
                                 activity: &TerminalActivity,
                                 term: &HeadlessTerm,
                                 child_exited: bool,
                                 held_input: &mut Option<Vec<Vec<u8>>>,
                                 pty_write_tx: &std::sync::mpsc::SyncSender<Vec<u8>>,
                                 conns: &HashMap<u64, ConnState>,
                                 viewers: &HashMap<u64, ViewerState>,
                                 loop_tx: &mpsc::UnboundedSender<LoopMsg>| {
        let mode = current_delivery_mode();
        let outcome = deliveries.tick(
            now_ms(),
            mode,
            activity.current(),
            || snapshot_transcript_mark(adapter, &record, activity.conversation()),
            |mark, prompt| {
                read_transcript_answer(adapter, &record, activity.conversation(), mark, prompt)
            },
        );
        if let Some(status) = outcome.status_changed {
            broadcast_control(&deliveries_control_payload(status), conns, viewers);
        }
        if let Some(text) = outcome.text_to_type
            && !child_exited
        {
            let payload = if term.bracketed_paste() {
                format!("\x1b[200~{text}\x1b[201~").into_bytes()
            } else {
                text.into_bytes()
            };
            let _ = pty_write_tx.try_send(payload);
            *held_input = Some(Vec::new());
            let tx = loop_tx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                let _ = tx.send(LoopMsg::ReleaseHeldInput);
            });
        }
    };

    // Nex has no session-selection hooks: follow the session file its process holds open.
    // No other coding tool needs this, so only a Nex terminal polls.
    if let Some(pid) = child_pid.filter(|_| record.tool == HarnessId::Nex) {
        let st = state.clone();
        let rec = record.clone();
        let tool = record.tool;
        tokio::spawn(async move {
            let adapter = get_harness(tool);
            let mut last = rec.conversation.clone().unwrap_or_default();
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                if crate::processes::process_stat(pid).is_none() {
                    break;
                }
                if let Some(conv) = adapter.open_conversation(pid, &rec)
                    && conv != last
                {
                    last = conv.clone();
                    let _ =
                        follow_conversation(&st, &rec.id, DriverKind::Terminal, &conv, false).await;
                }
            }
        });
    }

    // Main authoritative event loop.
    loop {
        tokio::select! {
            _ = tick_interval.tick() => {
                // Expire timed-out signal requests.
                let now = Instant::now();
                let expired: Vec<String> = pending_signals
                    .iter()
                    .filter(|(_, s)| now >= s.deadline)
                    .map(|(k, _)| k.clone())
                    .collect();
                for sid in expired {
                    if let Some(waiter) = pending_signals.remove(&sid)
                        && let Some(conn) = conns.get_mut(&waiter.caller_conn_id)
                    {
                        conn.writer.send_control(&json!({
                            "type": "result",
                            "ok": false,
                            "message": "Outpost did not respond in time."
                        }));
                        conn.writer.end();
                    }
                }
                run_delivery_tick(
                    &mut deliveries,
                    &activity,
                    &term,
                    child_exited,
                    &mut held_input,
                    &pty_write_tx,
                    &conns,
                    &viewers,
                    &loop_tx,
                );
            }
            _ = drain_poll.tick(), if drain_deadline.is_some() => {
                let now = Instant::now();
                let hard = drain_deadline.unwrap();
                let quiet_done = now.duration_since(last_output_at) >= Duration::from_millis(OUTPUT_QUIET_MS);
                if quiet_done || now >= hard {
                    break;
                }
            }
            maybe_msg = loop_rx.recv() => {
                let Some(msg) = maybe_msg else {
                    break;
                };
                match msg {
                    LoopMsg::StopRequested => {
                        if !child_exited
                            && let Some(pid) = child_pid
                        {
                            end_tree(pid).await;
                        }
                        if !child_exited {
                            record_event_best_effort(
                                &state,
                                MachineEvent::Exited {
                                    at: now_iso(),
                                    session: record.id.clone(),
                                    driver: DriverKind::Terminal,
                                    code: None,
                                },
                            );
                        }
                        break;
                    }
                    LoopMsg::ChildExited(code) => {
                        child_exited = true;
                        record_event_best_effort(
                            &state,
                            MachineEvent::Exited {
                                at: now_iso(),
                                session: record.id.clone(),
                                driver: DriverKind::Terminal,
                                code,
                            },
                        );
                        if let Some(act) = activity.exited() {
                            broadcast_control(&json!({ "type": "activity", "activity": act }), &conns, &viewers);
                        }
                        last_output_at = Instant::now();
                        drain_deadline = Some(last_output_at + Duration::from_millis(OUTPUT_DRAIN_MS));
                    }
                    LoopMsg::PtyReaderEof => {
                        if child_exited {
                            break;
                        }
                    }
                    LoopMsg::PtyOutput(raw) => {
                        last_output_at = Instant::now();
                        let framed = term.frame_bytes(&raw);
                        if framed.is_empty() {
                            continue;
                        }
                        let cols = term.cols();
                        let rows = term.rows();
                        let rewritten = inline_rewriter.rewrite(
                            &framed,
                            cols,
                            rows,
                            &mut inline_store,
                            || term.referenced_inline_image_ids(),
                        );
                        let out = term.process_framed(rewritten.as_bytes());
                        for reply in out.pty_replies {
                            if !child_exited {
                                let _ = pty_write_tx.try_send(reply);
                            }
                        }
                        for report in &out.status_reports {
                            if let Some(act) = activity.report_status(report) {
                                broadcast_control(&json!({ "type": "activity", "activity": act }), &conns, &viewers);
                                run_delivery_tick(
                                    &mut deliveries,
                                    &activity,
                                    &term,
                                    child_exited,
                                    &mut held_input,
                                    &pty_write_tx,
                                    &conns,
                                    &viewers,
                                    &loop_tx,
                                );
                            }
                        }
                        if !out.viewer_bytes.is_empty() {
                            let bytes = Bytes::from(out.viewer_bytes);
                            for chunk in bytes.chunks(64 * 1024) {
                                let pkt = Frame::output(Bytes::copy_from_slice(chunk)).encode();
                                broadcast_viewers(pkt, &conns, &viewers);
                            }
                        }
                    }
                    LoopMsg::ClipboardOsc52(osc52) => {
                        for chunk in osc52.chunks(64 * 1024) {
                            let pkt = Frame::output(Bytes::copy_from_slice(chunk)).encode();
                            broadcast_viewers(pkt, &conns, &viewers);
                        }
                    }
                    LoopMsg::ReleaseHeldInput => {
                        let waiting = held_input.take().unwrap_or_default();
                        if !child_exited {
                            let _ = pty_write_tx.try_send(b"\r".to_vec());
                            for data in waiting {
                                let _ = pty_write_tx.try_send(data);
                            }
                        }
                    }
                    LoopMsg::PasteSendKey { reply_tx } => {
                        if child_exited {
                            let _ = reply_tx.send(Err(MachineError::conflict("The coding tool exited.")));
                        } else if held_input.is_some() {
                            let _ = reply_tx.send(Err(MachineError::conflict(
                                "The agent is receiving a message. Paste again in a moment.",
                            )));
                        } else {
                            write_pty(vec![0x16], &mut held_input, child_exited, &pty_write_tx);
                            if let Some(act) = activity.on_user_input() {
                                broadcast_control(&json!({ "type": "activity", "activity": act }), &conns, &viewers);
                            }
                            deliveries.on_paste(b"x", now_ms());
                            let _ = reply_tx.send(Ok(()));
                        }
                    }
                    LoopMsg::PasteWritePath { image, reply_tx } => {
                        if child_exited {
                            let _ = reply_tx.send(Err(MachineError::conflict("The coding tool exited.")));
                        } else if held_input.is_some() {
                            let _ = reply_tx.send(Err(MachineError::conflict(
                                "The agent is receiving a message. Paste again in a moment.",
                            )));
                        } else {
                            match save_session_image(&state, &record.id, image.mime, &image.bytes) {
                                Ok(path) => {
                                    let path_str = path.to_string_lossy().into_owned();
                                    let bytes = if term.bracketed_paste() {
                                        format!("\x1b[200~{path_str}\x1b[201~").into_bytes()
                                    } else {
                                        path_str.as_bytes().to_vec()
                                    };
                                    write_pty(bytes, &mut held_input, child_exited, &pty_write_tx);
                                    deliveries.on_paste(path_str.as_bytes(), now_ms());
                                    if let Some(act) = activity.on_user_input() {
                                        broadcast_control(&json!({ "type": "activity", "activity": act }), &conns, &viewers);
                                    }
                                    let _ = reply_tx.send(Ok(()));
                                }
                                Err(err) => {
                                    let _ = reply_tx.send(Err(err));
                                }
                            }
                        }
                    }
                    LoopMsg::PasteFinished { conn_id, req_id, result } => {
                        if let Some(viewer) = viewers.get_mut(&conn_id) {
                            viewer.images.finish_paste();
                        }
                        match result {
                            Ok(delivery) => {
                                if delivery == ImagePasteDelivery::Clipboard && record.tool == HarnessId::Codex {
                                    next_image_paste = Instant::now() + Duration::from_millis(250);
                                }
                                if let Some(conn) = conns.get(&conn_id) {
                                    conn.writer.send_control(&json!({
                                        "type": "result",
                                        "id": req_id,
                                        "ok": true,
                                        "delivery": delivery,
                                    }));
                                }
                            }
                            Err(err) => {
                                if let Some(conn) = conns.get(&conn_id) {
                                    conn.writer.send_control(&json!({
                                        "type": "result",
                                        "id": req_id,
                                        "ok": false,
                                        "message": err.message,
                                    }));
                                }
                            }
                        }
                    }
                    LoopMsg::FileCommitDone { conn_id, req_id, result } => {
                        if let Some(conn) = conns.get(&conn_id) {
                            match result {
                                Ok((file, path)) => {
                                    broadcast_control(&json!({ "type": "files" }), &conns, &viewers);
                                    conn.writer.send_control(&json!({
                                        "type": "result",
                                        "id": req_id,
                                        "ok": true,
                                        "file": file,
                                        "path": path,
                                    }));
                                }
                                Err(err) => {
                                    conn.writer.send_control(&json!({
                                        "type": "result",
                                        "id": req_id,
                                        "ok": false,
                                        "message": err.message,
                                    }));
                                }
                            }
                        }
                    }
                    LoopMsg::FileRemoveDone { conn_id, req_id, result } => {
                        if let Some(conn) = conns.get(&conn_id) {
                            match result {
                                Ok(()) => {
                                    broadcast_control(&json!({ "type": "files" }), &conns, &viewers);
                                    conn.writer.send_control(&json!({
                                        "type": "result",
                                        "id": req_id,
                                        "ok": true,
                                    }));
                                }
                                Err(_) => {
                                    conn.writer.send_control(&json!({
                                        "type": "result",
                                        "id": req_id,
                                        "ok": false,
                                        "message": "Could not remove the session file.",
                                    }));
                                }
                            }
                        }
                    }
                    LoopMsg::FileReadDone { conn_id, req_id, result } => {
                        if let Some(v) = viewers.get_mut(&conn_id) {
                            v.file_reads = v.file_reads.saturating_sub(1);
                        }
                        if let Some(conn) = conns.get(&conn_id) {
                            match result {
                                Ok(chunk) => {
                                    conn.writer.send_control(&json!({
                                        "type": "result",
                                        "id": req_id,
                                        "ok": true,
                                        "chunk": STANDARD.encode(&chunk),
                                    }));
                                }
                                Err(_) => {
                                    conn.writer.send_control(&json!({
                                        "type": "result",
                                        "id": req_id,
                                        "ok": false,
                                        "message": "Could not read the session file.",
                                    }));
                                }
                            }
                        }
                    }
                    LoopMsg::Accepted(stream) => {
                        let conn_id = next_conn_id;
                        next_conn_id += 1;
                        let (rd, wr) = tokio::io::split(stream);
                        let writer = ConnWriter::spawn(wr);
                        conns.insert(conn_id, ConnState { writer, attached: false });
                        let tx = loop_tx.clone();
                        tokio::spawn(async move {
                            let mut framed = FramedRead::new(rd, FrameCodec::new());
                            while let Some(frame) = framed.next().await {
                                match frame {
                                    Ok(f) => {
                                        if tx.send(LoopMsg::Frame(conn_id, f)).is_err() {
                                            break;
                                        }
                                    }
                                    Err(_) => break,
                                }
                            }
                            let _ = tx.send(LoopMsg::Disconnected(conn_id));
                        });
                    }
                    LoopMsg::Disconnected(conn_id) => {
                        conns.remove(&conn_id);
                        if let Some(mut v) = viewers.remove(&conn_id) {
                            v.images.close();
                            v.uploads.close();
                        }
                        viewer_order.retain(|&id| id != conn_id);
                        deliveries.set_draft(conn_id, false);
                        if controller == Some(conn_id) {
                            let next_ctrl = active_viewer_id(&viewer_order, &viewers)
                                .or_else(|| viewer_order.back().copied());
                            controller = next_ctrl;
                            if let Some(cid) = next_ctrl
                                && let Some(v) = viewers.get(&cid)
                            {
                                resize_term(
                                    v.cols,
                                    v.rows,
                                    child_exited,
                                    &mut term,
                                    &mut pty_master,
                                    &conns,
                                    &viewers,
                                );
                            }
                        }
                    }
                    LoopMsg::Frame(conn_id, frame) => {
                        let Some(attached) = conns.get(&conn_id).map(|c| c.attached) else {
                            continue;
                        };
                        if frame.kind == FrameKind::Input {
                            if !attached || frame.payload.len() > MAX_INPUT_MESSAGE_BYTES {
                                if let Some(c) = conns.get_mut(&conn_id) {
                                    c.writer.send_control(&json!({
                                        "type": "error",
                                        "message": "Invalid terminal input",
                                    }));
                                    c.writer.end();
                                }
                                continue;
                            }
                            write_pty(frame.payload.to_vec(), &mut held_input, child_exited, &pty_write_tx);
                            if is_user_input(&frame.payload) {
                                if let Some(act) = activity.on_user_input() {
                                    broadcast_control(&json!({ "type": "activity", "activity": act }), &conns, &viewers);
                                }
                                deliveries.on_input(&frame.payload, now_ms());
                            }
                            continue;
                        }
                        if frame.kind != FrameKind::Control {
                            if let Some(c) = conns.get_mut(&conn_id) {
                                c.writer.send_control(&json!({ "type": "error", "message": "Invalid terminal frame" }));
                                c.writer.end();
                            }
                            continue;
                        }
                        let Ok(message) = serde_json::from_slice::<Value>(&frame.payload) else {
                            if let Some(c) = conns.get_mut(&conn_id) {
                                c.writer.send_control(&json!({ "type": "error", "message": "Invalid JSON control frame" }));
                                c.writer.end();
                            }
                            continue;
                        };
                        let msg_type = message.get("type").and_then(Value::as_str).unwrap_or("");

                        // Handle unattached one-shot requests.
                        if !attached && msg_type != "attach" {
                            match msg_type {
                                "status" => {
                                    if let Some(c) = conns.get_mut(&conn_id) {
                                        c.writer.send_control(&json!({
                                            "type": "status",
                                            "version": env!("CARGO_PKG_VERSION"),
                                            "protocol": TERMINAL_PROTOCOL_VERSION,
                                            "pid": std::process::id(),
                                            "clients": viewers.len(),
                                            "activity": activity.current(),
                                            "revision": config.revision,
                                        }));
                                        c.writer.end();
                                    }
                                }
                                "stop" => {
                                    if let Some(c) = conns.get_mut(&conn_id) {
                                        c.writer.send_control(&json!({ "type": "result", "ok": true }));
                                        c.writer.end();
                                    }
                                    let _ = loop_tx.send(LoopMsg::StopRequested);
                                }
                                "acknowledge" => {
                                    let cid = message
                                        .get("completionId")
                                        .and_then(Value::as_str)
                                        .unwrap_or("");
                                    let (ok, changed) = activity.acknowledge(cid);
                                    if let Some(act) = changed {
                                        broadcast_control(&json!({ "type": "activity", "activity": act }), &conns, &viewers);
                                    }
                                    if let Some(c) = conns.get_mut(&conn_id) {
                                        c.writer.send_control(&json!({ "type": "result", "ok": ok }));
                                        c.writer.end();
                                    }
                                }
                                "hook" => {
                                    if let Some(runner) = message.get("runner").and_then(Value::as_u64)
                                        && let Some(cpid) = child_pid
                                        && terminal_runner(cpid, runner as u32)
                                    {
                                        let payload = message.get("payload").cloned().unwrap_or(Value::Null);
                                        if let Some(mapped) = adapter.hook_payload(&record, payload)
                                            && let Some(event) = mapped.get("hook_event_name").and_then(Value::as_str)
                                        {
                                            if event == "UserPromptSubmit" {
                                                deliveries.on_prompt_submitted();
                                            }
                                            if matches!(event, "SessionStart" | "UserPromptSubmit")
                                                && mapped.get("agent_id").is_none_or(|v| v.is_null() || v.as_str() == Some("main"))
                                                && !mapped.get("isSidechain").and_then(Value::as_bool).unwrap_or(false)
                                                && let Some(conv_id) = mapped.get("session_id").and_then(Value::as_str)
                                                && adapter.valid_id(conv_id)
                                                && conv_id != activity.conversation()
                                            {
                                                let conv_owned = conv_id.to_owned();
                                                activity.set_conversation(conv_owned.clone());
                                                let st = state.clone();
                                                let sid = record.id.clone();
                                                tokio::spawn(async move {
                                                    let _ = follow_conversation(
                                                        &st,
                                                        &sid,
                                                        DriverKind::Terminal,
                                                        &conv_owned,
                                                        false,
                                                    )
                                                    .await;
                                                });
                                            }
                                        }
                                    }
                                    if let Some(c) = conns.get_mut(&conn_id) {
                                        c.writer.send_control(&json!({ "type": "result", "ok": true }));
                                        c.writer.end();
                                    }
                                }
                                "deliver" => {
                                    let key = message.get("key").and_then(Value::as_str).unwrap_or("");
                                    let text = message.get("text").and_then(Value::as_str);
                                    let files: Option<Vec<String>> = message
                                        .get("files")
                                        .and_then(Value::as_array)
                                        .and_then(|arr| {
                                            if arr.len() > CHAT_MAX_FILES {
                                                return None;
                                            }
                                            arr.iter()
                                                .map(|v| {
                                                    let s = v.as_str()?;
                                                    is_session_file_id(s).then(|| s.to_owned())
                                                })
                                                .collect()
                                        });
                                    if !is_key_id(key) || text.is_none() || files.is_none() {
                                        if let Some(c) = conns.get_mut(&conn_id) {
                                            c.writer.send_control(&json!({
                                                "type": "error",
                                                "message": "Invalid message for the session",
                                            }));
                                            c.writer.end();
                                        }
                                        continue;
                                    }
                                    match deliveries.add(key, text.unwrap(), &files.unwrap()) {
                                        Ok(delivery) => {
                                            if let Some(c) = conns.get_mut(&conn_id) {
                                                c.writer.send_control(&json!({
                                                    "type": "result",
                                                    "ok": true,
                                                    "delivery": delivery,
                                                }));
                                                c.writer.end();
                                            }
                                            run_delivery_tick(
                                                &mut deliveries,
                                                &activity,
                                                &term,
                                                child_exited,
                                                &mut held_input,
                                                &pty_write_tx,
                                                &conns,
                                                &viewers,
                                                &loop_tx,
                                            );
                                        }
                                        Err(err) => {
                                            if let Some(c) = conns.get_mut(&conn_id) {
                                                c.writer.send_control(&json!({
                                                    "type": "error",
                                                    "message": err.message,
                                                }));
                                                c.writer.end();
                                            }
                                        }
                                    }
                                }
                                "undeliver" => {
                                    let key = message.get("key").and_then(Value::as_str).unwrap_or("");
                                    let ok = deliveries.remove(key);
                                    if let Some(status) = deliveries.take_status_change(
                                        now_ms(),
                                        current_delivery_mode(),
                                        activity.current(),
                                    ) {
                                        broadcast_control(&deliveries_control_payload(status), &conns, &viewers);
                                    }
                                    if let Some(c) = conns.get_mut(&conn_id) {
                                        c.writer.send_control(&json!({ "type": "result", "ok": ok }));
                                        c.writer.end();
                                    }
                                }
                                "deliveries" => {
                                    let keys: Option<Vec<String>> = message
                                        .get("keys")
                                        .and_then(Value::as_array)
                                        .filter(|arr| arr.len() <= 100)
                                        .map(|arr| {
                                            arr.iter()
                                                .filter_map(|v| v.as_str().map(str::to_owned))
                                                .collect()
                                        });
                                    let Some(keys) = keys else {
                                        if let Some(c) = conns.get_mut(&conn_id) {
                                            c.writer.send_control(&json!({ "type": "error", "message": "Invalid delivery query" }));
                                            c.writer.end();
                                        }
                                        continue;
                                    };
                                    let list = deliveries.status(&keys);
                                    if let Some(c) = conns.get_mut(&conn_id) {
                                        c.writer.send_control(&json!({
                                            "type": "result",
                                            "ok": true,
                                            "deliveries": list,
                                        }));
                                        c.writer.end();
                                    }
                                }
                                "file" => {
                                    if let Some(file_val) = message.get("file")
                                        && let Ok(sf) = serde_json::from_value::<SessionFile>(file_val.clone())
                                    {
                                        deliveries.record_published_file(sf, activity.current());
                                        broadcast_control(&json!({ "type": "files" }), &conns, &viewers);
                                        if let Some(c) = conns.get_mut(&conn_id) {
                                            c.writer.send_control(&json!({ "type": "result", "ok": true }));
                                            c.writer.end();
                                        }
                                    } else if let Some(c) = conns.get_mut(&conn_id) {
                                        c.writer.send_control(&json!({ "type": "error", "message": "Invalid session file" }));
                                        c.writer.end();
                                    }
                                }
                                "signal" => {
                                    let target = active_viewer_id(&viewer_order, &viewers)
                                        .or_else(|| viewer_order.back().copied());
                                    let Some(target_id) = target else {
                                        if let Some(c) = conns.get_mut(&conn_id) {
                                            c.writer.send_control(&json!({
                                                "type": "result",
                                                "ok": false,
                                                "message": "No terminal client is connected to this session.",
                                            }));
                                            c.writer.end();
                                        }
                                        continue;
                                    };
                                    let sig_id = Uuid::new_v4().to_string();
                                    pending_signals.insert(
                                        sig_id.clone(),
                                        PendingSignal {
                                            caller_conn_id: conn_id,
                                            deadline: Instant::now() + Duration::from_secs(SIGNAL_TIMEOUT_SECS),
                                        },
                                    );
                                    if let Some(viewer_conn) = conns.get(&target_id) {
                                        viewer_conn.writer.send_control(&json!({
                                            "type": "signal",
                                            "id": sig_id,
                                            "signal": message.get("signal").cloned().unwrap_or(Value::Null),
                                        }));
                                    }
                                }
                                _ => {
                                    if let Some(c) = conns.get_mut(&conn_id) {
                                        c.writer.send_control(&json!({ "type": "error", "message": "Unknown terminal operation" }));
                                        c.writer.end();
                                    }
                                }
                            }
                            continue;
                        }

                        // Handle viewer `attach`.
                        if msg_type == "attach" && !attached {
                            let proto = message.get("protocol").and_then(Value::as_u64).unwrap_or(0) as u32;
                            if proto != TERMINAL_PROTOCOL_VERSION {
                                if let Some(c) = conns.get_mut(&conn_id) {
                                    c.writer.send_control(&json!({
                                        "type": "error",
                                        "message": "Terminal service protocol mismatch; install the current Outpost machine service and restart this session",
                                    }));
                                    c.writer.end();
                                }
                                continue;
                            }
                            let cols = message.get("cols").and_then(Value::as_u64).unwrap_or(0) as u16;
                            let rows = message.get("rows").and_then(Value::as_u64).unwrap_or(0) as u16;
                            if !valid_terminal_size(cols, rows) {
                                if let Some(c) = conns.get_mut(&conn_id) {
                                    c.writer.send_control(&json!({ "type": "error", "message": "Invalid terminal size" }));
                                    c.writer.end();
                                }
                                continue;
                            }
                            let scrollback: Option<Scrollback> = match message.get("scrollback") {
                                None | Some(Value::Null) => None,
                                Some(v) => match serde_json::from_value::<Scrollback>(v.clone()) {
                                    Ok(s) if s.is_valid() => Some(s),
                                    _ => {
                                        if let Some(c) = conns.get_mut(&conn_id) {
                                            c.writer.send_control(&json!({ "type": "error", "message": "Invalid scrollback limit" }));
                                            c.writer.end();
                                        }
                                        continue;
                                    }
                                },
                            };
                            if restoring_count.load(Ordering::SeqCst) >= 2 {
                                if let Some(c) = conns.get_mut(&conn_id) {
                                    c.writer.send_control(&json!({
                                        "type": "error",
                                        "retryable": true,
                                        "message": "Other viewers are restoring. Trying again shortly.",
                                    }));
                                    c.writer.end();
                                }
                                continue;
                            }

                            if controller.is_none() {
                                resize_term(
                                    cols,
                                    rows,
                                    child_exited,
                                    &mut term,
                                    &mut pty_master,
                                    &conns,
                                    &viewers,
                                );
                            }
                            term.ensure_scrollback(scrollback);
                            let checkpoint_parts = term.capture_checkpoint(scrollback);

                            if let Some(conn) = conns.get_mut(&conn_id) {
                                conn.attached = true;
                                let guard = RestoreGuard::acquire(restoring_count.clone());
                                for part in checkpoint_parts {
                                    conn.writer.send_control(&json!({
                                        "type": "restore",
                                        "checkpoint": part,
                                    }));
                                }
                                conn.writer.send_control(&json!({ "type": "ready" }));
                                conn.writer.mark_restore_end(guard);
                                conn.writer.send_control(&json!({
                                    "type": "activity",
                                    "activity": activity.current(),
                                }));
                                let delivery_status = deliveries.status_snapshot(
                                    now_ms(),
                                    current_delivery_mode(),
                                    activity.current(),
                                );
                                conn.writer.send_control(&deliveries_control_payload(delivery_status));
                            }
                            viewers.insert(
                                conn_id,
                                ViewerState {
                                    cols,
                                    rows,
                                    active: false,
                                    scrollback,
                                    images: TerminalImages::default(),
                                    uploads: TerminalUploads::new(state.clone(), record.id.clone()),
                                    file_reads: 0,
                                },
                            );
                            viewer_order.push_back(conn_id);
                            if controller.is_none() {
                                controller = Some(conn_id);
                            }
                            continue;
                        }

                        // Attached viewer control messages.
                        let req_id = message.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
                        match msg_type {
                            "ping" => {
                                if let Some(c) = conns.get(&conn_id) {
                                    c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": true }));
                                }
                            }
                            "acknowledge" => {
                                let cid = message.get("completionId").and_then(Value::as_str).unwrap_or("");
                                let (_, changed) = activity.acknowledge(cid);
                                if let Some(act) = changed {
                                    broadcast_control(&json!({ "type": "activity", "activity": act }), &conns, &viewers);
                                }
                                if let Some(c) = conns.get(&conn_id) {
                                    c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": true }));
                                }
                            }
                            "draft" => {
                                if let Some(active) = message.get("active").and_then(Value::as_bool) {
                                    deliveries.set_draft(conn_id, active);
                                    run_delivery_tick(
                                        &mut deliveries,
                                        &activity,
                                        &term,
                                        child_exited,
                                        &mut held_input,
                                        &pty_write_tx,
                                        &conns,
                                        &viewers,
                                        &loop_tx,
                                    );
                                }
                            }
                            "deliver-now" => {
                                deliveries.deliver_now();
                                run_delivery_tick(
                                    &mut deliveries,
                                    &activity,
                                    &term,
                                    child_exited,
                                    &mut held_input,
                                    &pty_write_tx,
                                    &conns,
                                    &viewers,
                                    &loop_tx,
                                );
                            }
                            "signal-result" => {
                                if let Some(waiter) = pending_signals.remove(&req_id)
                                    && let Some(caller) = conns.get_mut(&waiter.caller_conn_id)
                                {
                                    caller.writer.send_control(&json!({
                                        "type": "result",
                                        "ok": message.get("ok").and_then(Value::as_bool) == Some(true),
                                        "message": message.get("message").cloned().unwrap_or(Value::Null),
                                    }));
                                    caller.writer.end();
                                }
                            }
                            "clear" => {
                                term.clear();
                                broadcast_control(&json!({ "type": "clear" }), &conns, &viewers);
                                if let Some(c) = conns.get(&conn_id) {
                                    c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": true }));
                                }
                            }
                            "scrollback" => {
                                if let Some(lines_val) = message.get("lines")
                                    && let Ok(sb) = serde_json::from_value::<Scrollback>(lines_val.clone())
                                    && sb.is_valid()
                                {
                                    if let Some(v) = viewers.get_mut(&conn_id) {
                                        v.scrollback = Some(sb);
                                    }
                                    let max_lines = viewers
                                        .values()
                                        .map(|v| scrollback_to_lines(v.scrollback))
                                        .max()
                                        .unwrap_or(DEFAULT_HISTORY)
                                        .max(DEFAULT_HISTORY);
                                    term.set_scrollback(max_lines);
                                }
                            }
                            "resize" => {
                                let cols = message.get("cols").and_then(Value::as_u64).unwrap_or(0) as u16;
                                let rows = message.get("rows").and_then(Value::as_u64).unwrap_or(0) as u16;
                                if valid_terminal_size(cols, rows) {
                                    if let Some(v) = viewers.get_mut(&conn_id) {
                                        v.cols = cols;
                                        v.rows = rows;
                                    }
                                    if controller == Some(conn_id) {
                                        resize_term(
                                            cols,
                                            rows,
                                            child_exited,
                                            &mut term,
                                            &mut pty_master,
                                            &conns,
                                            &viewers,
                                        );
                                    }
                                }
                            }
                            "focus" => {
                                if let Some(active) = message.get("active").and_then(Value::as_bool) {
                                    let dims = viewers.get_mut(&conn_id).map(|v| {
                                        v.active = active;
                                        (v.cols, v.rows)
                                    });
                                    if active {
                                        viewer_order.retain(|&id| id != conn_id);
                                        viewer_order.push_back(conn_id);
                                        controller = Some(conn_id);
                                        if let Some((cols, rows)) = dims {
                                            resize_term(
                                                cols,
                                                rows,
                                                child_exited,
                                                &mut term,
                                                &mut pty_master,
                                                &conns,
                                                &viewers,
                                            );
                                        }
                                    } else if controller == Some(conn_id) {
                                        let next = active_viewer_id(&viewer_order, &viewers).unwrap_or(conn_id);
                                        controller = Some(next);
                                        if let Some(v) = viewers.get(&next) {
                                            resize_term(
                                                v.cols,
                                                v.rows,
                                                child_exited,
                                                &mut term,
                                                &mut pty_master,
                                                &conns,
                                                &viewers,
                                            );
                                        }
                                    }
                                }
                            }
                            "send" | "paste" => {
                                let Some(data) = message.get("data").and_then(Value::as_str) else {
                                    continue;
                                };
                                if data.len() > MAX_INPUT_MESSAGE_BYTES {
                                    if let Some(c) = conns.get(&conn_id) {
                                        c.writer.send_control(&json!({
                                            "type": "result",
                                            "id": req_id,
                                            "ok": false,
                                            "message": "Input exceeds 64 KiB",
                                        }));
                                    }
                                    continue;
                                }
                                if child_exited {
                                    if let Some(c) = conns.get(&conn_id) {
                                        c.writer.send_control(&json!({
                                            "type": "result",
                                            "id": req_id,
                                            "ok": false,
                                            "message": "The coding tool exited.",
                                        }));
                                    }
                                } else {
                                    let payload = if msg_type == "paste" && term.bracketed_paste() {
                                        format!("\x1b[200~{data}\x1b[201~").into_bytes()
                                    } else {
                                        data.as_bytes().to_vec()
                                    };
                                    write_pty(payload, &mut held_input, child_exited, &pty_write_tx);
                                    if let Some(act) = activity.on_user_input() {
                                        broadcast_control(&json!({ "type": "activity", "activity": act }), &conns, &viewers);
                                    }
                                    if msg_type == "paste" {
                                        deliveries.on_paste(data.as_bytes(), now_ms());
                                    } else {
                                        deliveries.on_input(data.as_bytes(), now_ms());
                                    }
                                    if let Some(c) = conns.get(&conn_id) {
                                        c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": true }));
                                    }
                                }
                            }
                            "image-write" => {
                                let transfer = message.get("transfer").and_then(Value::as_str).unwrap_or("");
                                let mime = message.get("mime").and_then(Value::as_str).unwrap_or("");
                                let size = message.get("size").and_then(Value::as_u64).unwrap_or(0) as usize;
                                let offset = message.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
                                let chunk = message.get("chunk").and_then(Value::as_str).unwrap_or("");
                                let res = match viewers.get_mut(&conn_id) {
                                    Some(v) => v.images.write_b64_chunk(transfer, mime, size, offset, chunk),
                                    None => Err(MachineError::bad_request("Not attached")),
                                };
                                if let Some(c) = conns.get(&conn_id) {
                                    match res {
                                        Ok(()) => c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": true })),
                                        Err(e) => c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": false, "message": e.message })),
                                    }
                                }
                            }
                            "image-paste" => {
                                let transfer = message.get("transfer").and_then(Value::as_str).unwrap_or("");
                                let mode: Option<ImagePasteMode> = message
                                    .get("mode")
                                    .and_then(|v| serde_json::from_value(v.clone()).ok());
                                let Some(mode) = mode.filter(|_| is_key_id(transfer)) else {
                                    if let Some(c) = conns.get(&conn_id) {
                                        c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": false, "message": "Invalid image paste." }));
                                    }
                                    continue;
                                };
                                let taken = viewers
                                    .get_mut(&conn_id)
                                    .ok_or_else(|| MachineError::bad_request("Not attached"))
                                    .and_then(|v| v.images.take_ready(transfer));
                                match taken {
                                    Err(err) => {
                                        if let Some(c) = conns.get(&conn_id) {
                                            c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": false, "message": err.message }));
                                        }
                                    }
                                    Ok((image, _guard)) => {
                                        let cb = clipboard.clone();
                                        let wait_until = if mode == ImagePasteMode::Attachment {
                                            Some(next_image_paste)
                                        } else {
                                            None
                                        };
                                        let tx = loop_tx.clone();
                                        let tx_key = loop_tx.clone();
                                        let tx_path = loop_tx.clone();
                                        tokio::spawn(async move {
                                            let _keep_budget_guard = _guard;
                                            if let Some(until) = wait_until {
                                                let now = Instant::now();
                                                if until > now {
                                                    tokio::time::sleep(until - now).await;
                                                }
                                            }
                                            let res = paste_terminal_image(
                                                &image,
                                                mode,
                                                image_strategy,
                                                || false,
                                                || false,
                                                cb.as_deref(),
                                                move || {
                                                    let (rtx, rrx) = oneshot::channel();
                                                    let _ = tx_key.send(LoopMsg::PasteSendKey { reply_tx: rtx });
                                                    rrx.blocking_recv().unwrap_or_else(|_| {
                                                        Err(MachineError::conflict("The coding tool exited."))
                                                    })
                                                },
                                                move |img| {
                                                    let (rtx, rrx) = oneshot::channel();
                                                    let _ = tx_path.send(LoopMsg::PasteWritePath {
                                                        image: img.clone(),
                                                        reply_tx: rtx,
                                                    });
                                                    // Wait for event loop via block_in_place so we don't starve tokio.
                                                    tokio::task::block_in_place(|| {
                                                        rrx.blocking_recv().unwrap_or_else(|_| {
                                                            Err(MachineError::conflict("The coding tool exited."))
                                                        })
                                                    })
                                                },
                                            )
                                            .await;
                                            let _ = tx.send(LoopMsg::PasteFinished {
                                                conn_id,
                                                req_id,
                                                result: res,
                                            });
                                        });
                                    }
                                }
                            }
                            "file-write" => {
                                let transfer = message.get("transfer").and_then(Value::as_str).unwrap_or("");
                                let name = message.get("name").and_then(Value::as_str).unwrap_or("");
                                let size = message.get("size").and_then(Value::as_u64).unwrap_or(0);
                                let offset = message.get("offset").and_then(Value::as_u64).unwrap_or(0);
                                let chunk = message.get("chunk").and_then(Value::as_str).unwrap_or("");
                                let res = match viewers.get_mut(&conn_id) {
                                    Some(v) => v.uploads.write(transfer, name, size, offset, chunk),
                                    None => Err(MachineError::bad_request("Not attached")),
                                };
                                if let Some(c) = conns.get(&conn_id) {
                                    match res {
                                        Ok(()) => c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": true })),
                                        Err(e) => c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": false, "message": e.message })),
                                    }
                                }
                            }
                            "file-commit" => {
                                let transfer = message.get("transfer").and_then(Value::as_str).unwrap_or("").to_owned();
                                if let Some(v) = viewers.get_mut(&conn_id) {
                                    let res = v.uploads.commit(&transfer).await;
                                    let _ = loop_tx.send(LoopMsg::FileCommitDone { conn_id, req_id, result: res });
                                }
                            }
                            "file-cancel" => {
                                let transfer = message.get("transfer").and_then(Value::as_str).unwrap_or("");
                                if let Some(v) = viewers.get_mut(&conn_id) {
                                    v.uploads.cancel(transfer);
                                }
                                if let Some(c) = conns.get(&conn_id) {
                                    c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": true }));
                                }
                            }
                            "file-list" => {
                                let files = list_files(&state, &record.id);
                                if let Some(c) = conns.get(&conn_id) {
                                    c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": true, "files": files }));
                                }
                            }
                            "file-remove" => {
                                let fid = message.get("file").and_then(Value::as_str).unwrap_or("").to_owned();
                                if !is_session_file_id(&fid) {
                                    if let Some(c) = conns.get(&conn_id) {
                                        c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": false, "message": "Invalid session file ID." }));
                                    }
                                    continue;
                                }
                                let st = state.clone();
                                let sid = record.id.clone();
                                let tx = loop_tx.clone();
                                tokio::spawn(async move {
                                    let res = remove_file(&st, &sid, &fid).await;
                                    let _ = tx.send(LoopMsg::FileRemoveDone { conn_id, req_id, result: res });
                                });
                            }
                            "file-read" => {
                                let fid = message.get("file").and_then(Value::as_str).unwrap_or("").to_owned();
                                let offset = message.get("offset").and_then(Value::as_u64).unwrap_or(0);
                                if !is_session_file_id(&fid) {
                                    if let Some(c) = conns.get(&conn_id) {
                                        c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": false, "message": "Invalid session file request" }));
                                    }
                                    continue;
                                }
                                if viewers.get(&conn_id).is_none_or(|v| v.file_reads >= MAX_CONCURRENT_FILE_READS) {
                                    if let Some(c) = conns.get(&conn_id) {
                                        c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": false, "message": "Too many concurrent file reads." }));
                                    }
                                    continue;
                                }
                                if let Some(v) = viewers.get_mut(&conn_id) {
                                    v.file_reads += 1;
                                }
                                let st = state.clone();
                                let sid = record.id.clone();
                                let tx = loop_tx.clone();
                                tokio::spawn(async move {
                                    let res = tokio::task::spawn_blocking(move || read_file_chunk(&st, &sid, &fid, offset))
                                        .await
                                        .unwrap_or_else(|_| Err(MachineError::internal("File read task failed")));
                                    let _ = tx.send(LoopMsg::FileReadDone { conn_id, req_id, result: res });
                                });
                            }
                            "image-read" => {
                                let img_id = message.get("image").and_then(Value::as_str).unwrap_or("");
                                let offset = message.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
                                if !is_hex_lower(img_id, 32) {
                                    if let Some(c) = conns.get(&conn_id) {
                                        c.writer.send_control(&json!({ "type": "result", "id": req_id, "ok": false, "message": "Invalid inline image request" }));
                                    }
                                    continue;
                                }
                                if let Some(c) = conns.get(&conn_id) {
                                    if let Some((mime, size, chunk)) = inline_store.read(img_id, offset) {
                                        c.writer.send_control(&json!({
                                            "type": "result",
                                            "id": req_id,
                                            "ok": true,
                                            "chunk": STANDARD.encode(chunk),
                                            "size": size,
                                            "mime": mime.as_str(),
                                        }));
                                    } else {
                                        c.writer.send_control(&json!({
                                            "type": "result",
                                            "id": req_id,
                                            "ok": false,
                                            "message": "This image is no longer available.",
                                        }));
                                    }
                                }
                            }
                            _ => {
                                if let Some(c) = conns.get_mut(&conn_id) {
                                    c.writer.send_control(&json!({ "type": "error", "message": "Unknown terminal operation" }));
                                    c.writer.end();
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // Graceful teardown.
    accept_task.abort();
    let _ = activity.exited();
    deliveries.exited(|mark, prompt| {
        read_transcript_answer(adapter, &record, activity.conversation(), mark, prompt)
    });

    for (_, waiter) in pending_signals.drain() {
        if let Some(c) = conns.get_mut(&waiter.caller_conn_id) {
            c.writer.send_control(&json!({
                "type": "result",
                "ok": false,
                "message": "The terminal client disconnected.",
            }));
            c.writer.end();
        }
    }
    for (cid, conn) in &mut conns {
        if viewers.contains_key(cid) {
            conn.writer.end_viewer();
        } else {
            conn.writer.end();
        }
    }
    let _ = std::fs::remove_file(state.path(&config.socket));
    if let Some(cb) = clipboard {
        cb.close();
    }
    if let Some(p) = proxy {
        p.close();
    }
    drop(pty_write_tx);
    drop(pty_master);

    // Give healthy viewers a short window to flush their exit frame before returning.
    tokio::time::sleep(Duration::from_millis(50)).await;
    Ok(())
}

/// Snapshot the current transcript position before typing a queued delivery.
///
/// Harnesses that name a conversation only at the first prompt (Codex, Antigravity CLI, Nex)
/// start with an empty `conversation` and produce `None`; once their hook reports the new
/// conversation, [`read_transcript_answer`] reads it from offset 0.
fn snapshot_transcript_mark(
    adapter: &dyn Harness,
    record: &StoredSession,
    conversation: &str,
) -> Option<TranscriptMark> {
    if conversation.is_empty() {
        return None;
    }
    let offset = adapter
        .transcript(record, conversation)
        .and_then(|path| std::fs::symlink_metadata(path).ok())
        .map(|meta| meta.len())
        .unwrap_or(0);
    Some(TranscriptMark { conversation: conversation.to_owned(), offset })
}

fn deliveries_control_payload(status: DeliveryStatus) -> Value {
    match status.reason {
        Some(reason) => json!({
            "type": "deliveries",
            "waiting": status.waiting,
            "reason": reason,
        }),
        None => json!({
            "type": "deliveries",
            "waiting": status.waiting,
        }),
    }
}

fn prompt_anchor_line(line: &str) -> &str {
    let trimmed = line.trim();
    match trimmed.char_indices().nth(200) {
        Some((idx, _)) => &trimmed[..idx],
        None => trimmed,
    }
}

fn prompt_matches_user_message(prompt: &str, recorded: &str) -> bool {
    let norm_prompt = prompt.replace("\r\n", "\n");
    let norm_prompt = norm_prompt.trim();
    if norm_prompt.is_empty() {
        return false;
    }
    let norm_recorded = recorded.replace("\r\n", "\n");
    if norm_recorded.contains(norm_prompt) {
        return true;
    }
    let mut lines = norm_prompt
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty());
    let Some(first) = lines.next() else {
        return false;
    };
    if !norm_recorded.contains(prompt_anchor_line(first)) {
        return false;
    }
    if let Some(second) = lines.next() {
        return norm_recorded.contains(prompt_anchor_line(second));
    }
    true
}

fn scan_transcript_for_answer(
    adapter: &dyn Harness,
    record: &StoredSession,
    conversation: &str,
    offset: u64,
    prompt: &str,
) -> TranscriptAnswer {
    let Some(path) = adapter.transcript(record, conversation) else {
        return TranscriptAnswer::default();
    };
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return TranscriptAnswer::default();
    };
    let size = meta.len();
    let format = adapter
        .history_session(
            &path,
            &adapter.store_of(record),
            &Scan::new(5, 16 * 1024 * 1024),
            &ScanCache::default(),
        )
        .map(|c| c.format)
        .unwrap_or_default();
    let start = if offset <= size { offset } else { 0 };
    let mut in_match = false;
    let mut cur_ended = false;
    let mut last_match: Option<TranscriptAnswer> = None;
    visit_lines(&path, start, |line| {
        let Some(rec) = line.record else {
            return true;
        };
        for message in adapter.history_messages(&rec, &format) {
            if message.kind != HistoryMessageKind::Message || message.text.trim().is_empty() {
                continue;
            }
            if message.role == HistoryMessageRole::User {
                if prompt_matches_user_message(prompt, &message.text) {
                    in_match = true;
                    cur_ended = false;
                    last_match = Some(TranscriptAnswer::default());
                } else {
                    in_match = false;
                }
            } else if in_match && !cur_ended && message.role == HistoryMessageRole::Assistant {
                let text: String = message.text.chars().take(16_000).collect();
                if let Some(m) = last_match.as_mut() {
                    m.reply = Some(text);
                }
            }
        }
        if in_match && !cur_ended && adapter.ends_turn(&rec, &format) {
            cur_ended = true;
            if let Some(m) = last_match.as_mut() {
                m.ended = true;
            }
        }
        true
    });
    last_match.unwrap_or_default()
}

/// Read the transcript reply for a typed delivery, handling both pre-existing conversations and
/// tools that create/report a new conversation on the first prompt (fresh start or post-`/new`).
fn read_transcript_answer(
    adapter: &dyn Harness,
    record: &StoredSession,
    active_conversation: &str,
    mark: Option<&TranscriptMark>,
    prompt: &str,
) -> TranscriptAnswer {
    match mark {
        Some(m) => {
            let ans = scan_transcript_for_answer(adapter, record, &m.conversation, m.offset, prompt);
            if ans.ended {
                return ans;
            }
            if !active_conversation.is_empty() && active_conversation != m.conversation {
                let switched =
                    scan_transcript_for_answer(adapter, record, active_conversation, 0, prompt);
                if switched.ended || switched.reply.is_some() {
                    return switched;
                }
            }
            ans
        }
        None => {
            if active_conversation.is_empty() {
                TranscriptAnswer::default()
            } else {
                scan_transcript_for_answer(adapter, record, active_conversation, 0, prompt)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use outpost_protocol::session::{DeliveryMode, SessionConfig};
    use std::collections::BTreeMap;
    use std::path::Path;

    fn agy_session(gemini_dir: &Path) -> StoredSession {
        let mut storage = BTreeMap::new();
        storage.insert(
            "ANTIGRAVITY_GEMINI_DIR".into(),
            gemini_dir.to_string_lossy().into_owned(),
        );
        StoredSession {
            id: "sess-agy".into(),
            name: "agy-delivery".into(),
            tool: HarnessId::Antigravity,
            root_dir: gemini_dir.to_string_lossy().into_owned(),
            created_at: "2026-12-09T00:00:00Z".into(),
            last_connected_at: None,
            storage,
            delivery: DeliveryMode::Auto,
            config: SessionConfig { revision: 1, launch: Default::default() },
            conversation: None,
            conversations: Vec::new(),
        }
    }

    fn write_agy_turn(gemini_dir: &Path, conv: &str, prompt: &str, reply: &str) {
        let path = gemini_dir
            .join("antigravity-cli/brain")
            .join(conv)
            .join(".system_generated/logs/transcript_full.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let line1 = json!({
            "type": "USER_INPUT",
            "content": format!("<USER_REQUEST>\n{prompt}\n</USER_REQUEST>"),
            "created_at": "2026-12-09T06:00:00Z",
        });
        let line2 = json!({
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "content": reply,
            "created_at": "2026-12-09T06:00:01Z",
        });
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .unwrap();
        use std::io::Write;
        writeln!(f, "{line1}").unwrap();
        writeln!(f, "{line2}").unwrap();
    }

    #[test]
    fn delivery_answer_resolves_for_fresh_and_switched_conversations() {
        let tmp = tempfile::tempdir().unwrap();
        let gemini = tmp.path().join("gemini");
        let record = agy_session(&gemini);
        let adapter = get_harness(HarnessId::Antigravity);
        let first_conv = "11111111-1111-1111-1111-111111111111";
        let second_conv = "22222222-2222-2222-2222-222222222222";

        // 1) Fresh session: mark is None before first prompt, then hook binds `first_conv`.
        assert!(snapshot_transcript_mark(adapter, &record, "").is_none());
        let prompt1 = "[Outpost: m1]\nFirst question";
        write_agy_turn(&gemini, first_conv, prompt1, "First answer");
        let ans1 = read_transcript_answer(adapter, &record, first_conv, None, prompt1);
        assert!(ans1.ended);
        assert_eq!(ans1.reply.as_deref(), Some("First answer"));

        // 2) Existing conversation: mark captures current byte offset; next prompt resolves after it.
        let mark2 = snapshot_transcript_mark(adapter, &record, first_conv).unwrap();
        assert!(mark2.offset > 0);
        let prompt2 = "[Outpost: m2]\nSecond question";
        write_agy_turn(&gemini, first_conv, prompt2, "Second answer");
        let ans2 = read_transcript_answer(adapter, &record, first_conv, Some(&mark2), prompt2);
        assert!(ans2.ended);
        assert_eq!(ans2.reply.as_deref(), Some("Second answer"));

        // 3) Post-/new switch: mark recorded `first_conv`, then prompt moved active conversation to `second_conv`.
        let mark3 = snapshot_transcript_mark(adapter, &record, first_conv).unwrap();
        let prompt3 = "[Outpost: m3]\nAfter /new";
        write_agy_turn(&gemini, second_conv, prompt3, "Fresh conversation answer");
        let ans3 = read_transcript_answer(adapter, &record, second_conv, Some(&mark3), prompt3);
        assert!(ans3.ended);
        assert_eq!(ans3.reply.as_deref(), Some("Fresh conversation answer"));

        // 4) Known conversation with no transcript file yet still gets a 0-offset mark.
        let third_conv = "33333333-3333-3333-3333-333333333333";
        let mark4 = snapshot_transcript_mark(adapter, &record, third_conv).unwrap();
        assert_eq!(mark4.conversation, third_conv);
        assert_eq!(mark4.offset, 0);
    }

    #[test]
    fn delivery_answer_distinguishes_same_sender_turns_on_offset_zero_and_ignores_later_user_turns() {
        let tmp = tempfile::tempdir().unwrap();
        let gemini = tmp.path().join("gemini");
        let record = agy_session(&gemini);
        let adapter = get_harness(HarnessId::Antigravity);
        let conv = "44444444-4444-4444-4444-444444444444";

        // Two messages from the exact same sender header `[Outpost: From @gpui]` with different bodies.
        let first_prompt = "[Outpost: From @gpui]\nFirst task body\n\nThis is a message from the Outpost session @gpui.";
        let second_prompt = "[Outpost: From @gpui]\nSecond task body\n\nThis is a message from the Outpost session @gpui.";
        write_agy_turn(&gemini, conv, first_prompt, "Old answer from turn 1");
        write_agy_turn(&gemini, conv, second_prompt, "New answer from turn 2");
        // Follow-up unrelated human turn after the delivered turn finished.
        write_agy_turn(&gemini, conv, "manual user follow-up", "Manual reply");

        // Scanning from offset 0 (`mark = None`) must NOT return "Old answer from turn 1" or "Manual reply".
        let ans = read_transcript_answer(adapter, &record, conv, None, second_prompt);
        assert!(ans.ended);
        assert_eq!(ans.reply.as_deref(), Some("New answer from turn 2"));

        // Even if the exact same prompt body is sent a second time, scanning from offset 0
        // resolves to the latest matching turn rather than an earlier completed turn.
        let path = gemini
            .join("antigravity-cli/brain")
            .join(conv)
            .join(".system_generated/logs/transcript_full.jsonl");
        let pending_user = json!({
            "type": "USER_INPUT",
            "content": format!("<USER_REQUEST>\n{second_prompt}\n</USER_REQUEST>"),
            "created_at": "2026-12-09T06:05:00Z",
        });
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            writeln!(f, "{pending_user}").unwrap();
        }
        let still_running = read_transcript_answer(adapter, &record, conv, None, second_prompt);
        assert!(!still_running.ended);
        assert!(still_running.reply.is_none());

        let final_reply = json!({
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "content": "Fresh third turn answer",
            "created_at": "2026-12-09T06:05:05Z",
        });
        {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
            writeln!(f, "{final_reply}").unwrap();
        }
        let finished = read_transcript_answer(adapter, &record, conv, None, second_prompt);
        assert!(finished.ended);
        assert_eq!(finished.reply.as_deref(), Some("Fresh third turn answer"));
    }
}
