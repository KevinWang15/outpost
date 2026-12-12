//! Phase 3 integration tests for `outpost-machine` core:
//! - Live persistent PTY `serve` daemon (Checkpoint v1 restore, multi-viewer, OSC 7501, files,
//!   and orphan-descendant-immune `child.wait()` exit drain)
//! - Multiplexed `node` daemon (`NODE_MAGIC`, RPCs, streaming `file-receive` + `file-read`,
//!   and reverse `agent` IPC calls)
//! - Native pure-Rust Linux `x11rb` + private `Xvfb` clipboard round-trip (PNG offer + pixel read
//!   acknowledgement + XFixes text copy -> OSC 52)

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use bytes::{BufMut, Bytes, BytesMut};
use futures_util::{SinkExt, StreamExt};
use outpost_machine::db::{MachineDb, StoredSession};
use outpost_machine::installation::enroll_ssh;
use outpost_machine::ipc::{self, FrameCodec};
use outpost_machine::launch::TerminalServeConfig;
use outpost_machine::node::serve_node_io;
use outpost_machine::state::{now_iso, StateDir};
use outpost_machine::terminal::serve_terminal_with_config;
use outpost_protocol::frame::{Frame, FrameKind};
use outpost_protocol::harness::HarnessId;
use outpost_protocol::machine::{MachineMessage, StreamKind, NODE_MAGIC};
use outpost_protocol::session::{DeliveryMode, LaunchSettings, SessionConfig};
use outpost_protocol::terminal::{Checkpoint, TERMINAL_PROTOCOL_VERSION};
use outpost_vt::checkpoint::restore_checkpoint;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio_util::codec::Framed;
use uuid::Uuid;

fn insert_dummy_session(state: &StateDir, root_dir: &str, tool: HarnessId) -> String {
    let sid = Uuid::new_v4().to_string();
    let mut db = MachineDb::open(state).unwrap();
    db.insert_session(
        &StoredSession {
            id: sid.clone(),
            name: format!("test-{}", &sid[..8]),
            tool,
            root_dir: root_dir.to_owned(),
            created_at: now_iso(),
            last_connected_at: None,
            storage: outpost_machine::harnesses::get_harness(tool).storage(root_dir.to_owned()),
            delivery: DeliveryMode::Auto,
            config: SessionConfig { revision: 1, launch: LaunchSettings::default() },
            conversation: None,
            conversations: Vec::new(),
        },
        None,
    )
    .unwrap();
    sid
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn nex_delivery_follows_discovered_transcript() {
    let tmp = tempfile::tempdir().unwrap();
    let state = StateDir::from_path(tmp.path().join(".outpost"));
    state.ensure_private().unwrap();
    let root = tmp.path().to_str().unwrap();
    let sid = insert_dummy_session(&state, root, HarnessId::Nex);
    let socket = StateDir::terminal_socket_rel(&sid);
    std::fs::create_dir_all(tmp.path().join(".config/nex/sessions")).unwrap();

    // Like Nex, the child keeps its session open, emits working/idle and
    // can continue a response without a second real user prompt.
    let script = r#"
        IFS= read -r line
        exec 3>.config/nex/sessions/abcd1234.jsonl
        printf '\033]7501;state=working:app=nex\007'
        printf '{"type":"message","msg":{"role":"user","content":"%s"}}\n' "$line" >&3
        echo '{"type":"message","msg":{"role":"assistant","content":"Progress："}}' >&3
        echo '{"type":"message","msg":{"role":"user","synthetic":true,"content":"Continue"}}' >&3
        echo '{"type":"message","msg":{"role":"assistant","content":"pong"}}' >&3
        printf '\033]7501;state=idle:app=nex\007'
        IFS= read -r line
    "#;
    let config = TerminalServeConfig {
        socket: socket.clone(),
        session: sid,
        revision: 1,
        conversation: String::new(),
        command: vec!["/bin/sh".into(), "-c".into(), script.into()],
        cwd: root.to_owned(),
        env: BTreeMap::new(),
        cols: 80,
        rows: 24,
        scrollback: None,
        proxy: None,
    };
    let server = tokio::spawn(serve_terminal_with_config(state.clone(), config));
    let send = json!({"type":"deliver","key":"first","text":"ping","files":[]});
    let poll = json!({"type":"deliveries","keys":["first"]});
    let timeout = Duration::from_secs(2);
    tokio::time::timeout(Duration::from_secs(8), async {
        while ipc::request(&state, &socket, &send, timeout).await.unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        loop {
            let reply = ipc::request(&state, &socket, &poll, timeout).await.unwrap().unwrap();
            let item = &reply["deliveries"][0];
            assert_ne!(item["state"], "failed", "{item}");
            if item["state"] == "done" {
                assert_eq!(item["reply"], "pong");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }).await.unwrap();
    ipc::request(&state, &socket, &json!({"type":"stop"}), timeout).await.unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn pty_serve_checkpoint_restore_osc7501_files_and_orphan_exit() {
    let tmp = tempfile::tempdir().unwrap();
    let state = StateDir::from_path(tmp.path().join(".outpost"));
    state.ensure_private().unwrap();
    let sid = insert_dummy_session(&state, tmp.path().to_str().unwrap(), HarnessId::Claude);
    let sock_rel = StateDir::terminal_socket_rel(&sid);

    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    env.insert("TERM".into(), "xterm-256color".into());

    // Script:
    // 1. Prints greeting + OSC 7501 working + done
    // 2. Waits for a line from stdin (`go`)
    // 3. Spawns a background orphan (`sleep 30`) that inherits stdout, prints `BYE-NOW`, and exits!
    #[cfg(unix)]
    let command: Vec<String> = {
        let script = concat!(
            "printf 'HELLO-OUTPOST\\r\\n'; ",
            "printf '\\033]7501;state=working:app=claude\\007'; ",
            "printf '\\033]7501;state=done:app=claude\\007'; ",
            "IFS= read -r line; ",
            "printf 'ECHO:%s\\r\\n' \"$line\"; ",
            "(sleep 30) & ",
            "printf 'BYE-NOW\\r\\n'; ",
            "exit 0"
        );
        vec!["/bin/sh".into(), "-c".into(), script.into()]
    };
    #[cfg(windows)]
    let command: Vec<String> = {
        let script = concat!(
            "[Console]::Write(\"HELLO-OUTPOST`r`n\"); ",
            "$e=[char]27; $b=[char]7; ",
            "[Console]::Write(\"${e}]7501;state=working:app=claude${b}\"); ",
            "[Console]::Write(\"${e}]7501;state=done:app=claude${b}\"); ",
            "$line = [Console]::ReadLine(); ",
            "[Console]::Write(\"ECHO:${line}`r`n\"); ",
            "Start-Process -WindowStyle Hidden cmd.exe -ArgumentList '/c timeout /t 30 >nul'; ",
            "[Console]::Write(\"BYE-NOW`r`n\"); ",
            "exit 0"
        );
        vec![
            "powershell.exe".into(),
            "-NoProfile".into(),
            "-Command".into(),
            script.into(),
        ]
    };

    let cfg = TerminalServeConfig {
        scrollback: None,
        socket: sock_rel.clone(),
        session: sid.clone(),
        revision: 1,
        conversation: String::new(),
        command,
        cwd: tmp.path().to_string_lossy().into_owned(),
        env,
        cols: 80,
        rows: 24,
        proxy: None,
    };

    let serve_state = state.clone();
    let serve_handle = tokio::spawn(async move {
        serve_terminal_with_config(serve_state, cfg).await.unwrap();
    });

    // Wait for IPC socket to accept `status`.
    let mut status = None;
    for _ in 0..80 {
        if let Ok(Some(s)) =
            ipc::request(&state, &sock_rel, &json!({ "type": "status" }), Duration::from_secs(2))
                .await
        {
            status = Some(s);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let status = status.expect("serve daemon did not become ready");
    assert_eq!(status["protocol"], TERMINAL_PROTOCOL_VERSION);

    // Wait for the shell (or PowerShell on Windows ConPTY) to emit HELLO-OUTPOST and OSC 7501 done.
    for _ in 0..200 {
        if let Ok(Some(s)) =
            ipc::request(&state, &sock_rel, &json!({ "type": "status" }), Duration::from_secs(2))
                .await
            && s.pointer("/activity/state").and_then(|v| v.as_str()) == Some("finished")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Attach viewer #1 and verify Checkpoint v1 restores `HELLO-OUTPOST` + activity `finished`.
    let stream1 = ipc::connect(&state, &sock_rel).await.unwrap().unwrap();
    let mut v1 = Framed::new(stream1, FrameCodec::new());
    v1.send(Frame::control(Bytes::from(
        serde_json::to_vec(&json!({
            "type": "attach",
            "protocol": TERMINAL_PROTOCOL_VERSION,
            "cols": 80,
            "rows": 24
        }))
        .unwrap(),
    )))
    .await
    .unwrap();

    let mut checkpoints = Vec::new();
    let mut saw_ready = false;
    let mut saw_finished = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline && !(saw_ready && saw_finished) {
        let frame = tokio::time::timeout(Duration::from_secs(3), v1.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if frame.kind == FrameKind::Control {
            let msg: Value = serde_json::from_slice(&frame.payload).unwrap();
            match msg["type"].as_str() {
                Some("restore") => {
                    let cp: Checkpoint = serde_json::from_value(msg["checkpoint"].clone()).unwrap();
                    checkpoints.push(cp);
                }
                Some("ready") => saw_ready = true,
                Some("activity") if msg["activity"]["state"] == "finished" => {
                    saw_finished = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_ready, "viewer 1 should receive ready");
    assert!(saw_finished, "viewer 1 should observe OSC 7501 finished activity");
    assert!(!checkpoints.is_empty());

    // Restore captured Checkpoint v1 into a fresh alacritty_terminal and verify line 0.
    use outpost_vt::alacritty_terminal::{
        event::VoidListener,
        grid::Dimensions,
        index::{Column, Line},
        term::{Config, Term},
    };
    struct Dim(usize, usize);
    impl Dimensions for Dim {
        fn total_lines(&self) -> usize { self.1 }
        fn screen_lines(&self) -> usize { self.1 }
        fn columns(&self) -> usize { self.0 }
    }
    let cfg = Config { scrolling_history: 10_000, ..Default::default() };
    let mut restored = Term::new(cfg.clone(), &Dim(80, 24), VoidListener);
    let mut parser = outpost_vt::alacritty_terminal::vte::ansi::Processor::new();
    let seen_images = restore_checkpoint(&checkpoints, &mut restored, &mut parser, cfg, VoidListener).unwrap();
    assert!(!seen_images);
    let row0: String = (0..13)
        .map(|c| restored.grid()[Line(0)][Column(c)].c)
        .collect();
    assert_eq!(row0, "HELLO-OUTPOST");

    // Upload a file via file-write / file-commit and read it back via file-read.
    let content = b"Rust machine file roundtrip!";
    let transfer_id = "upload1";
    v1.send(Frame::control(Bytes::from(
        serde_json::to_vec(&json!({
            "type": "file-write",
            "id": "fw1",
            "transfer": transfer_id,
            "name": "note.txt",
            "size": content.len(),
            "offset": 0,
            "chunk": STANDARD.encode(content),
        }))
        .unwrap(),
    )))
    .await
    .unwrap();
    v1.send(Frame::control(Bytes::from(
        serde_json::to_vec(&json!({
            "type": "file-commit",
            "id": "fc1",
            "transfer": transfer_id,
        }))
        .unwrap(),
    )))
    .await
    .unwrap();

    let mut committed_file_id = None;
    let mut got_fw1 = false;
    while !(got_fw1 && committed_file_id.is_some()) {
        let frame = tokio::time::timeout(Duration::from_secs(3), v1.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if frame.kind == FrameKind::Control {
            let msg: Value = serde_json::from_slice(&frame.payload).unwrap();
            if msg["type"] == "result" && msg["id"] == "fw1" {
                assert_eq!(msg["ok"], true);
                got_fw1 = true;
            } else if msg["type"] == "result" && msg["id"] == "fc1" {
                assert_eq!(msg["ok"], true);
                committed_file_id = msg["file"]["id"].as_str().map(str::to_owned);
            }
        }
    }
    let fid = committed_file_id.unwrap();
    v1.send(Frame::control(Bytes::from(
        serde_json::to_vec(&json!({
            "type": "file-read",
            "id": "fr1",
            "file": fid,
            "offset": 0,
        }))
        .unwrap(),
    )))
    .await
    .unwrap();
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(3), v1.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if frame.kind == FrameKind::Control {
            let msg: Value = serde_json::from_slice(&frame.payload).unwrap();
            if msg["type"] == "result" && msg["id"] == "fr1" {
                assert_eq!(msg["ok"], true);
                let decoded = STANDARD.decode(msg["chunk"].as_str().unwrap()).unwrap();
                assert_eq!(decoded, content);
                break;
            }
        }
    }

    // Send input to wake the script so it spawns the 30s orphan and exits.
    // Even though `sleep 30` holds the PTY slave FD open, `serve` MUST finish within ~2s!
    v1.send(Frame::input(Bytes::from_static(b"ping123\r")))
        .await
        .unwrap();

    let mut live_out = String::new();
    let mut saw_exit = false;
    let exit_deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < exit_deadline && !saw_exit {
        match tokio::time::timeout(Duration::from_secs(3), v1.next()).await {
            Ok(Some(Ok(frame))) => match frame.kind {
                FrameKind::Output => {
                    live_out.push_str(&String::from_utf8_lossy(&frame.payload));
                }
                FrameKind::Control => {
                    let msg: Value = serde_json::from_slice(&frame.payload).unwrap();
                    if msg["type"] == "exit" {
                        saw_exit = true;
                    }
                }
                _ => {}
            },
            _ => break,
        }
    }
    assert!(live_out.contains("ECHO:ping123"), "got live_out: {live_out:?}");
    assert!(live_out.contains("BYE-NOW"), "got live_out: {live_out:?}");
    assert!(saw_exit, "viewer should receive exit frame even with sleeping orphan");

    tokio::time::timeout(Duration::from_secs(3), serve_handle)
        .await
        .expect("serve daemon must not hang on orphaned descendant")
        .unwrap();
}

#[tokio::test]
async fn node_mux_rpcs_streaming_files_and_reverse_agent_call() {
    let tmp = tempfile::tempdir().unwrap();
    let state = StateDir::from_path(tmp.path().join(".outpost"));
    state.ensure_private().unwrap();
    let node_sock = format!("run/node-{}.sock", "c".repeat(32));
    enroll_ssh(&state, &node_sock, false).await.unwrap();
    let sid = insert_dummy_session(&state, tmp.path().to_str().unwrap(), HarnessId::Claude);

    let (server_to_node_wr, node_in) = tokio::io::duplex(256 * 1024);
    let (node_out, mut server_from_node_rd) = tokio::io::duplex(256 * 1024);

    let node_state = state.clone();
    let node_sock_clone = node_sock.clone();
    let node_task = tokio::spawn(async move {
        serve_node_io(node_state, &node_sock_clone, node_in, node_out)
            .await
            .unwrap();
    });

    // 1. Verify NODE_MAGIC + Hello control frame.
    let mut magic = [0u8; 16];
    server_from_node_rd.read_exact(&mut magic).await.unwrap();
    assert_eq!(&magic[..], NODE_MAGIC);

    let mut srv_rd = Framed::new(server_from_node_rd, FrameCodec::new());
    let mut srv_wr = Framed::new(server_to_node_wr, FrameCodec::new());

    let hello_frame = srv_rd.next().await.unwrap().unwrap();
    assert_eq!(hello_frame.kind, FrameKind::Control);
    let hello: MachineMessage = serde_json::from_slice(&hello_frame.payload).unwrap();
    assert!(matches!(hello, MachineMessage::Hello { protocol: 1, .. }));

    // 2. Call `sessions.list` RPC.
    srv_wr
        .send(Frame::control(Bytes::from(
            serde_json::to_vec(&MachineMessage::Call {
                id: "call-1".into(),
                op: "sessions.list".into(),
                args: json!({}),
            })
            .unwrap(),
        )))
        .await
        .unwrap();
    let res_frame = srv_rd.next().await.unwrap().unwrap();
    let res_msg: MachineMessage = serde_json::from_slice(&res_frame.payload).unwrap();
    match res_msg {
        MachineMessage::Result { id, ok, data, .. } => {
            assert_eq!(id, "call-1");
            assert!(ok);
            let sessions = data.unwrap()["sessions"].as_array().unwrap().len();
            assert_eq!(sessions, 1);
        }
        other => panic!("unexpected: {other:?}"),
    }

    // 3. Stream a 180 KiB file IN via StreamKind::FileReceive and back OUT via StreamKind::FileRead.
    let payload: Vec<u8> = (0..(180 * 1024)).map(|i| (i % 251) as u8).collect();
    srv_wr
        .send(Frame::control(Bytes::from(
            serde_json::to_vec(&MachineMessage::Open {
                stream: 7,
                kind: StreamKind::FileReceive,
                args: json!({
                    "session": sid,
                    "name": "blob.bin",
                    "size": payload.len(),
                }),
            })
            .unwrap(),
        )))
        .await
        .unwrap();
    let opened = serde_json::from_slice::<MachineMessage>(&srv_rd.next().await.unwrap().unwrap().payload).unwrap();
    assert!(matches!(opened, MachineMessage::Opened { stream: 7, .. }));

    for chunk in payload.chunks(64 * 1024) {
        let mut d = BytesMut::with_capacity(4 + chunk.len());
        d.put_u32(7);
        d.extend_from_slice(chunk);
        srv_wr.send(Frame::data(d.freeze())).await.unwrap();
    }
    srv_wr
        .send(Frame::control(Bytes::from(
            serde_json::to_vec(&MachineMessage::Close { stream: 7, error: None, data: None })
                .unwrap(),
        )))
        .await
        .unwrap();

    let received_file_id;
    let mut credits = 0u32;
    loop {
        let msg: MachineMessage =
            serde_json::from_slice(&srv_rd.next().await.unwrap().unwrap().payload).unwrap();
        match msg {
            MachineMessage::Credit { stream: 7, bytes } => credits += bytes,
            MachineMessage::Close { stream: 7, error, data } => {
                assert!(error.is_none(), "unexpected close error: {error:?}");
                received_file_id = data.unwrap()["id"].as_str().map(str::to_owned);
                break;
            }
            _ => {}
        }
    }
    assert_eq!(credits as usize, payload.len());
    let fid = received_file_id.unwrap();

    // Stream it back via FileRead.
    srv_wr
        .send(Frame::control(Bytes::from(
            serde_json::to_vec(&MachineMessage::Open {
                stream: 8,
                kind: StreamKind::FileRead,
                args: json!({ "session": sid, "file": fid }),
            })
            .unwrap(),
        )))
        .await
        .unwrap();
    let mut downloaded = Vec::new();
    loop {
        let frame = srv_rd.next().await.unwrap().unwrap();
        if frame.kind == FrameKind::Data {
            assert_eq!(u32::from_be_bytes(frame.payload[..4].try_into().unwrap()), 8);
            downloaded.extend_from_slice(&frame.payload[4..]);
        } else if frame.kind == FrameKind::Control {
            let msg: MachineMessage = serde_json::from_slice(&frame.payload).unwrap();
            if matches!(msg, MachineMessage::Close { stream: 8, error: None, .. }) {
                break;
            }
        }
    }
    assert_eq!(downloaded, payload);

    // 4. Reverse `agent` IPC call from a coding tool on `run/node-<32hex>.sock` -> node -> server -> reply.
    let agent_state = state.clone();
    let agent_sock = node_sock.clone();
    let agent_sid = sid.clone();
    let agent_client = tokio::spawn(async move {
        let mut s = ipc::connect(&agent_state, &agent_sock).await.unwrap().unwrap();
        let req = json!({ "session": agent_sid, "tool": "list_machines", "arguments": {} });
        let mut line = serde_json::to_vec(&req).unwrap();
        line.push(b'\n');
        s.write_all(&line).await.unwrap();
        s.flush().await.unwrap();
        let mut br = BufReader::new(s);
        let mut resp = String::new();
        br.read_line(&mut resp).await.unwrap();
        serde_json::from_str::<Value>(&resp).unwrap()
    });

    // Server receives reverse Call { op: "agent" } and replies.
    let call_frame = tokio::time::timeout(Duration::from_secs(3), srv_rd.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let call_msg: MachineMessage = serde_json::from_slice(&call_frame.payload).unwrap();
    let call_id = match call_msg {
        MachineMessage::Call { id, op, args } => {
            assert_eq!(op, "agent");
            assert_eq!(args["tool"], "list_machines");
            id
        }
        other => panic!("expected reverse agent call, got {other:?}"),
    };
    srv_wr
        .send(Frame::control(Bytes::from(
            serde_json::to_vec(&MachineMessage::Result {
                id: call_id,
                ok: true,
                data: Some(json!({ "machines": ["alpha"] })),
                error: None,
            })
            .unwrap(),
        )))
        .await
        .unwrap();

    let agent_reply = agent_client.await.unwrap();
    assert_eq!(agent_reply["ok"], true);
    assert_eq!(agent_reply["data"]["machines"][0], "alpha");

    // Closing server stream shuts down `serve_node_io` cleanly.
    drop(srv_wr);
    drop(srv_rd);
    tokio::time::timeout(Duration::from_secs(3), node_task)
        .await
        .unwrap()
        .unwrap();
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn linux_native_x11rb_xvfb_clipboard_image_and_osc52_round_trip() {
    use outpost_machine::clipboard::TerminalClipboard;
    use outpost_machine::inline_images::TerminalImage;
    use outpost_machine::state::which;
    use outpost_protocol::files::ImageMediaType;
    use std::sync::{Arc, Mutex};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{
        AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, WindowClass,
    };
    use x11rb::protocol::Event;
    use x11rb::rust_connection::{DefaultStream, RustConnection};

    if which("Xvfb", None).is_none() {
        eprintln!("skipping Linux Xvfb clipboard test: Xvfb not installed");
        return;
    }
    if std::path::Path::new("/tmp/.X11-unix").exists()
        && unsafe { libc::access(c"/tmp/.X11-unix".as_ptr(), libc::W_OK) } != 0
    {
        eprintln!("skipping Linux Xvfb clipboard test: /tmp/.X11-unix is read-only (WSLg)");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let state = StateDir::from_path(tmp.path().join(".outpost"));
    state.ensure_private().unwrap();

    let osc52_received: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let osc52_cb = osc52_received.clone();
    let cb = TerminalClipboard::open(
        &state,
        None,
        Some(Arc::new(move |bytes| {
            osc52_cb.lock().unwrap().push(bytes);
        })),
    )
    .await
    .expect("native Linux Xvfb + x11rb clipboard should start");

    let x11 = cb.x11_env().expect("Linux clipboard exposes X11DisplayEnv").clone();
    assert!(x11.display.starts_with(':'));
    assert!(std::path::Path::new(&x11.authority).is_file());

    // Build a valid 2x2 red PNG in memory.
    let img_buf = image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]));
    let mut png_bytes = Vec::new();
    img_buf
        .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .unwrap();
    let expected_png = png_bytes.clone();

    let display_for_reader = x11.display.clone();
    let auth_path_for_reader = x11.authority.clone();
    let read_result: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let read_result_clone = read_result.clone();
    let reader_handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
    let reader_handle_clone = reader_handle.clone();

    // Offer image; `send_key` triggers a separate pure-Rust X11 client to read `image/png`
    // from CLIPBOARD on the private Xvfb display!
    let delivered = cb
        .paste(
            &TerminalImage { mime: ImageMediaType::Png, bytes: png_bytes },
            Box::new(move || {
                let jh = std::thread::spawn(move || {
                    // Extract the 16-byte cookie from the binary `.Xauthority` file (last 16 bytes).
                    let auth_raw = std::fs::read(&auth_path_for_reader).unwrap();
                    let cookie = auth_raw[auth_raw.len() - 16..].to_vec();
                    let parsed =
                        x11rb::reexports::x11rb_protocol::parse_display::parse_display(Some(
                            &display_for_reader,
                        ))
                        .unwrap();
                    let (stream, _) = parsed
                        .connect_instruction()
                        .find_map(|a| DefaultStream::connect(&a).ok())
                        .unwrap();
                    let conn = RustConnection::connect_to_stream_with_auth_info(
                        stream,
                        parsed.screen as usize,
                        b"MIT-MAGIC-COOKIE-1".to_vec(),
                        cookie,
                    )
                    .unwrap();
                    let screen = &conn.setup().roots[parsed.screen as usize];
                    let win = conn.generate_id().unwrap();
                    conn.create_window(
                        x11rb::COPY_DEPTH_FROM_PARENT,
                        win,
                        screen.root,
                        0,
                        0,
                        1,
                        1,
                        0,
                        WindowClass::INPUT_OUTPUT,
                        0,
                        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
                    )
                    .unwrap();
                    let clipboard = conn.intern_atom(false, b"CLIPBOARD").unwrap().reply().unwrap().atom;
                    let png_atom = conn.intern_atom(false, b"image/png").unwrap().reply().unwrap().atom;
                    let prop = conn.intern_atom(false, b"OUTPOST_TEST_OUT").unwrap().reply().unwrap().atom;
                    conn.convert_selection(win, clipboard, png_atom, prop, x11rb::CURRENT_TIME)
                        .unwrap();
                    conn.flush().unwrap();

                    loop {
                        let ev = conn.wait_for_event().unwrap();
                        if let Event::SelectionNotify(sn) = ev {
                            assert_ne!(sn.property, x11rb::NONE, "selection request declined");
                            let reply = conn
                                .get_property(true, win, sn.property, AtomEnum::ANY, 0, 1024 * 1024)
                                .unwrap()
                                .reply()
                                .unwrap();
                            *read_result_clone.lock().unwrap() = Some(reply.value);
                            break;
                        }
                    }

                    // Now claim CLIPBOARD ourselves with UTF-8 text to test XFixes -> OSC 52!
                    let utf8 = conn.intern_atom(false, b"UTF8_STRING").unwrap().reply().unwrap().atom;
                    conn.set_selection_owner(win, clipboard, x11rb::CURRENT_TIME).unwrap();
                    conn.flush().unwrap();
                    let deadline = std::time::Instant::now() + Duration::from_secs(3);
                    while std::time::Instant::now() < deadline {
                        if let Ok(Some(Event::SelectionRequest(req))) = conn.poll_for_event()
                            && req.target == utf8
                        {
                            conn.change_property(
                                PropMode::REPLACE,
                                req.requestor,
                                req.property,
                                utf8,
                                8,
                                b"hello-from-x11".len() as u32,
                                b"hello-from-x11",
                            )
                            .unwrap();
                            let notify = x11rb::protocol::xproto::SelectionNotifyEvent {
                                response_type: x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT,
                                sequence: 0,
                                time: req.time,
                                requestor: req.requestor,
                                selection: req.selection,
                                target: req.target,
                                property: req.property,
                            };
                            conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify)
                                .unwrap();
                            conn.flush().unwrap();
                            let _ = conn.get_input_focus().map(|c| c.reply());
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                });
                *reader_handle_clone.lock().unwrap() = Some(jh);
                Ok(())
            }),
        )
        .await
        .unwrap();

    assert!(delivered, "clipboard must confirm delivery once X11 client reads PNG pixels");

    // Wait for the X11 reader client thread to finish `get_property` and its XFixes text copy.
    let jh = reader_handle.lock().unwrap().take();
    if let Some(jh) = jh {
        tokio::task::spawn_blocking(move || jh.join().unwrap())
            .await
            .unwrap();
    }
    assert_eq!(
        read_result.lock().unwrap().as_deref(),
        Some(expected_png.as_slice()),
        "PNG bytes read from private Xvfb must match byte-for-byte"
    );

    // Wait briefly for XFixes watcher to deliver OSC 52.
    let mut got_osc52 = false;
    for _ in 0..40 {
        let copies = osc52_received.lock().unwrap().clone();
        if copies.iter().any(|c| {
            String::from_utf8_lossy(c)
                .contains(&format!("\x1b]52;c;{}\x07", STANDARD.encode("hello-from-x11")))
        }) {
            got_osc52 = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        got_osc52,
        "XFixes watcher must forward copied UTF-8 text as OSC 52 (got: {:?})",
        osc52_received
            .lock()
            .unwrap()
            .iter()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .collect::<Vec<_>>()
    );

    cb.close();
}

#[cfg(windows)]
#[tokio::test]
async fn windows_native_win32_clipboard_image_round_trip() {
    use outpost_machine::clipboard::TerminalClipboard;
    use outpost_machine::inline_images::TerminalImage;
    use outpost_protocol::files::ImageMediaType;
    use std::sync::{Arc, Mutex};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};

    if std::env::var("OUTPOST_TEST_SYSTEM_CLIPBOARD").ok().as_deref() != Some("1") {
        eprintln!("skipping Windows system clipboard test (set OUTPOST_TEST_SYSTEM_CLIPBOARD=1)");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let state = StateDir::from_path(tmp.path().join(".outpost"));
    state.ensure_private().unwrap();

    let cb = TerminalClipboard::open(&state, None, None)
        .await
        .expect("native Windows clipboard should open");

    let img_buf = image::RgbaImage::from_pixel(3, 3, image::Rgba([0, 128, 255, 255]));
    let mut png_bytes = Vec::new();
    img_buf
        .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .unwrap();
    let expected_png = png_bytes.clone();

    let read_png: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let read_png_c = read_png.clone();
    let reader_handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
    let reader_handle_c = reader_handle.clone();

    let delivered = cb
        .paste(
            &TerminalImage { mime: ImageMediaType::Png, bytes: png_bytes },
            Box::new(move || {
                // Spawn a separate thread to open the clipboard and request registered "PNG",
                // triggering WM_RENDERFORMAT on the clipboard owner's message pump.
                let jh = std::thread::spawn(move || {
                    let png_name: Vec<u16> = "PNG\0".encode_utf16().collect();
                    let fmt = unsafe { RegisterClipboardFormatW(png_name.as_ptr()) };
                    assert_ne!(fmt, 0);
                    for _ in 0..100 {
                        if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                            let hmem = unsafe { GetClipboardData(fmt) };
                            if !hmem.is_null() {
                                let size = unsafe { GlobalSize(hmem) };
                                let ptr = unsafe { GlobalLock(hmem) };
                                if !ptr.is_null() && size > 0 {
                                    let slice = unsafe {
                                        std::slice::from_raw_parts(ptr.cast::<u8>(), size)
                                    };
                                    *read_png_c.lock().unwrap() = Some(slice.to_vec());
                                    unsafe { GlobalUnlock(hmem) };
                                }
                            }
                            unsafe { CloseClipboard() };
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                });
                *reader_handle_c.lock().unwrap() = Some(jh);
                Ok(())
            }),
        )
        .await
        .unwrap();

    assert!(delivered, "Windows clipboard must confirm delivery on WM_RENDERFORMAT");
    let jh = reader_handle.lock().unwrap().take();
    if let Some(jh) = jh {
        tokio::task::spawn_blocking(move || jh.join().unwrap())
            .await
            .unwrap();
    }
    assert_eq!(
        read_png.lock().unwrap().as_deref(),
        Some(expected_png.as_slice()),
        "PNG bytes read from Win32 clipboard must match byte-for-byte"
    );
    cb.close();
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_native_appkit_clipboard_image_round_trip() {
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::NSString;
    use outpost_machine::clipboard::TerminalClipboard;
    use outpost_machine::inline_images::TerminalImage;
    use outpost_protocol::files::ImageMediaType;
    use std::sync::{Arc, Mutex};

    if std::env::var("OUTPOST_TEST_SYSTEM_CLIPBOARD").ok().as_deref() != Some("1") {
        eprintln!("skipping macOS system clipboard test (set OUTPOST_TEST_SYSTEM_CLIPBOARD=1)");
        return;
    }

    let tmp = tempfile::tempdir().unwrap();
    let state = StateDir::from_path(tmp.path().join(".outpost"));
    state.ensure_private().unwrap();

    let cb = TerminalClipboard::open(&state, None, None)
        .await
        .expect("native macOS clipboard should open");

    let img_buf = image::RgbaImage::from_pixel(3, 3, image::Rgba([32, 200, 96, 255]));
    let mut png_bytes = Vec::new();
    img_buf
        .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
        .unwrap();
    let expected_png = png_bytes.clone();

    let read_png: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let read_png_c = read_png.clone();
    let reader_handle: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
    let reader_handle_c = reader_handle.clone();

    let delivered = cb
        .paste(
            &TerminalImage { mime: ImageMediaType::Png, bytes: png_bytes },
            Box::new(move || {
                let jh = std::thread::spawn(move || {
                    let board = NSPasteboard::generalPasteboard();
                    let png_type = NSString::from_str("public.png");
                    if let Some(data) = board.dataForType(&png_type) {
                        *read_png_c.lock().unwrap() = Some(data.to_vec());
                    }
                });
                *reader_handle_c.lock().unwrap() = Some(jh);
                Ok(())
            }),
        )
        .await
        .unwrap();

    assert!(delivered, "macOS clipboard must confirm delivery via NSPasteboardItemDataProvider");
    let jh = reader_handle.lock().unwrap().take();
    if let Some(jh) = jh {
        tokio::task::spawn_blocking(move || jh.join().unwrap())
            .await
            .unwrap();
    }
    assert_eq!(
        read_png.lock().unwrap().as_deref(),
        Some(expected_png.as_slice()),
        "PNG bytes read from macOS pasteboard must match byte-for-byte"
    );
    cb.close();
}
