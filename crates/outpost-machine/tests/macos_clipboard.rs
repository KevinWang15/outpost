//! A thread in the writer process can read delayed pasteboard data even when an
//! actual terminal client would hang. Run the reader in a separate PTY process.
fn main() {
    #[cfg(target_os = "macos")]
    objc2::rc::autoreleasepool(|_| macos::run());
}

#[cfg(target_os = "macos")]
mod macos {
    use base64::Engine;
    use base64::engine::general_purpose::STANDARD;
    use bytes::Bytes;
    use futures_util::{SinkExt, StreamExt};
    use image::{ImageFormat, RgbaImage};
    use objc2_app_kit::NSPasteboard;
    use objc2_foundation::NSString;
    use outpost_machine::clipboard::run_with_pasteboard;
    use outpost_machine::db::{MachineDb, StoredSession};
    use outpost_machine::ipc::{self, FrameCodec, IpcStream};
    use outpost_machine::launch::TerminalServeConfig;
    use outpost_machine::state::{StateDir, now_iso, restrict_umask};
    use outpost_machine::terminal::serve_terminal_with_config;
    use outpost_protocol::files::TERMINAL_FILE_CHUNK;
    use outpost_protocol::frame::{Frame, FrameKind};
    use outpost_protocol::harness::HarnessId;
    use outpost_protocol::session::{DeliveryMode, SessionConfig};
    use outpost_protocol::terminal::TERMINAL_PROTOCOL_VERSION;
    use serde_json::{Value, json};
    use std::io::{Cursor, Read};
    use std::time::{Duration, Instant};
    use tokio::time::{sleep, timeout};
    use tokio_util::codec::Framed;

    pub fn run() {
        if std::env::args().nth(1).as_deref() == Some("--reader") {
            return read_images(&std::env::args().nth(2).unwrap());
        }
        restrict_umask();
        let board = NSPasteboard::pasteboardWithUniqueName();
        let name = board.name().to_string();
        let rt = tokio::runtime::Runtime::new().unwrap();
        run_with_pasteboard(
            || board.clone(),
            || {
                rt.block_on(async {
                    timeout(Duration::from_secs(6), round_trip(name))
                        .await
                        .expect("the PTY reader stalled during or after image paste");
                })
            },
        );
        // SAFETY: release only the private pasteboard created for this process.
        unsafe {
            let _: () = objc2::msg_send![&*board, releaseGlobally];
        }
    }

    fn read_images(name: &str) {
        assert!(
            std::process::Command::new("/bin/stty")
                .args(["raw", "-echo"])
                .status()
                .unwrap()
                .success()
        );
        let board = NSPasteboard::pasteboardWithName(&NSString::from_str(name));
        std::fs::write("ready", []).unwrap();
        let mut stdin = std::io::stdin().lock();
        let mut key = [0];
        for format in ["public.png", "public.tiff"] {
            stdin.read_exact(&mut key).unwrap();
            assert_eq!(key, [0x16]); // Ctrl+V
            let data = board
                .dataForType(&NSString::from_str(format))
                .unwrap()
                .to_vec();
            let expected = std::fs::read(format).unwrap();
            if format == "public.png" {
                assert_eq!(data, expected);
            } else {
                assert_eq!(
                    image::load_from_memory_with_format(&data, ImageFormat::Tiff).unwrap(),
                    image::load_from_memory(&expected).unwrap()
                );
            }
            stdin.read_exact(&mut key).unwrap();
            assert_eq!(key, [b'x']);
            std::fs::write(format!("{format}.ok"), []).unwrap();
        }
    }

    async fn control(viewer: &mut Framed<IpcStream, FrameCodec>, msg: Value) -> Value {
        viewer
            .send(Frame::control(Bytes::from(msg.to_string())))
            .await
            .unwrap();
        loop {
            let frame = viewer.next().await.unwrap().unwrap();
            if frame.kind != FrameKind::Control {
                continue;
            }
            let reply: Value = serde_json::from_slice(&frame.payload).unwrap();
            if reply["type"] == "ready" && msg["type"] == "attach" {
                return reply;
            }
            if reply["type"] == "result" && reply["id"] == msg["id"] {
                assert_eq!(reply["ok"], true, "{reply}");
                return reply;
            }
        }
    }

    async fn round_trip(board: String) {
        let tmp = tempfile::tempdir_in("/tmp").unwrap(); // short Unix socket path
        let state = StateDir::from_path(tmp.path().join(".outpost"));
        state.ensure_private().unwrap();
        let cwd = tmp.path().to_str().unwrap().to_owned();
        let session = uuid::Uuid::new_v4().to_string();
        let socket = StateDir::terminal_socket_rel(&session);
        MachineDb::open(&state)
            .unwrap()
            .insert_session(
                &StoredSession {
                    id: session.clone(),
                    name: "clipboard".into(),
                    tool: HarnessId::Codex,
                    root_dir: cwd.clone(),
                    created_at: now_iso(),
                    last_connected_at: None,
                    storage: Default::default(),
                    delivery: DeliveryMode::Auto,
                    config: SessionConfig {
                        revision: 1,
                        launch: Default::default(),
                    },
                    conversation: None,
                    conversations: vec![],
                },
                None,
            )
            .unwrap();
        let config = TerminalServeConfig {
            session,
            socket: socket.clone(),
            cwd,
            revision: 1,
            conversation: String::new(),
            command: vec![
                std::env::current_exe().unwrap().to_str().unwrap().into(),
                "--reader".into(),
                board,
            ],
            env: Default::default(),
            cols: 80,
            rows: 24,
            scrollback: None,
            proxy: None,
        };
        let terminal = tokio::spawn(serve_terminal_with_config(state.clone(), config));
        while !tmp.path().join("ready").exists() || !state.path(&socket).exists() {
            assert!(
                !terminal.is_finished(),
                "terminal exited before reader was ready"
            );
            sleep(Duration::from_millis(5)).await;
        }
        let stream = ipc::connect(&state, &socket).await.unwrap().unwrap();
        let mut viewer = Framed::new(stream, FrameCodec::new());
        control(
            &mut viewer,
            json!({"type":"attach", "protocol":TERMINAL_PROTOCOL_VERSION,
                   "attachment":{"mode":"control", "cols":80, "rows":24}}),
        )
        .await;
        for format in ["public.png", "public.tiff"] {
            // Different multi-chunk images catch stale data across consecutive pastes.
            let mut pixels = RgbaImage::new(400, 310);
            getrandom::fill(pixels.as_mut()).unwrap();
            let mut png = Vec::new();
            pixels
                .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
                .unwrap();
            std::fs::write(tmp.path().join(format), &png).unwrap();
            let started = Instant::now();
            for (i, chunk) in png.chunks(TERMINAL_FILE_CHUNK).enumerate() {
                control(&mut viewer, json!({
                    "type":"image-write", "id":"write", "transfer":"image", "mime":"image/png",
                    "size":png.len(), "offset":i * TERMINAL_FILE_CHUNK, "chunk":STANDARD.encode(chunk),
                })).await;
            }
            let uploaded = started.elapsed();
            let result = control(
                &mut viewer,
                json!({
                    "type":"image-paste", "id":"paste", "transfer":"image", "mode":"attachment",
                }),
            )
            .await;
            assert_eq!(result["delivery"], "clipboard");
            viewer
                .send(Frame::input(Bytes::from_static(b"x")))
                .await
                .unwrap();
            while !tmp.path().join(format!("{format}.ok")).exists() {
                sleep(Duration::from_millis(2)).await;
            }
            eprintln!(
                "{format}: {} bytes uploaded in {uploaded:?}, paste and next key confirmed in {:?} total",
                png.len(),
                started.elapsed()
            );
        }
        terminal.await.unwrap().unwrap();
    }
}
