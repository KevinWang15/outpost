//! Outbound enrollment (`enroll outbound URL TARGET_ID`) and persistent WSS daemon (`connect`).

use crate::boot_start::{install_boot_start, BootStartKind};
use crate::db::{InstallationMode, InstallationRecord};
use crate::error::{MachineError, MachineResult};
use crate::installation::{
    read_installation, reserve_outbound, spawn_installation_watcher, valid_node_socket,
    write_ownership,
};
use crate::state::{shell_join, StateDir};
use crate::wsl_keepalive::WslKeepalive;
use futures_util::{SinkExt, StreamExt};
use outpost_protocol::machine::OutboundEnrollmentReply;
use outpost_protocol::target::OutboundEnrollmentInput;
use outpost_protocol::validate::server_origin;
use std::io::{BufRead, IsTerminal, Write};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;

fn read_enrollment_code() -> MachineResult<String> {
    if std::io::stdin().is_terminal() {
        let _ = write!(std::io::stderr(), "Outpost enrollment code: ");
        let _ = std::io::stderr().flush();
    }
    let stdin = std::io::stdin();
    let mut line = String::new();
    let n = stdin.lock().read_line(&mut line)?;
    if n == 0 {
        return Err(MachineError::bad_request("Expected installation input."));
    }
    Ok(line.trim().to_owned())
}

async fn confirm_enrollment(
    state: &StateDir,
    origin: &str,
    target_id: &str,
    credential: &str,
    code: &str,
) -> MachineResult<()> {
    let secret = credential
        .strip_prefix(&format!("{target_id}."))
        .ok_or_else(|| MachineError::internal("Invalid outbound credential."))?;
    let input = OutboundEnrollmentInput {
        target_id: target_id.to_owned(),
        code: code.to_owned(),
        secret: secret.to_owned(),
    };
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| MachineError::internal(e.to_string()))?;
    let res = client
        .post(format!("{origin}/api/machine/enroll"))
        .header("x-outpost-request", "1")
        .json(&input)
        .send()
        .await
        .map_err(|_| {
            MachineError::bad_gateway(
                "Could not confirm enrollment. Retry the same enrollment command.",
            )
        })?;
    let status = res.status().as_u16();
    if status == 401 {
        return Err(MachineError::new(
            401,
            "Enrollment was not authorized. Request a new code for this machine.",
        ));
    }
    if status == 409 {
        return Err(MachineError::conflict(
            "This entry already has an enrollment. Release its owner before retrying.",
        ));
    }
    if !(200..300).contains(&status) {
        return Err(MachineError::bad_gateway(format!(
            "Could not confirm enrollment (HTTP {status}). Retry the enrollment command."
        )));
    }
    let reply: OutboundEnrollmentReply = res.json().await.map_err(|_| {
        MachineError::bad_gateway(
            "Could not read the enrollment confirmation. Retry the same enrollment command.",
        )
    })?;
    if reply.target_id != target_id || !valid_node_socket(&reply.socket) {
        return Err(MachineError::bad_gateway("Invalid enrollment reply."));
    }
    write_ownership(
        state,
        InstallationMode::Outbound,
        Some(reply.socket),
        Some(origin.to_owned()),
        Some(target_id.to_owned()),
        Some(credential.to_owned()),
    )?;
    Ok(())
}

pub async fn enroll_outbound(
    state: &StateDir,
    address: &str,
    target_id: &str,
    install: bool,
) -> MachineResult<()> {
    let origin = server_origin(address).map_err(MachineError::bad_request)?;
    let code = read_enrollment_code()?;
    let _guard = state.lock("ownership", Duration::from_secs(15)).await?;
    let reservation = reserve_outbound(state, &origin, target_id, install).await?;
    if let Some(pending) = reservation {
        let cred = pending.credential.as_deref().unwrap_or_default();
        confirm_enrollment(state, &origin, target_id, cred, &code).await?;
    }
    let boot = if install { Some(install_boot_start(state)?) } else { None };
    println!("Outbound machine enrolled.");
    match boot {
        Some(Some(BootStartKind::Systemd)) => {
            println!("It connects now and at boot, as the systemd user service outpost-machine.");
        }
        Some(Some(BootStartKind::WindowsLogon)) => {
            println!("It connects now and each time this Windows user signs in, using the Outpost Machine startup script.");
        }
        Some(Some(BootStartKind::Cron)) => {
            println!("It connects now, and at boot from this account's crontab.");
        }
        Some(None) => {
            let user = std::env::var("USER").unwrap_or_else(|_| "$USER".into());
            println!(
                "It connects now, until the machine restarts: this account cannot start it at boot. To fix that, an administrator can run `loginctl enable-linger {user}` (then run this setup again), or connect the machine over SSH."
            );
        }
        None => {}
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnectOutcome {
    Stable,
    Retry,
    Revoked,
}

async fn connect_once(
    enrollment: &InstallationRecord,
    stop: &mut tokio::sync::watch::Receiver<bool>,
) -> ConnectOutcome {
    let (Some(origin), Some(cred), Some(expected_socket)) = (
        enrollment.server_origin.as_deref(),
        enrollment.credential.as_deref(),
        enrollment.socket.as_deref(),
    ) else {
        return ConnectOutcome::Revoked;
    };

    let Ok(mut url) = url::Url::parse(origin) else {
        return ConnectOutcome::Retry;
    };
    let ws_scheme = if url.scheme() == "https" { "wss" } else { "ws" };
    let _ = url.set_scheme(ws_scheme);
    url.set_path("/api/machine/connect");

    let Ok(mut req) = url.as_str().into_client_request() else {
        return ConnectOutcome::Retry;
    };
    if let Ok(val) = HeaderValue::from_str(&format!("Bearer {cred}")) {
        req.headers_mut().insert("Authorization", val);
    }

    let mut cfg = WebSocketConfig::default();
    cfg.max_message_size = Some(32 * 1024 * 1024);
    cfg.max_frame_size = Some(16 * 1024 * 1024);

    let connect_fut = tokio_tungstenite::connect_async_with_config(req, Some(cfg), true);
    let connected = tokio::select! {
        res = tokio::time::timeout(Duration::from_secs(10), connect_fut) => res,
        _ = stop.changed() => return ConnectOutcome::Retry,
    };

    let (ws, _) = match connected {
        Ok(Ok(pair)) => pair,
        Ok(Err(tokio_tungstenite::tungstenite::Error::Http(resp)))
            if resp.status().as_u16() == 401 =>
        {
            return ConnectOutcome::Revoked;
        }
        _ => return ConnectOutcome::Retry,
    };

    let started = Instant::now();
    let (mut ws_tx, mut ws_rx) = ws.split();

    // First message must be JSON text naming this node's expected socket.
    let first = tokio::select! {
        msg = tokio::time::timeout(Duration::from_secs(10), ws_rx.next()) => msg,
        _ = stop.changed() => return ConnectOutcome::Retry,
    };
    let socket_ok = match first {
        Ok(Some(Ok(Message::Text(txt)))) if txt.len() <= 256 => serde_json::from_str::<serde_json::Value>(&txt)
            .ok()
            .and_then(|v| v.get("socket")?.as_str().map(str::to_owned))
            .is_some_and(|s| valid_node_socket(&s) && s == expected_socket),
        _ => false,
    };
    if !socket_ok {
        let _ = ws_tx.close().await;
        return ConnectOutcome::Retry;
    }

    // Spawn `outpost-terminal node --socket <socket>` (via login shell on Unix so login PATH is loaded).
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("outpost-terminal"));
    let mut cmd = if cfg!(windows) {
        let mut c = Command::new(&exe);
        c.args(["node", "--socket", expected_socket]);
        c
    } else {
        let exec_line = format!(
            "exec {}",
            shell_join(&[
                exe.to_string_lossy().as_ref(),
                "node",
                "--socket",
                expected_socket,
            ])
        );
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        let mut c = Command::new("sh");
        c.args([
            "-c",
            &format!(
                "exec {} -lc {}",
                crate::state::shell_quote(&shell),
                crate::state::shell_quote(&exec_line)
            ),
        ]);
        c
    };
    cmd.stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let Ok(mut child) = cmd.spawn() else {
        return ConnectOutcome::Retry;
    };
    let Some(mut child_stdin) = child.stdin.take() else {
        let _ = child.kill().await;
        return ConnectOutcome::Retry;
    };
    let Some(mut child_stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return ConnectOutcome::Retry;
    };

    let (pong_tx, mut pong_rx) = tokio::sync::mpsc::channel::<Message>(16);

    // Task: child stdout -> WebSocket binary frames (64 KiB chunks).
    let tx_task = tokio::spawn(async move {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            tokio::select! {
                biased;
                Some(ctrl) = pong_rx.recv() => {
                    if ws_tx.send(ctrl).await.is_err() {
                        break;
                    }
                }
                read = child_stdout.read(&mut buf) => {
                    match read {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if ws_tx.send(Message::Binary(bytes::Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            }
        }
        let _ = ws_tx.close().await;
    });

    // Loop: WebSocket binary frames -> child stdin, with 45s contact watchdog.
    let mut last_contact = Instant::now();
    let mut watchdog = tokio::time::interval(Duration::from_secs(15));
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            _ = watchdog.tick() => {
                if last_contact.elapsed() > Duration::from_secs(45) {
                    break;
                }
            }
            _ = child.wait() => break,
            msg = ws_rx.next() => {
                match msg {
                    Some(Ok(Message::Binary(data))) => {
                        last_contact = Instant::now();
                        if child_stdin.write_all(&data).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Ping(p))) => {
                        last_contact = Instant::now();
                        let _ = pong_tx.try_send(Message::Pong(p));
                    }
                    Some(Ok(Message::Pong(_))) => {
                        last_contact = Instant::now();
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => break,
                }
            }
        }
    }

    drop(child_stdin);
    tx_task.abort();
    let _ = child.kill().await;
    let _ = child.wait().await;

    if started.elapsed() > Duration::from_secs(30) {
        ConnectOutcome::Stable
    } else {
        ConnectOutcome::Retry
    }
}

/// Maintain the enrolled outbound WSS connection until unenrolled or signaled.
pub async fn run_outbound(state: &StateDir) -> MachineResult<()> {
    let initial = read_installation(state)?;
    let Some(initial) = initial.filter(|r| r.mode == InstallationMode::Outbound) else {
        return Err(MachineError::conflict("Enroll this machine first."));
    };
    let _lock = match state.lock("outbound", Duration::from_millis(300)).await {
        Ok(g) => g,
        Err(crate::state::LockError::Busy) => {
            if std::io::stdout().is_terminal() {
                println!("This account's outbound connection is already running.");
            }
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    let enrollment = read_installation(state)?;
    let Some(enrollment) = enrollment
        .filter(|r| r.mode == InstallationMode::Outbound && r.generation == initial.generation)
    else {
        return Err(MachineError::conflict("Installation changed."));
    };

    let mut wsl = WslKeepalive::start(state, "outbound");
    let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
    let inst_changed = spawn_installation_watcher(state.clone(), enrollment.generation.clone());

    tokio::spawn(async move {
        let ctrl_c = tokio::signal::ctrl_c();
        #[cfg(unix)]
        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
        tokio::select! {
            _ = inst_changed => {}
            _ = ctrl_c => {}
            _ = async {
                #[cfg(unix)]
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
                #[cfg(not(unix))]
                std::future::pending::<()>().await;
            } => {}
        }
        let _ = stop_tx.send(true);
    });

    let mut backoff_ms: u64 = 500;
    while !*stop_rx.borrow() {
        match connect_once(&enrollment, &mut stop_rx).await {
            ConnectOutcome::Revoked => {
                eprintln!(
                    "Outpost revoked this machine credential. Release the local enrollment to set it up again."
                );
                // Hold open so systemd/crontab does not repeatedly hammer a revoked credential.
                let _ = stop_rx.changed().await;
                break;
            }
            ConnectOutcome::Stable => {
                backoff_ms = 500;
            }
            ConnectOutcome::Retry => {}
        }
        if *stop_rx.borrow() {
            break;
        }
        let mut jitter_byte = [0u8; 1];
        let _ = getrandom::fill(&mut jitter_byte);
        let jitter = (backoff_ms * u64::from(jitter_byte[0])) / 1024;
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(backoff_ms + jitter)) => {}
            _ = stop_rx.changed() => break,
        }
        backoff_ms = (backoff_ms * 2).min(30_000);
    }

    wsl.stop();
    Ok(())
}
