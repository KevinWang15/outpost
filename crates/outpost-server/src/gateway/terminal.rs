//! A remote viewer follows a running PTY. No desktop launch grant, resume
//! credential, general WebSocket proxy or file operation crosses this boundary.
use super::{
    Service,
    audit::{Event, Frame, Recording},
    policy::{Link, single},
    read::{ID, LOGIN},
};
use crate::{app::AppState, auth::Owner, signed::TerminalGrant, terminal::PairingActive};
use anyhow::{Result, ensure};
use axum::{
    Router,
    body::Body,
    extract::{
        State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, Method, Request, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::any,
};
use bytes::Bytes;
use futures_util::{FutureExt, SinkExt, StreamExt};
use hyper_util::rt::TokioIo;
use outpost_protocol::{
    terminal::{
        Checkpoint, ClientMessage, CloseReason, MAX_CHECKPOINT_CHUNK_BYTES,
        MAX_INPUT_MESSAGE_BYTES, ServerMessage, valid_terminal_size,
    },
    validate::is_uuid_lower,
};
use serde::Deserialize;
use std::{pin::Pin, sync::Arc, time::Duration};
use tokio::time::{interval, timeout};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{
        Message as Peer,
        protocol::{Role, WebSocketConfig},
    },
};

pub(super) const PATH: &str = "/api/gateway/terminal";
pub(super) const CAPABILITY: &str = "x-outpost-terminal";
const STREAM: &str = "/v1/terminal";
const TARGET: &str = "x-outpost-target";
const SESSION: &str = "x-outpost-session";
const STALL: Duration = Duration::from_secs(15);

/// Mounted only for a binding where the workspace explicitly granted terminal
/// access. Resolve ownership here, independently of the calling Gateway.
pub(super) fn workstation(state: &AppState, owner: Owner, current: PairingActive) -> Router {
    let broker = state.broker.clone();
    Router::new().route(
        STREAM,
        any(move |method: Method, uri: Uri, headers: HeaderMap, ws: WebSocketUpgrade| async move {
            if method != Method::CONNECT
                || uri.query().is_some()
                || ![LOGIN, ID, TARGET, SESSION]
                    .into_iter()
                    .all(|key| single(&headers, key).is_some_and(is_uuid_lower))
                || !current()
            {
                return StatusCode::FORBIDDEN.into_response();
            }
            let grant = TerminalGrant {
                owner,
                target_id: headers[TARGET].to_str().unwrap().into(),
                session_id: headers[SESSION].to_str().unwrap().into(),
            };
            ws.max_message_size(MAX_INPUT_MESSAGE_BYTES)
                .on_upgrade(move |socket| broker.accept_paired(socket, grant, current))
        }),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Open {
    server_id: String,
    revision: String,
    version: String,
    target_id: String,
    session_id: String,
}

pub(super) async fn upgrade(
    State(s): State<Arc<Service>>,
    owner: Owner,
    headers: HeaderMap,
    uri: Uri,
    ws: WebSocketUpgrade,
) -> Response {
    if uri.query().is_some()
        || single(&headers, "origin")
            != Some(s.web.deployment.origin_for_request(&headers).as_str())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    if s.audit.failed.is_cancelled() || s.shutdown.is_cancelled() {
        return super::unavailable();
    }
    let Ok(permit) = s.terminals.acquire(&owner.user_id) else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    ws.max_message_size(MAX_INPUT_MESSAGE_BYTES).max_frame_size(MAX_INPUT_MESSAGE_BYTES).on_upgrade(
        move |mut socket| async move {
            let _permit = permit;
            let result = attach(&s, &owner, &mut socket).await;
            if let Err(message) = result {
                let error =
                    serde_json::json!({"type":"closed","reason":"unavailable","message":message});
                let _ = timeout(STALL, socket.send(Message::Text(error.to_string().into()))).await;
            }
            let _ = timeout(STALL, socket.send(Message::Close(None))).await;
        },
    )
}

const BLOCKED: &str = "Gateway recording unavailable. Contact your administrator.";
const DISCONNECTED: &str = "Remote terminal disconnected. Return to the workspace and reconnect.";

async fn attach(s: &Service, owner: &Owner, viewer: &mut WebSocket) -> Result<(), &'static str> {
    let Ok(Some(Ok(Message::Text(first)))) = timeout(Duration::from_secs(5), viewer.recv()).await
    else {
        return Err(DISCONNECTED);
    };
    let open: Open = serde_json::from_str(&first).map_err(|_| DISCONNECTED)?;
    if !is_uuid_lower(&open.target_id) || !is_uuid_lower(&open.session_id) {
        return Err(DISCONNECTED);
    }
    let (id, revision, link) = s
        .admit(owner, Some(&open.server_id), Some(&open.version), Some(&open.revision))
        .map_err(|_| "Reopen the server to check access and review the current policy.")?;
    if !link.terminal {
        return Err("This pairing does not allow terminal access.");
    }
    let active = || {
        !s.shutdown.is_cancelled()
            && !s.audit.failed.is_cancelled()
            && !link.closed.is_cancelled()
            && s.web.deployment.active_web_owner(owner)
    };
    if !active() {
        return Err(DISCONNECTED);
    }
    // Only a committed start gives permission to attach, even when no display
    // frames ever arrive. Every reconnect goes through this gate again.
    let event = Event::request(owner.clone(), id, revision, PATH, 0);
    let recording =
        Recording::begin(&s.audit, event, open.target_id.clone(), open.session_id.clone())
            .await
            .map_err(|_| BLOCKED)?;
    let mut tick = interval(Duration::from_secs(2));
    let expired = async {
        loop {
            tick.tick().await;
            if !active() {
                return;
            }
        }
    };
    let outcome = tokio::select! {
        biased;
        _=s.audit.failed.cancelled()=> return Err(BLOCKED),
        _=link.closed.cancelled()=>Err(("server disconnected",503)),
        _=s.shutdown.cancelled()=>Err(("shutdown",503)),
        _=expired=>Err(("access ended",403)),
        outcome=relay(s,viewer,&link,&recording,&open,owner,&active)=>outcome,
    };
    let (reason, status) = match outcome {
        Ok(reason) => (reason, 200),
        Err(end) => end,
    };
    recording.finish(&s.audit, reason, status).await.map_err(|_| BLOCKED)?;
    outcome.map(|_| ()).map_err(|_| DISCONNECTED)
}

type TunnelSocket = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;
async fn connect(link: &Link, open: &Open, login: &str, id: uuid::Uuid) -> Result<TunnelSocket> {
    let request = Request::connect(format!("https://workstation{STREAM}"))
        .extension(hyper::ext::Protocol::from_static("websocket"))
        .header("sec-websocket-version", "13")
        .header(LOGIN, login)
        .header(ID, id.to_string())
        .header(TARGET, &open.target_id)
        .header(SESSION, &open.session_id)
        .body(Body::empty())?;
    let mut sender = link.sender.clone();
    sender.ready().await?;
    let response = sender.send_request(request).await?;
    ensure!(response.status() == StatusCode::OK, "session unavailable");
    let stream = TokioIo::new(hyper::upgrade::on(response).await?);
    let config = WebSocketConfig::default().max_message_size(Some(1024 * 1024));
    Ok(WebSocketStream::from_raw_socket(stream, Role::Client, Some(config)).await)
}

#[derive(PartialEq, Eq)]
enum Phase {
    Waiting,
    Restoring,
    Restored,
    Live,
}
impl Phase {
    fn accept(&mut self, msg: &ServerMessage) -> bool {
        use Checkpoint::{Begin, Data, End};
        use ServerMessage::{Clear, Geometry, Ready, Restore};
        match (&*self, msg) {
            (Self::Waiting, Restore { checkpoint: Begin { version: 1, cols, rows, .. } })
                if valid_terminal_size(*cols, *rows) =>
            {
                *self = Self::Restoring
            }
            (Self::Restoring, Restore { checkpoint: Data { data, .. } })
                if data.len() <= MAX_CHECKPOINT_CHUNK_BYTES => {}
            (Self::Restoring, Restore { checkpoint: End { footer } })
                if footer.len() <= MAX_CHECKPOINT_CHUNK_BYTES =>
            {
                *self = Self::Restored
            }
            (Self::Restored, Ready) => *self = Self::Live,
            (Self::Live, Geometry { cols, rows }) if valid_terminal_size(*cols, *rows) => {}
            (Self::Live, Clear) => {}
            _ => return false,
        }
        true
    }
}

type End = (&'static str, u16);
const INVALID: End = ("invalid message", 400);
const LOST: End = ("server stream lost", 502);
const SLOW: End = ("stream stalled", 504);
const REVOKED: End = ("access ended", 403);
const FAILED: End = ("audit failed", 503);

// One ordered pump. Never read ahead into an unbounded queue. Viewer credits
// remain end-to-end and are the only application messages exempt from storage.
async fn relay(
    s: &Service,
    viewer: &mut WebSocket,
    link: &Link,
    recording: &Recording,
    open: &Open,
    owner: &Owner,
    active: impl Fn() -> bool,
) -> Result<&'static str, End> {
    if !active() {
        return Err(REVOKED);
    }
    let peer = timeout(STALL, connect(link, open, &owner.login_id, recording.id()))
        .await
        .map_err(|_| SLOW)?
        .map_err(|_| LOST)?;
    let mut peer = peer.peekable();
    let mut phase = Phase::Waiting;
    let mut outstanding = 0usize;
    let mut heartbeat = interval(Duration::from_secs(15));
    heartbeat.tick().await;
    let mut alive = true;
    enum Incoming {
        Viewer(Message),
        Workstation(Peer),
    }
    loop {
        let incoming = tokio::select! {
            _ = heartbeat.tick() => {
                if !alive {
                    return Err(SLOW);
                }
                alive = false;
                timeout(STALL, viewer.send(Message::Ping(Bytes::new())))
                    .await.map_err(|_| SLOW)?.map_err(|_| ("viewer lost", 499))?;
                continue;
            }
            item = viewer.recv() => match item {
                Some(Ok(msg)) => Incoming::Viewer(msg),
                _ => return Err(("viewer lost", 499)),
            },
            item = peer.next() => match item {
                Some(Ok(msg)) => Incoming::Workstation(msg),
                _ => return Err(LOST),
            },
        };
        match incoming {
            Incoming::Viewer(msg) => {
                let msg = match msg {
                    Message::Binary(data) if phase == Phase::Live && !data.is_empty() => {
                        recording
                            .push(&s.audit, vec![Frame::Input(data.len())])
                            .await
                            .map_err(|_| FAILED)?;
                        Peer::Binary(data)
                    }
                    Message::Text(text) if text.len() <= 64 => match serde_json::from_str(&text) {
                        Ok(ClientMessage::Ack { bytes })
                            if bytes > 0 && bytes as usize <= outstanding =>
                        {
                            outstanding -= bytes as usize;
                            Peer::Text(format!(r#"{{"type":"ack","bytes":{bytes}}}"#).into())
                        }
                        // This probe checks the browser leg only. The broker and
                        // tunnel already check their peers. Never send it to a PTY.
                        Ok(ClientMessage::Ping { id })
                            if phase == Phase::Live && is_uuid_lower(&id) =>
                        {
                            let reply = serde_json::json!({"type":"result","id":id,"ok":true});
                            timeout(STALL, viewer.send(Message::Text(reply.to_string().into())))
                                .await
                                .map_err(|_| SLOW)?
                                .map_err(|_| ("viewer lost", 499))?;
                            continue;
                        }
                        _ => return Err(INVALID),
                    },
                    Message::Pong(_) => {
                        alive = true;
                        continue;
                    }
                    Message::Ping(_) => continue,
                    Message::Close(_) => return Ok("viewer disconnected"),
                    _ => return Err(INVALID),
                };
                if !active() {
                    return Err(REVOKED);
                }
                timeout(STALL, peer.send(msg)).await.map_err(|_| SLOW)?.map_err(|_| LOST)?;
            }
            Incoming::Workstation(msg) => {
                let (frame, msg) = match msg {
                    Peer::Binary(bytes) if phase == Phase::Live && !bytes.is_empty() => {
                        outstanding += bytes.len();
                        (Frame::Output(bytes.clone()), Message::Binary(bytes))
                    }
                    Peer::Text(text) => {
                        let control: ServerMessage =
                            serde_json::from_str(&text).map_err(|_| INVALID)?;
                        if let ServerMessage::Closed { reason, .. } = control {
                            return if reason == CloseReason::Ended {
                                Ok("session ended")
                            } else {
                                Err(LOST)
                            };
                        }
                        if !phase.accept(&control) {
                            return Err(INVALID);
                        }
                        let screen = serde_json::to_string(&control).map_err(|_| INVALID)?;
                        if screen.as_str() != text.as_str() {
                            return Err(INVALID);
                        }
                        if !matches!(control, ServerMessage::Ready) {
                            outstanding += screen.len();
                        }
                        (Frame::Screen(Bytes::from(screen.clone())), Message::Text(screen.into()))
                    }
                    Peer::Ping(_) | Peer::Pong(_) => continue,
                    _ => return Err(LOST),
                };
                let mut frames = vec![frame];
                let mut messages = vec![msg];
                // Never wait to fill a batch. A control, including a resize or
                // close, stays in the stream until the preceding bytes commit.
                if let Message::Binary(first) = &messages[0] {
                    let mut size = first.len();
                    while messages.len() < 32 && size < 128 * 1024 {
                        let Some(Some(Ok(Peer::Binary(next)))) =
                            Pin::new(&mut peer).peek().now_or_never()
                        else {
                            break;
                        };
                        if next.is_empty() || size + next.len() > 128 * 1024 {
                            break;
                        }
                        let Some(Ok(Peer::Binary(next))) = peer.next().await else {
                            return Err(LOST);
                        };
                        outstanding += next.len();
                        size += next.len();
                        frames.push(Frame::Output(next.clone()));
                        messages.push(Message::Binary(next));
                    }
                }
                if outstanding > 2 * 1024 * 1024 {
                    return Err(SLOW);
                }
                recording.push(&s.audit, frames).await.map_err(|_| FAILED)?;
                for msg in messages {
                    if !active() {
                        return Err(REVOKED);
                    }
                    timeout(STALL, viewer.send(msg))
                        .await
                        .map_err(|_| SLOW)?
                        .map_err(|_| ("viewer lost", 499))?;
                }
            }
        }
    }
}
