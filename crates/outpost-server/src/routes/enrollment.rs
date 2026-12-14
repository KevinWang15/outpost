//! Outbound machine enrollment (`/api/targets/:targetId/enrollment`, `/api/machine/{enroll,revoke,connect}`)
//! backed by `outpost.sqlite:machine_enrollments` and Axum WebSocket stream bridging.

use crate::app::{respond, AppState, ClientIp, PendingEnrollment};
use crate::auth::Owner;
use crate::db::{random_token_b64url, sha256_hex, StoredEnrollment};
use crate::error::{ServerError, ServerResult};
use crate::machines::machine_socket;
use crate::signed::now_ms;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use outpost_protocol::machine::OutboundEnrollmentReply;
use outpost_protocol::target::{OutboundEnrollmentInput, Target};
use outpost_protocol::validate::{is_base64url_43, is_uuid_lower};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MAX_PENDING_ENROLLMENTS: usize = 256;

pub(super) fn machine_routes() -> Router<AppState> {
    Router::new()
        .route("/api/machine/enroll", post(redeem_enrollment))
        .route("/api/machine/revoke", post(revoke_enrollment))
        .route("/api/machine/connect", get(connect_outbound_ws))
}

pub(super) fn routes() -> super::Routes {
    vec![(
        "/api/targets/{target_id}/enrollment",
        get(get_enrollment_status).post(issue_enrollment_code),
    )]
}

fn require_outbound(target: &Target) -> ServerResult<()> {
    if !matches!(target, Target::Outbound { .. }) {
        return Err(ServerError::bad_request(
            "Choose Run setup on the machine to enroll an outbound machine.",
        ));
    }
    Ok(())
}

async fn verify_machine_bearer(
    state: &AppState,
    headers: &HeaderMap,
) -> ServerResult<StoredEnrollment> {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if let Some(rest) = auth.strip_prefix("Bearer ")
        && let Some((tid, secret)) = rest.split_once('.')
        && is_uuid_lower(tid)
        && is_base64url_43(secret)
        && let Some(saved) = state.deployment.db.get_enrollment(tid.to_owned()).await?
        && saved.secret_hash == sha256_hex(secret.as_bytes())
        && state.deployment.account(&saved.user_id).is_some()
    {
        return Ok(saved);
    }
    Err(ServerError::unauthorized(
        "Invalid machine credential. Enroll the machine again.",
    ))
}

pub async fn forget_enrollment(state: &AppState, target_id: &str) -> ServerResult<()> {
    if !is_uuid_lower(target_id) {
        return Ok(());
    }
    state
        .deployment
        .db
        .delete_enrollment(target_id.to_owned())
        .await?;
    state
        .pending_enrollments
        .lock()
        .retain(|_, item| item.target_id != target_id);
    Ok(())
}

fn enrollment_receipt(state: &AppState, saved: &StoredEnrollment) -> OutboundEnrollmentReply {
    OutboundEnrollmentReply {
        target_id: saved.target_id.clone(),
        socket: machine_socket(&state.deployment.secret, &saved.user_id, &saved.target_id),
    }
}

async fn get_enrollment_status(
    State(state): State<AppState>,
    owner: Owner,
    Path(target_id): Path<String>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        let ctx = state.resolve(&owner, &target_id).await?;
        require_outbound(&ctx.target)?;
        let saved = state.deployment.db.get_enrollment(target_id).await?;
        let enrolled = saved.as_ref().is_some_and(|s| s.user_id == ctx.owner.user_id);
        Ok(Json(json!({
            "enrolled": enrolled,
            "connected": ctx.machine.is_connected(),
        })))
    }
    .await;
    respond(&state, res)
}

async fn issue_enrollment_code(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    owner: Owner,
    headers: HeaderMap,
    Path(target_id): Path<String>,
) -> Response {
    let res: ServerResult<Json<Value>> = async {
        state.enroll_limits.consume(&format!("issue:{ip}"), 60)?;
        let target = state
            .deployment
            .db
            .get_target(owner.user_id.clone(), target_id.clone())
            .await?;
        require_outbound(&target)?;

        // Installers connect to this deployment. An outbound tunnel has no
        // direct browser Host from which to infer a local listener address.
        let origin = match state.deployment.machine_origin() {
            Some(origin) => origin,
            None if state.deployment.hosted().is_some() || headers.contains_key(header::HOST) => {
                state.deployment.origin_for_request(&headers)
            }
            None => return Err(ServerError::bad_request(
                "Set OUTPOST_MACHINE_ORIGIN on the Outpost server or get the install command directly from that server.",
            )),
        };
        let now = now_ms();
        let code = random_token_b64url();
        let expires = now + 5 * 60_000;
        {
            let mut pending = state.pending_enrollments.lock();
            pending.retain(|_, item| {
                item.expires_ms > now
                    && !(item.owner.user_id == owner.user_id && item.target_id == target_id)
            });
            if pending.len() >= MAX_PENDING_ENROLLMENTS
                && let Some(first_key) = pending.keys().next().cloned()
            {
                pending.remove(&first_key);
            }
            pending.insert(
                sha256_hex(code.as_bytes()),
                PendingEnrollment { owner, target_id, expires_ms: expires },
            );
        }
        let expires_at = jiff::Timestamp::from_millisecond(expires)
            .map(|t| t.to_string())
            .unwrap_or_default();
        Ok(Json(json!({
            "code": code,
            "expiresAt": expires_at,
            "origin": origin,
        })))
    }
    .await;
    respond(&state, res)
}

async fn redeem_enrollment(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    Json(body): Json<OutboundEnrollmentInput>,
) -> Response {
    let res: ServerResult<Json<OutboundEnrollmentReply>> = async {
        state.enroll_limits.consume(&format!("enroll:{ip}"), 30)?;
        body.validate()?;

        let key = sha256_hex(body.code.as_bytes());
        let hash = sha256_hex(body.secret.as_bytes());

        let peeked = {
            let pending = state.pending_enrollments.lock();
            pending
                .get(&key)
                .filter(|item| item.target_id == body.target_id && item.expires_ms > now_ms())
                .map(|item| item.owner.clone())
        };
        if let Some(ref owner) = peeked
            && state.deployment.active_web_owner(owner)
        {
            let target = state
                .deployment
                .db
                .get_target(owner.user_id.clone(), body.target_id.clone())
                .await?;
            require_outbound(&target)?;
        }

        // Decide the claim after DB lookup (handles idempotent retries cleanly).
        if let Some(saved) = state
            .deployment
            .db
            .get_enrollment(body.target_id.clone())
            .await?
        {
            if saved.secret_hash == hash && state.deployment.account(&saved.user_id).is_some() {
                let mut pending = state.pending_enrollments.lock();
                if pending
                    .get(&key)
                    .is_some_and(|i| i.target_id == body.target_id && i.owner.user_id == saved.user_id)
                {
                    pending.remove(&key);
                }
                return Ok(Json(enrollment_receipt(&state, &saved)));
            }
            state.pending_enrollments.lock().remove(&key);
            return Err(ServerError::conflict(
                "This machine already has an enrollment. Release it before enrolling another host.",
            ));
        }

        let claimed = {
            let mut pending = state.pending_enrollments.lock();
            let valid = pending.get(&key).is_some_and(|i| {
                i.target_id == body.target_id
                    && i.expires_ms > now_ms()
                    && state.deployment.active_web_owner(&i.owner)
            });
            if valid { pending.remove(&key) } else { None }
        };
        let Some(item) = claimed else {
            return Err(ServerError::unauthorized(
                "The enrollment code is invalid or expired.",
            ));
        };

        let record = StoredEnrollment {
            target_id: body.target_id,
            user_id: item.owner.user_id,
            secret_hash: hash,
        };
        state.deployment.db.set_enrollment(record.clone()).await?;
        Ok(Json(enrollment_receipt(&state, &record)))
    }
    .await;
    respond(&state, res)
}

async fn revoke_enrollment(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> Response {
    let res: ServerResult<StatusCode> = async {
        state.enroll_limits.consume(&format!("revoke:{ip}"), 30)?;
        let saved = verify_machine_bearer(&state, &headers).await?;
        forget_enrollment(&state, &saved.target_id).await?;
        let owner = Owner::background(saved.user_id);
        state.broker.close_target(&owner, &saved.target_id, None);
        state.machines.forget(&owner, &saved.target_id);
        Ok(StatusCode::NO_CONTENT)
    }
    .await;
    respond(&state, res)
}

async fn connect_outbound_ws(
    State(state): State<AppState>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let saved = match verify_machine_bearer(&state, &headers).await {
        Ok(s) => s,
        Err(e) => return e.into_response_for_mode(state.deployment.mode()),
    };
    ws.max_message_size(32 * 1024 * 1024)
        .max_frame_size(16 * 1024 * 1024)
        .on_upgrade(move |socket| handle_outbound_socket(state, saved, socket))
}

async fn handle_outbound_socket(
    state: AppState,
    saved: StoredEnrollment,
    mut socket: WebSocket,
) {
    let owner = Owner::background(saved.user_id.clone());
    let Ok(ctx) = state.resolve(&owner, &saved.target_id).await else {
        let _ = socket
            .send(Message::Close(Some(CloseFrame {
                code: 1008,
                reason: "Machine registration failed".into(),
            })))
            .await;
        return;
    };
    let current = state
        .deployment
        .db
        .get_enrollment(saved.target_id.clone())
        .await
        .ok()
        .flatten();
    if !matches!(ctx.target, Target::Outbound { .. })
        || current.as_ref().map(|c| c.secret_hash.as_str()) != Some(saved.secret_hash.as_str())
        || state.deployment.account(&saved.user_id).is_none()
    {
        let _ = socket.close().await;
        return;
    }

    let first_msg = json!({ "socket": ctx.machine.socket }).to_string();
    if socket.send(Message::Text(first_msg.into())).await.is_err() {
        return;
    }

    // Bridge WebSocket binary frames <-> `tokio::io::duplex` for `MachineConnection::register_stream`.
    let (machine_io, bridge_io) = tokio::io::duplex(512 * 1024);
    let st_ready = state.clone();
    let owner_ready = owner.clone();
    let tid_ready = saved.target_id.clone();
    let ctx_ready = ctx.clone();
    let on_ready: Box<dyn FnOnce() + Send> = Box::new(move || {
        if ctx_ready.target.environment().is_none()
            && !st_ready.installations.has_running(&owner_ready, &tid_ready)
        {
            tokio::spawn(async move {
                if let Err(e) = st_ready.installations.start(ctx_ready, None).await {
                    tracing::error!(error = %e, "Initial outbound machine setup failed");
                }
            });
        }
    });
    ctx.machine.register_stream(machine_io, Some(on_ready));

    let (mut ws_tx, mut ws_rx) = socket.split();
    let (mut bridge_rd, mut bridge_wr) = tokio::io::split(bridge_io);
    let (ping_tx, mut ping_rx) = tokio::sync::mpsc::channel::<Message>(16);

    let tx_task = tokio::spawn(async move {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            tokio::select! {
                biased;
                Some(ctrl) = ping_rx.recv() => {
                    if ws_tx.send(ctrl).await.is_err() {
                        break;
                    }
                }
                read = bridge_rd.read(&mut buf) => {
                    match read {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if ws_tx.send(Message::Binary(Bytes::copy_from_slice(&buf[..n]))).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            }
        }
        let _ = ws_tx.close().await;
    });

    let mut alive = true;
    let mut heartbeat = tokio::time::interval(Duration::from_secs(15));
    heartbeat.tick().await;

    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if !alive || state.deployment.account(&saved.user_id).is_none() {
                    break;
                }
                alive = false;
                if ping_tx.try_send(Message::Ping(Bytes::new())).is_err() {
                    break;
                }
            }
            msg = ws_rx.next() => {
                match msg {
                    Some(Ok(Message::Binary(data))) => {
                        alive = true;
                        if bridge_wr.write_all(&data).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) => {
                        alive = true;
                    }
                    Some(Ok(Message::Ping(p))) => {
                        alive = true;
                        let _ = ping_tx.try_send(Message::Pong(p));
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                    Some(Ok(_)) => break,
                }
            }
        }
    }

    drop(bridge_wr);
    tx_task.abort();
}
