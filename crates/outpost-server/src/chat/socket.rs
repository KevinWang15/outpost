//! `/api/chat` WebSocket server (v1 protocol): 16 conns/user, 5s owner-liveness sweep,
//! 100 msg/s inbound rate limit, bounded outbound queue, and all 26 `ChatClientMessage` handlers.

use crate::app::AppState;
use crate::auth::Owner;
use crate::chat::hub::ChatHub;
use crate::chat::links::{ChatLink, LinkEvent};
use crate::error::{ServerError, ServerResult};
use crate::sessions::{
    build_session_form_options, describe_session_changes, log_session_created, resolve_target,
    session_creation_key,
};
use axum::extract::ws::{CloseFrame, Message, WebSocket};
use dashmap::DashMap;
use futures_util::{SinkExt, StreamExt};
use outpost_protocol::chat::{
    ChatClientMessage, ChatCloseReason, ChatHostRequest, ChatOrigin, ChatServerMessage, LinkState,
    SessionRef, CHAT_PROTOCOL_VERSION,
};
use outpost_protocol::error::ErrorDetails;
use outpost_protocol::logs::{LogDetailValue, LogKind};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const MAX_CHAT_CONNECTIONS_PER_USER: usize = 16;
const MAX_MESSAGES_PER_SEC: u32 = 100;

struct ActiveChatConn {
    owner: Owner,
    close_tx: mpsc::UnboundedSender<(ChatCloseReason, String)>,
}

pub struct ChatServer {
    pub hub: Arc<ChatHub>,
    connections: DashMap<u64, ActiveChatConn>,
    next_id: AtomicU64,
    stopped: AtomicBool,
    cancel: CancellationToken,
}

impl ChatServer {
    pub fn new(hub: Arc<ChatHub>) -> Arc<Self> {
        Arc::new(Self {
            hub,
            connections: DashMap::new(),
            next_id: AtomicU64::new(1),
            stopped: AtomicBool::new(false),
            cancel: CancellationToken::new(),
        })
    }

    pub fn start_liveness_sweep(self: &Arc<Self>, state: AppState) {
        let this = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(5));
            loop {
                tokio::select! {
                    _ = this.cancel.cancelled() => return,
                    _ = interval.tick() => {
                        let expired: Vec<mpsc::UnboundedSender<(ChatCloseReason, String)>> = this
                            .connections
                            .iter()
                            .filter(|e| !state.desktop.active(&e.value().owner))
                            .map(|e| e.value().close_tx.clone())
                            .collect();
                        for tx in expired {
                            let _ = tx.send((
                                ChatCloseReason::Unauthorized,
                                "Sign-in ended. Sign in again to continue.".into(),
                            ));
                        }
                    }
                }
            }
        });
    }

    pub fn close(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.cancel.cancel();
        let all: Vec<_> = self
            .connections
            .iter()
            .map(|e| e.value().close_tx.clone())
            .collect();
        for tx in all {
            let _ = tx.send((
                ChatCloseReason::Error,
                "Outpost is restarting. Reconnecting…".into(),
            ));
        }
        self.connections.clear();
    }

    pub async fn accept(
        self: Arc<Self>,
        mut socket: WebSocket,
        state: AppState,
        protocol: Option<String>,
        owner: Option<Owner>,
    ) {
        if protocol.as_deref() != Some(&CHAT_PROTOCOL_VERSION.to_string()) {
            reject_ws(
                &mut socket,
                ChatCloseReason::Outdated,
                "Outpost was updated. Reload this page.",
            )
            .await;
            return;
        }
        let Some(owner) = owner else {
            reject_ws(&mut socket, ChatCloseReason::Unauthorized, "Sign in to continue.").await;
            return;
        };
        if self.stopped.load(Ordering::Relaxed) || !state.desktop.active(&owner) {
            reject_ws(&mut socket, ChatCloseReason::Unauthorized, "Sign in to continue.").await;
            return;
        }
        let user_conns = self
            .connections
            .iter()
            .filter(|e| e.value().owner.user_id == owner.user_id)
            .count();
        if user_conns >= MAX_CHAT_CONNECTIONS_PER_USER {
            reject_ws(
                &mut socket,
                ChatCloseReason::Error,
                "Too many open chat pages. Close one and try again.",
            )
            .await;
            return;
        }

        let conn_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (close_tx, mut close_rx) = mpsc::unbounded_channel::<(ChatCloseReason, String)>();
        self.connections
            .insert(conn_id, ActiveChatConn { owner: owner.clone(), close_tx });

        self.run_connection(socket, state, owner, &mut close_rx)
            .await;
        self.connections.remove(&conn_id);
    }

    async fn run_connection(
        self: &Arc<Self>,
        socket: WebSocket,
        state: AppState,
        owner: Owner,
        external_close: &mut mpsc::UnboundedReceiver<(ChatCloseReason, String)>,
    ) {
        let (mut ws_tx, mut ws_rx) = socket.split();
        let attached = match self.hub.attach(&owner).await {
            Ok(a) => a,
            Err(e) => {
                send_ws_msg(
                    &mut ws_tx,
                    &ChatServerMessage::Closed {
                        reason: ChatCloseReason::Error,
                        message: e.message,
                    },
                )
                .await;
                let _ = ws_tx.close().await;
                return;
            }
        };

        let account = attached.account;
        let client_id = attached.client_id;
        let mut hub_rx = attached.rx;

        let (out_tx, mut out_rx) = mpsc::channel::<ChatServerMessage>(512);

        let hello = ChatServerMessage::Hello {
            protocol: CHAT_PROTOCOL_VERSION,
            token: self.hub.tokens.issue_file_grant(&owner),
            channels: attached.channels,
            schedules: attached.schedules,
            deliveries: attached.deliveries,
        };
        if !send_ws_msg(&mut ws_tx, &hello).await {
            self.hub.detach(&account, client_id);
            return;
        }
        let sessions_msg = ChatServerMessage::Sessions {
            sessions: attached.sessions,
            targets: attached.targets,
        };
        if !send_ws_msg(&mut ws_tx, &sessions_msg).await {
            self.hub.detach(&account, client_id);
            return;
        }

        let mut subs: HashMap<String, CancellationToken> = HashMap::new();
        let mut rate_msgs = 0u32;
        let mut rate_until = Instant::now();

        loop {
            tokio::select! {
                Some((reason, message)) = external_close.recv() => {
                    send_ws_msg(&mut ws_tx, &ChatServerMessage::Closed { reason, message }).await;
                    let _ = ws_tx.send(Message::Close(Some(CloseFrame { code: 1000, reason: "".into() }))).await;
                    break;
                }
                Some(msg) = hub_rx.recv() => {
                    if !send_ws_msg(&mut ws_tx, &msg).await {
                        break;
                    }
                }
                Some(msg) = out_rx.recv() => {
                    if !send_ws_msg(&mut ws_tx, &msg).await {
                        break;
                    }
                }
                frame = ws_rx.next() => {
                    let Some(Ok(frame)) = frame else {
                        break;
                    };
                    match frame {
                        Message::Binary(_) => {
                            let _ = ws_tx.send(Message::Close(Some(CloseFrame { code: 1008, reason: "Unexpected binary message".into() }))).await;
                            break;
                        }
                        Message::Close(_) => break,
                        Message::Ping(p) => {
                            let _ = ws_tx.send(Message::Pong(p)).await;
                        }
                        Message::Pong(_) => {}
                        Message::Text(txt) => {
                            let now = Instant::now();
                            if now >= rate_until {
                                rate_msgs = 0;
                                rate_until = now + Duration::from_secs(1);
                            }
                            rate_msgs += 1;
                            if rate_msgs > MAX_MESSAGES_PER_SEC {
                                let _ = ws_tx.send(Message::Close(Some(CloseFrame { code: 1008, reason: "Message rate exceeded".into() }))).await;
                                break;
                            }
                            let parsed: ChatClientMessage = match serde_json::from_str(&txt) {
                                Ok(m) => m,
                                Err(_) => {
                                    let _ = ws_tx.send(Message::Close(Some(CloseFrame { code: 1008, reason: "Invalid chat message".into() }))).await;
                                    break;
                                }
                            };

                            // Handle `open` / `close` subscription management inline on this task;
                            // dispatch async RPCs concurrently so slow ops never block this socket!
                            match parsed {
                                ChatClientMessage::Open { id, target_id, session_id, start } => {
                                    let r = SessionRef { target_id: target_id.clone(), session_id: session_id.clone() };
                                    let key = r.key();
                                    if let Some(prev) = subs.remove(&key) {
                                        prev.cancel();
                                    }
                                    match self.hub.link(&owner, &r).await {
                                        Ok(link) => {
                                            let sub_cancel = CancellationToken::new();
                                            subs.insert(key, sub_cancel.clone());
                                            let mut sub = link.subscribe();
                                            link.ensure(start);
                                            let _ = out_tx.try_send(ChatServerMessage::Link {
                                                target_id: target_id.clone(),
                                                session_id: session_id.clone(),
                                                state: link.state(),
                                                message: link.message(),
                                            });
                                            if link.state() == LinkState::Live {
                                                let _ = out_tx.try_send(ChatServerMessage::Journal {
                                                    target_id: target_id.clone(),
                                                    session_id: session_id.clone(),
                                                    info: link.info(),
                                                    journal: link.journal_snapshot(),
                                                });
                                            }
                                            let out_c = out_tx.clone();
                                            let link_c = link.clone();
                                            let tid = target_id;
                                            let sid = session_id;
                                            tokio::spawn(async move {
                                                loop {
                                                    tokio::select! {
                                                        _ = sub_cancel.cancelled() => break,
                                                        ev = sub.rx.recv() => {
                                                            let Ok(ev) = ev else { break };
                                                            let out_msg = match ev {
                                                                LinkEvent::Journal => ChatServerMessage::Journal {
                                                                    target_id: tid.clone(),
                                                                    session_id: sid.clone(),
                                                                    info: link_c.info(),
                                                                    journal: link_c.journal_snapshot(),
                                                                },
                                                                LinkEvent::Entry(entry) => ChatServerMessage::Entry {
                                                                    target_id: tid.clone(),
                                                                    session_id: sid.clone(),
                                                                    entry: *entry,
                                                                },
                                                                LinkEvent::Info(info) => ChatServerMessage::Info {
                                                                    target_id: tid.clone(),
                                                                    session_id: sid.clone(),
                                                                    info: *info,
                                                                },
                                                                LinkEvent::Link { state, message } => ChatServerMessage::Link {
                                                                    target_id: tid.clone(),
                                                                    session_id: sid.clone(),
                                                                    state,
                                                                    message,
                                                                },
                                                            };
                                                            if out_c.send(out_msg).await.is_err() {
                                                                break;
                                                            }
                                                        }
                                                    }
                                                }
                                            });
                                            let _ = out_tx.try_send(ok_result(id, None, None));
                                        }
                                        Err(e) => {
                                            let _ = out_tx.try_send(err_result(id, e));
                                        }
                                    }
                                }
                                ChatClientMessage::Close { target_id, session_id } => {
                                    let key = SessionRef { target_id, session_id }.key();
                                    if let Some(prev) = subs.remove(&key) {
                                        prev.cancel();
                                    }
                                }
                                other => {
                                    let hub = self.hub.clone();
                                    let state_c = state.clone();
                                    let owner_c = owner.clone();
                                    let out_c = out_tx.clone();
                                    tokio::spawn(async move {
                                        handle_client_rpc(hub, state_c, owner_c, other, out_c).await;
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        for (_, c) in subs {
            c.cancel();
        }
        self.hub.detach(&account, client_id);
    }
}

async fn require_live_link(
    hub: &Arc<ChatHub>,
    owner: &Owner,
    target_id: &str,
    session_id: &str,
) -> ServerResult<Arc<ChatLink>> {
    let link = hub
        .link(owner, &SessionRef { target_id: target_id.to_owned(), session_id: session_id.to_owned() })
        .await?;
    if link.state() != LinkState::Live {
        return Err(ServerError::conflict(
            link.message()
                .unwrap_or_else(|| "The session is not running in chat. Start it first.".into()),
        ));
    }
    Ok(link)
}

async fn handle_client_rpc(
    hub: Arc<ChatHub>,
    state: AppState,
    owner: Owner,
    msg: ChatClientMessage,
    out_tx: mpsc::Sender<ChatServerMessage>,
) {
    let reply_id = client_message_id(&msg).map(ToOwned::to_owned);
    let res: ServerResult<(bool, Option<String>, Option<Value>)> = async {
        match msg {
            ChatClientMessage::Open { .. } | ChatClientMessage::Close { .. } => {
                Ok((true, None, None))
            }
            ChatClientMessage::Prompt { target_id, session_id, key, text, files, .. } => {
                let prompt = if text.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![json!({ "type": "text", "text": text })]
                };
                if prompt.is_empty() && files.is_empty() {
                    return Err(ServerError::bad_request("Write a message first."));
                }
                let link = hub
                    .link(&owner, &SessionRef { target_id, session_id })
                    .await?;
                link.ensure(true);
                let req_id = Uuid::new_v4().to_string();
                let r = link
                    .request(
                        ChatHostRequest::Prompt {
                            id: req_id.clone(),
                            key: Some(key),
                            origin: ChatOrigin::User,
                            prompt,
                            files,
                        },
                        req_id,
                        Duration::from_secs(180),
                        None,
                    )
                    .await;
                if r.unknown {
                    Ok((
                        false,
                        Some("The chat did not confirm this message. If it does not appear above, send it again.".into()),
                        None,
                    ))
                } else {
                    Ok((r.ok, r.message, r.data))
                }
            }
            ChatClientMessage::Cancel { target_id, session_id, .. } => {
                let link = require_live_link(&hub, &owner, &target_id, &session_id).await?;
                let req_id = Uuid::new_v4().to_string();
                let r = link
                    .request(ChatHostRequest::Cancel { id: req_id.clone() }, req_id, Duration::from_secs(30), None)
                    .await;
                Ok((r.ok, r.message, r.data))
            }
            ChatClientMessage::Unqueue { target_id, session_id, turn, .. } => {
                let link = require_live_link(&hub, &owner, &target_id, &session_id).await?;
                let req_id = Uuid::new_v4().to_string();
                let r = link
                    .request(
                        ChatHostRequest::Unqueue { id: req_id.clone(), turn },
                        req_id,
                        Duration::from_secs(30),
                        None,
                    )
                    .await;
                Ok((r.ok, r.message, r.data))
            }
            ChatClientMessage::Permission { target_id, session_id, request, option_id, .. } => {
                let link = require_live_link(&hub, &owner, &target_id, &session_id).await?;
                let req_id = Uuid::new_v4().to_string();
                let r = link
                    .request(
                        ChatHostRequest::Permission { id: req_id.clone(), request, option_id },
                        req_id,
                        Duration::from_secs(30),
                        None,
                    )
                    .await;
                Ok((r.ok, r.message, r.data))
            }
            ChatClientMessage::Config { target_id, session_id, config_id, value, .. } => {
                let link = require_live_link(&hub, &owner, &target_id, &session_id).await?;
                let req_id = Uuid::new_v4().to_string();
                let r = link
                    .request(
                        ChatHostRequest::Config { id: req_id.clone(), config_id, value },
                        req_id,
                        Duration::from_secs(60),
                        None,
                    )
                    .await;
                Ok((r.ok, r.message, r.data))
            }
            ChatClientMessage::Mode { target_id, session_id, mode_id, .. } => {
                let link = require_live_link(&hub, &owner, &target_id, &session_id).await?;
                let req_id = Uuid::new_v4().to_string();
                let r = link
                    .request(
                        ChatHostRequest::Mode { id: req_id.clone(), mode_id },
                        req_id,
                        Duration::from_secs(60),
                        None,
                    )
                    .await;
                Ok((r.ok, r.message, r.data))
            }
            ChatClientMessage::Seen { target_id, session_id, completion_id } => {
                let link = hub
                    .link(&owner, &SessionRef { target_id, session_id })
                    .await?;
                if link.state() == LinkState::Live {
                    let req_id = Uuid::new_v4().to_string();
                    let _ = link
                        .request(
                            ChatHostRequest::Seen { id: Some(req_id.clone()), completion_id },
                            req_id,
                            Duration::from_secs(10),
                            None,
                        )
                        .await;
                }
                Ok((true, None, None))
            }
            ChatClientMessage::Stop { target_id, session_id, .. } => {
                let ctx = resolve_target(
                    &state.deployment,
                    &state.machines,
                    state.multiplex_dir.clone(),
                    &owner,
                    &target_id,
                )
                .await?;
                let session = state.sessions.terminate(&ctx, &session_id).await?;
                state.broker.close_target(&owner, &target_id, Some(&session_id));
                state.activity.record(
                    &owner,
                    crate::activity_bus::LogInput::info(
                        LogKind::Session,
                        "terminated",
                        format!("{} was stopped", session.name),
                    )
                    .machine(&target_id, ctx.target.name())
                    .session(&session.id, &session.name),
                );
                let _ = hub.refresh_for(&owner).await;
                Ok((true, None, None))
            }
            ChatClientMessage::SessionUpdate { target_id, session_id, update, .. } => {
                update.validate().map_err(|e| ServerError::bad_request(e.message))?;
                let ctx = resolve_target(
                    &state.deployment,
                    &state.machines,
                    state.multiplex_dir.clone(),
                    &owner,
                    &target_id,
                )
                .await?;
                let session = state.sessions.update(&ctx, &session_id, &update).await?;
                let changes = describe_session_changes(&update);
                if !changes.is_empty() {
                    state.activity.record(
                        &owner,
                        crate::activity_bus::LogInput::info(
                            LogKind::Session,
                            "updated",
                            format!("{} settings updated ({})", session.name, changes.join(", ")),
                        )
                        .machine(&target_id, ctx.target.name())
                        .session(&session.id, &session.name)
                        .detail("changes", LogDetailValue::String(changes.join(", "))),
                    );
                }
                let _ = hub.refresh_for(&owner).await;
                Ok((true, None, Some(serde_json::to_value(session)?)))
            }
            ChatClientMessage::SessionSwitch {
                target_id,
                session_id,
                conversation,
                reclaim,
                ..
            } => {
                let ctx = resolve_target(
                    &state.deployment,
                    &state.machines,
                    state.multiplex_dir.clone(),
                    &owner,
                    &target_id,
                )
                .await?;
                let session = state
                    .sessions
                    .switch(&ctx, &session_id, &conversation, reclaim == Some(true))
                    .await?;
                let _ = hub.refresh_for(&owner).await;
                Ok((true, None, Some(serde_json::to_value(session)?)))
            }
            ChatClientMessage::SessionDelete { target_id, session_id, .. } => {
                let ctx = resolve_target(
                    &state.deployment,
                    &state.machines,
                    state.multiplex_dir.clone(),
                    &owner,
                    &target_id,
                )
                .await?;
                let old = state.sessions.get(&ctx, &session_id, None).await.ok();
                state.sessions.remove(&ctx, &session_id).await?;
                let _ = state
                    .deployment
                    .db
                    .delete_session_todo(
                        owner.user_id.clone(),
                        target_id.clone(),
                        session_id.clone(),
                    )
                    .await;
                state.broker.close_target(&owner, &target_id, Some(&session_id));
                hub.session_deleted(
                    &owner,
                    &SessionRef { target_id: target_id.clone(), session_id: session_id.clone() },
                )
                .await;
                if let Some(s) = old {
                    state.activity.record(
                        &owner,
                        crate::activity_bus::LogInput::info(
                            LogKind::Session,
                            "deleted",
                            format!("{} was deleted", s.name),
                        )
                        .machine(&target_id, ctx.target.name())
                        .session(&s.id, &s.name),
                    );
                }
                Ok((true, None, None))
            }
            ChatClientMessage::NewConversation { target_id, session_id, .. } => {
                let link = hub
                    .link(
                        &owner,
                        &SessionRef { target_id: target_id.clone(), session_id: session_id.clone() },
                    )
                    .await?;
                if link.state() == LinkState::Live {
                    let req_id = Uuid::new_v4().to_string();
                    let r = link
                        .request(
                            ChatHostRequest::New { id: req_id.clone() },
                            req_id,
                            Duration::from_secs(60),
                            None,
                        )
                        .await;
                    let _ = hub.refresh_for(&owner).await;
                    return Ok((r.ok, r.message, r.data));
                }
                let ctx = resolve_target(
                    &state.deployment,
                    &state.machines,
                    state.multiplex_dir.clone(),
                    &owner,
                    &target_id,
                )
                .await?;
                let session = state.sessions.new_conversation(&ctx, &session_id).await?;
                let _ = hub.refresh_for(&owner).await;
                Ok((true, None, Some(serde_json::to_value(session)?)))
            }
            ChatClientMessage::ChannelSave { channel, .. } => {
                let view = hub.save_channel(&owner, channel).await?;
                Ok((true, None, Some(serde_json::to_value(view)?)))
            }
            ChatClientMessage::ChannelDelete { channel_id, .. } => {
                hub.delete_channel(&owner, &channel_id).await?;
                Ok((true, None, None))
            }
            ChatClientMessage::ChannelHistory { channel_id, before, .. } => {
                let data = hub
                    .channel_history(&owner, &channel_id, before.as_deref())
                    .await?;
                Ok((true, None, Some(data)))
            }
            ChatClientMessage::ChannelPost { channel_id, key, text, files, .. } => {
                let data = hub
                    .post_channel(&owner, &channel_id, key, text, files)
                    .await?;
                Ok((true, None, Some(data)))
            }
            ChatClientMessage::ChannelRead { channel_id } => {
                hub.mark_read(&owner, &channel_id).await?;
                Ok((true, None, None))
            }
            ChatClientMessage::ScheduleSave { schedule, .. } => {
                let saved = hub.save_schedule(&owner, schedule).await?;
                Ok((true, None, Some(serde_json::to_value(saved)?)))
            }
            ChatClientMessage::ScheduleDelete { schedule_id, .. } => {
                hub.delete_schedule(&owner, &schedule_id).await?;
                Ok((true, None, None))
            }
            ChatClientMessage::ScheduleRun { schedule_id, .. } => {
                hub.run_schedule(&owner, &schedule_id).await?;
                Ok((true, None, None))
            }
            ChatClientMessage::Refresh { .. } => {
                hub.refresh_for(&owner).await?;
                Ok((true, None, None))
            }
            ChatClientMessage::SessionOptions { target_id, .. } => {
                let ctx = resolve_target(
                    &state.deployment,
                    &state.machines,
                    state.multiplex_dir.clone(),
                    &owner,
                    &target_id,
                )
                .await?;
                let opts = build_session_form_options(
                    &state.software,
                    &state.sessions,
                    |o| state.is_owner_active(o),
                    &ctx,
                    None,
                )
                .await?;
                Ok((true, None, Some(serde_json::to_value(opts)?)))
            }
            ChatClientMessage::Directories { target_id, path, .. } => {
                let ctx = resolve_target(
                    &state.deployment,
                    &state.machines,
                    state.multiplex_dir.clone(),
                    &owner,
                    &target_id,
                )
                .await?;
                let dirs = state.sessions.directories(&ctx, &path, None).await?;
                Ok((true, None, Some(serde_json::to_value(dirs)?)))
            }
            ChatClientMessage::SessionCreate { target_id, request_id, input, .. } => {
                input.validate().map_err(|e| ServerError::bad_request(e.message))?;
                let ctx = resolve_target(
                    &state.deployment,
                    &state.machines,
                    state.multiplex_dir.clone(),
                    &owner,
                    &target_id,
                )
                .await?;
                let ckey = session_creation_key(
                    &state.deployment.secret,
                    &owner.user_id,
                    &target_id,
                    &request_id,
                );
                let created = state
                    .sessions
                    .create(&ctx, &input, Some(&ckey))
                    .await?;
                log_session_created(&state.activity, &ctx, &created, None, None, None);
                let _ = hub.refresh_for(&owner).await;
                Ok((
                    true,
                    None,
                    Some(json!({ "targetId": ctx.target.id(), "sessionId": created.id })),
                ))
            }
        }
    }
    .await;

    if let Some(id) = reply_id {
        let out = match res {
            Ok((ok, message, data)) => ChatServerMessage::Result {
                id,
                ok,
                message,
                data,
                details: ErrorDetails::default(),
            },
            Err(err) => err_result(id, err),
        };
        let _ = out_tx.send(out).await;
    }
}

fn client_message_id(msg: &ChatClientMessage) -> Option<&str> {
    match msg {
        ChatClientMessage::Open { id, .. }
        | ChatClientMessage::Prompt { id, .. }
        | ChatClientMessage::Cancel { id, .. }
        | ChatClientMessage::Unqueue { id, .. }
        | ChatClientMessage::Permission { id, .. }
        | ChatClientMessage::Config { id, .. }
        | ChatClientMessage::Mode { id, .. }
        | ChatClientMessage::Stop { id, .. }
        | ChatClientMessage::SessionUpdate { id, .. }
        | ChatClientMessage::SessionSwitch { id, .. }
        | ChatClientMessage::NewConversation { id, .. }
        | ChatClientMessage::SessionDelete { id, .. }
        | ChatClientMessage::ChannelSave { id, .. }
        | ChatClientMessage::ChannelDelete { id, .. }
        | ChatClientMessage::ChannelHistory { id, .. }
        | ChatClientMessage::ChannelPost { id, .. }
        | ChatClientMessage::ScheduleSave { id, .. }
        | ChatClientMessage::ScheduleDelete { id, .. }
        | ChatClientMessage::ScheduleRun { id, .. }
        | ChatClientMessage::Refresh { id }
        | ChatClientMessage::SessionOptions { id, .. }
        | ChatClientMessage::Directories { id, .. }
        | ChatClientMessage::SessionCreate { id, .. } => Some(id.as_str()),
        ChatClientMessage::Close { .. }
        | ChatClientMessage::Seen { .. }
        | ChatClientMessage::ChannelRead { .. } => None,
    }
}

fn ok_result(id: String, message: Option<String>, data: Option<Value>) -> ChatServerMessage {
    ChatServerMessage::Result {
        id,
        ok: true,
        message,
        data,
        details: ErrorDetails::default(),
    }
}

fn err_result(id: String, err: ServerError) -> ChatServerMessage {
    ChatServerMessage::Result {
        id,
        ok: false,
        message: Some(err.message),
        data: None,
        details: err.details,
    }
}

async fn send_ws_msg(
    tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    msg: &ChatServerMessage,
) -> bool {
    let Ok(txt) = serde_json::to_string(msg) else {
        return false;
    };
    tx.send(Message::Text(txt.into())).await.is_ok()
}

async fn reject_ws(socket: &mut WebSocket, reason: ChatCloseReason, message: &str) {
    if let Ok(txt) = serde_json::to_string(&ChatServerMessage::Closed {
        reason,
        message: message.to_owned(),
    }) {
        let _ = socket.send(Message::Text(txt.into())).await;
    }
    let _ = socket
        .send(Message::Close(Some(CloseFrame { code: 1000, reason: "".into() })))
        .await;
}
