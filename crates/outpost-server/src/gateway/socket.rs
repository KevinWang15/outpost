//! The browser uses its normal WebSocket URLs and protocol. RFC 8441 carries
//! each socket in a separate HTTP/2 stream on the outbound connection.
use super::{Service, audit::SocketAudit, policy::single, proxy::Access};
use crate::{auth::Owner, routes::TERMINAL};
use anyhow::{Result, ensure};
use axum::{
    body::Body,
    extract::{
        MatchedPath, State, WebSocketUpgrade,
        ws::{CloseFrame, Message, WebSocket},
    },
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use futures_util::{FutureExt, SinkExt, StreamExt};
use hyper_util::rt::TokioIo;
use outpost_protocol::{
    chat::{ChatCloseReason, ChatServerMessage},
    terminal::{CloseReason, ServerMessage},
};
use std::{sync::Arc, time::Duration};
use tokio::time::{interval, timeout};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message as Peer, protocol::Role},
};

const STALL: Duration = Duration::from_secs(30);
type TunnelSocket = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

pub(super) async fn upgrade(
    State(s): State<Arc<Service>>,
    owner: Owner,
    path: MatchedPath,
    headers: HeaderMap,
    uri: Uri,
    mut ws: WebSocketUpgrade,
) -> Response {
    if single(&headers, "origin") != Some(s.web.deployment.origin_for_request(&headers).as_str()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let access = match s.access(owner, &headers, &uri, path.as_str().into()) {
        Ok(access) => access,
        Err(e) => return e,
    };
    let Ok(permit) = s.sockets.acquire(&access.event.owner.user_id) else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let terminal = path.as_str() == TERMINAL;
    if terminal {
        ws = ws.max_message_size(512 * 1024).max_frame_size(512 * 1024);
    }
    ws.on_upgrade(move |mut viewer| async move {
        let _permit = permit;
        let result = serve(&s, &access, &mut viewer).await;
        let close = if result.is_err() && s.audit.failed.is_cancelled() {
            let message = "Gateway recording unavailable. Contact your administrator.".to_owned();
            let error = if terminal {
                serde_json::to_string(&ServerMessage::Closed {
                    reason: CloseReason::Unavailable,
                    message,
                })
            } else {
                serde_json::to_string(&ChatServerMessage::Closed {
                    reason: ChatCloseReason::Error,
                    message,
                })
            };
            if let Ok(error) = error {
                let _ = timeout(STALL, viewer.send(Message::Text(error.into()))).await;
            }
            // Both clients stop automatic retries on a policy close.
            Some(CloseFrame { code: 1008, reason: "Gateway recording unavailable".into() })
        } else {
            None
        };
        let _ = timeout(STALL, viewer.send(Message::Close(close))).await;
    })
}

async fn connect(access: &Access) -> Result<TunnelSocket> {
    let request = access
        .request(Method::CONNECT)
        .extension(hyper::ext::Protocol::from_static("websocket"))
        .header("sec-websocket-version", "13")
        .body(Body::empty())?;
    let mut sender = access.link.sender.clone();
    sender.ready().await?;
    let response = sender.send_request(request).await?;
    ensure!(response.status() == StatusCode::OK, "socket unavailable");
    let stream = TokioIo::new(hyper::upgrade::on(response).await?);
    Ok(WebSocketStream::from_raw_socket(stream, Role::Client, None).await)
}

async fn serve(s: &Service, access: &Access, viewer: &mut WebSocket) -> Result<()> {
    let mut audit = SocketAudit::begin(&s.audit, &access.event).await?;
    let active = || {
        !s.shutdown.is_cancelled()
            && !s.audit.failed.is_cancelled()
            && !access.link.closed.is_cancelled()
            && s.web.deployment.active_web_owner(&access.event.owner)
    };
    let outcome = tokio::select! {
        biased;
        _ = s.expired(&access.link, &access.event.owner) => Err(("access ended", 403)),
        result = relay(access, viewer, &mut audit, active) => result,
    };
    let (reason, status) = match outcome {
        Ok(reason) => (reason, 200),
        Err(end) => end,
    };
    audit.finish(reason, status).await
}

type End = (&'static str, u16);
const LOST: End = ("server stream lost", 502);
const SLOW: End = ("stream stalled", 504);
const REVOKED: End = ("access ended", 403);
const FAILED: End = ("audit failed", 503);
const GONE: End = ("viewer lost", 499);

// Keep message ordering and end-to-end credits. Coalesce only immediately
// available binary output into one commit, preserving each frame boundary.
async fn relay(
    access: &Access,
    viewer: &mut WebSocket,
    audit: &mut SocketAudit<'_>,
    active: impl Fn() -> bool,
) -> Result<&'static str, End> {
    if !active() {
        return Err(REVOKED);
    }
    let peer = timeout(STALL, connect(access)).await.map_err(|_| SLOW)?.map_err(|_| LOST)?;
    let mut peer = peer.peekable();
    let mut heartbeat = interval(Duration::from_secs(15));
    heartbeat.tick().await;
    let mut alive = true;
    loop {
        tokio::select! {
            _ = heartbeat.tick() => {
                if !alive { return Err(SLOW); }
                alive = false;
                timeout(STALL, viewer.send(Message::Ping(Bytes::new())))
                    .await.map_err(|_| SLOW)?.map_err(|_| GONE)?;
            }
            item = viewer.recv() => {
                let msg = match item {
                    Some(Ok(Message::Binary(b))) => Peer::Binary(b),
                    Some(Ok(Message::Text(text))) => Peer::Text(text.as_str().into()),
                    Some(Ok(Message::Pong(_))) => { alive = true; continue; }
                    Some(Ok(Message::Ping(_))) => continue,
                    Some(Ok(Message::Close(_))) => return Ok("viewer disconnected"),
                    _ => return Err(GONE),
                };
                audit.input(&msg).await.map_err(|_| FAILED)?;
                if !active() { return Err(REVOKED); }
                timeout(STALL, peer.send(msg)).await.map_err(|_| SLOW)?.map_err(|_| LOST)?;
            }
            item = peer.next() => {
                let msg = match item {
                    Some(Ok(Peer::Binary(b))) => Message::Binary(b),
                    Some(Ok(Peer::Text(text))) => Message::Text(text.as_str().into()),
                    Some(Ok(Peer::Ping(_) | Peer::Pong(_))) => continue,
                    Some(Ok(Peer::Close(frame))) => {
                        let close = frame.map(|frame| CloseFrame {
                            code: frame.code.into(), reason: frame.reason.as_str().into(),
                        });
                        let _ = timeout(STALL, viewer.send(Message::Close(close))).await;
                        return Ok("server disconnected");
                    }
                    _ => return Err(LOST),
                };
                let mut messages = vec![msg];
                if let Message::Binary(first) = &messages[0] {
                    let mut size = first.len();
                    while messages.len() < 32 && size < 128 * 1024 {
                        let Some(Some(Ok(Peer::Binary(next)))) =
                            std::pin::Pin::new(&mut peer).peek().now_or_never() else { break };
                        if size + next.len() > 128 * 1024 { break; }
                        let Some(Ok(Peer::Binary(next))) = peer.next().await else { return Err(LOST); };
                        size += next.len();
                        messages.push(Message::Binary(next));
                    }
                }
                audit.output(&messages).await.map_err(|_| FAILED)?;
                if !active() { return Err(REVOKED); }
                for msg in messages {
                    timeout(STALL, viewer.send(msg)).await.map_err(|_| SLOW)?.map_err(|_| GONE)?;
                }
            }
        }
    }
}
