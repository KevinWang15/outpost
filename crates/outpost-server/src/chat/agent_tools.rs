//! Agent MCP tool handlers for [`ChatHub`]:
//! `list_machines`, `list_session_options`, `list_sessions`, `message_session`, `read_session`,
//! `start_session`, `update_session`, `stop_session`, `new_conversation`, `delete_session`,
//! `post_to_channel`, `fetch_file`, `schedule_task`, `list_schedules`, `cancel_schedule`,
//! and `alert_user`.

use crate::activity_bus::LogInput;
use crate::auth::Owner;
use crate::chat::hub::{
    delivery_ref, link_key, new_delivery, not_stopped, AccountState, ChatHub,
};
use crate::chat::links::ChatLink;
use crate::chat::transcript::{digest_journal, session_prompt, summary};
use crate::error::ServerResult;
use crate::sessions::{
    build_session_form_options, describe_session_changes, log_session_created, resolve_target,
    TargetContext,
};
use crate::signed::{now_iso, now_ms};
use jiff::Timestamp;
use outpost_protocol::activity::{
    MAX_URGENT_ALERT_ACTION_LABEL_CHARS, MAX_URGENT_ALERT_BADGE_CHARS,
    MAX_URGENT_ALERT_MESSAGE_CHARS, MAX_URGENT_ALERT_TITLE_CHARS, MAX_URGENT_ALERT_URL_BYTES,
    UrgentAlertStyle,
};
use outpost_protocol::chat::{
    ChannelMember, ChannelMessage, ChatEntryBody, ChatHostRequest, ChatOrigin, ChatServerMessage,
    ChatSession, ChatTarget, DeliverySource, DeliveryState, DeliveryVia, LinkState, MessageAuthor,
    OriginPeer, Schedule, ScheduleCreator, ScheduleInput, ScheduleWhen, SessionRef,
    CHAT_MAX_SCHEDULE_PROMPT, CHAT_MAX_TEXT, CHAT_SENDS_PER_MINUTE, CHAT_SESSION_STARTS_PER_HOUR,
    CHAT_THREAD_HOPS,
};
use outpost_protocol::cron::next_schedule_run;
use outpost_protocol::harness::{preview_start_command, worktree_path, DriverKind, HarnessId};
use outpost_protocol::logs::{LogDetailValue, LogKind, LogLevel};
use outpost_protocol::mentions::parse_mentions;
use outpost_protocol::session::{
    parse_opt_context_window, parse_opt_reasoning_effort, validate_context_window, DeliveryMode,
    ForkInput, LaunchSettings, McpServer, Session, SessionInput, SessionUpdate,
};
use outpost_protocol::template::{render_template_fields, SessionTemplate};
use outpost_protocol::validate::Patch;
use parking_lot::Mutex;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

pub fn is_chat_agent_tool(tool: &str) -> bool {
    matches!(
        tool,
        "list_machines"
            | "list_session_options"
            | "list_sessions"
            | "message_session"
            | "read_session"
            | "start_session"
            | "update_session"
            | "stop_session"
            | "new_conversation"
            | "delete_session"
            | "post_to_channel"
            | "fetch_file"
            | "schedule_task"
            | "list_schedules"
            | "cancel_schedule"
            | "alert_user"
    )
}

impl ChatHub {
    fn allow_rate(
        &self,
        map: &Mutex<HashMap<String, Vec<i64>>>,
        r: &SessionRef,
        window_ms: i64,
        max: usize,
        record: bool,
    ) -> bool {
        let mut g = map.lock();
        let now = now_ms();
        let cutoff = now - window_ms;
        g.retain(|_, times| {
            times.retain(|&t| t > cutoff);
            !times.is_empty()
        });
        let key = r.key();
        let entry = g.entry(key).or_default();
        if entry.len() >= max {
            return false;
        }
        if record {
            entry.push(now);
        }
        true
    }

    async fn running_origin(&self, acct: &AccountState, r: &SessionRef) -> Option<ChatOrigin> {
        if let Some(link) = self.links.get(&link_key(&acct.user_id, r)) {
            let entries = link.journal_entries();
            let ended: HashSet<&str> = entries
                .iter()
                .filter_map(|e| match &e.body {
                    ChatEntryBody::Ended { turn, .. } => Some(turn.as_str()),
                    _ => None,
                })
                .collect();
            if let Some(started_turn) = entries.iter().rev().find_map(|e| match &e.body {
                ChatEntryBody::Started { turn } if !ended.contains(turn.as_str()) => {
                    Some(turn.as_str())
                }
                _ => None,
            }) && let Some(origin) = entries.iter().find_map(|e| match &e.body {
                ChatEntryBody::Queued { turn, origin, .. } if turn == started_turn => {
                    Some(origin.clone())
                }
                _ => None,
            }) {
                return Some(origin);
            }
        }
        let list = self.store.active_deliveries(&acct.user_id).await.ok()?;
        list.into_iter()
            .find(|d| {
                d.via == Some(DeliveryVia::Terminal)
                    && d.state == DeliveryState::Running
                    && delivery_ref(d).key() == r.key()
            })
            .and_then(|d| d.origin)
    }

    async fn next_thread(
        &self,
        acct: &AccountState,
        r: &SessionRef,
    ) -> Result<(String, u32), String> {
        let origin = self.running_origin(acct, r).await;
        let thread_id = match origin {
            Some(ChatOrigin::Session { thread_id, .. })
            | Some(ChatOrigin::Reply { thread_id, .. }) => thread_id,
            _ => Uuid::new_v4().to_string(),
        };
        let hop = self
            .store
            .bump_thread_hop(&acct.user_id, &thread_id, CHAT_THREAD_HOPS)
            .await
            .map_err(|e| e.message)?
            .ok_or_else(|| {
                "This conversation between sessions reached its limit. Report back to the user instead.".to_owned()
            })?;
        Ok((thread_id, hop))
    }

    fn resolve_named_session(
        &self,
        acct: &AccountState,
        wanted: Option<&str>,
    ) -> Result<ChatSession, String> {
        let raw = wanted
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("Name a session.")?;
        let key = raw.trim_start_matches('@').to_ascii_lowercase();
        let g = acct.inner.lock();
        if let Some(exact_id) = g.view.iter().find(|s| s.session.id == raw) {
            return Ok(exact_id.clone());
        }
        let matches: Vec<ChatSession> = g
            .view
            .iter()
            .filter(|s| s.handle == key || s.session.name.to_ascii_lowercase() == key)
            .cloned()
            .collect();
        if matches.is_empty() {
            return Err(format!(
                "No session named {raw}. Call list_sessions to see the names."
            ));
        }
        if matches.len() > 1 {
            let handles = matches
                .iter()
                .map(|s| format!("@{}", s.handle))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(format!(
                "Several sessions are named {raw}; use one of: {handles}."
            ));
        }
        Ok(matches.into_iter().next().unwrap())
    }

    fn resolve_named_machine(
        &self,
        acct: &AccountState,
        wanted: Option<&str>,
    ) -> Result<String, String> {
        let raw = wanted
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("Name a machine.")?;
        let key = raw.to_ascii_lowercase();
        let g = acct.inner.lock();
        let matches: Vec<&ChatTarget> = g
            .targets
            .iter()
            .filter(|t| t.id == raw || t.name.to_ascii_lowercase() == key)
            .collect();
        if matches.len() != 1 {
            return Err(if matches.len() > 1 {
                format!("Several machines are named {raw}. Use a machine ID.")
            } else {
                format!("No machine named {raw}. Call list_machines to see them.")
            });
        }
        if let Some(ref err) = matches[0].error {
            return Err(format!("{} is not reachable: {err}", matches[0].name));
        }
        Ok(matches[0].id.clone())
    }

    async fn resolve_provider_ref(
        &self,
        ctx: &TargetContext,
        raw: &str,
    ) -> Result<String, String> {
        let providers = self
            .sessions_client
            .list_providers(ctx, None)
            .await
            .map_err(|e| e.message)?;
        let choices: Vec<(&str, &str)> = providers
            .iter()
            .map(|p| (p.id.as_str(), p.name.as_str()))
            .collect();
        resolve_named_choice("provider", "providers", ctx.target.name(), &choices, raw)
    }

    async fn resolve_proxy_ref(
        &self,
        ctx: &TargetContext,
        raw: &str,
    ) -> Result<String, String> {
        let proxies = self
            .sessions_client
            .list_proxies(ctx, None)
            .await
            .map_err(|e| e.message)?;
        let choices: Vec<(&str, &str)> = proxies
            .iter()
            .map(|p| (p.id.as_str(), p.name.as_str()))
            .collect();
        resolve_named_choice("proxy", "proxies", ctx.target.name(), &choices, raw)
    }

    async fn resolve_template(
        &self,
        user_id: &str,
        raw: &str,
    ) -> Result<SessionTemplate, String> {
        let wanted = raw.trim();
        let templates = self
            .deployment
            .db
            .list_session_templates(user_id.to_owned())
            .await
            .map_err(|e| e.message)?;
        if let Some(t) = templates.iter().find(|t| t.id == wanted) {
            return Ok(t.clone());
        }
        let matches: Vec<_> = templates
            .iter()
            .filter(|t| t.name.eq_ignore_ascii_case(wanted))
            .collect();
        match matches.len() {
            1 => Ok(matches[0].clone()),
            0 => {
                let avail = templates
                    .iter()
                    .map(|t| t.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(format!(
                    "No session template named '{wanted}'. Available templates: {}.",
                    if avail.is_empty() { "none" } else { &avail }
                ))
            }
            _ => {
                let ids = matches
                    .iter()
                    .map(|t| format!("{} ({})", t.name, t.id))
                    .collect::<Vec<_>>()
                    .join(", ");
                Err(format!(
                    "Several templates are named '{wanted}'; use an ID: {ids}."
                ))
            }
        }
    }

    async fn resolve_launch_labels(
        &self,
        ctx: &TargetContext,
        launch: &LaunchSettings,
    ) -> (Option<String>, Option<String>) {
        let provider_fut = async {
            if let Some(ref pid) = launch.provider {
                self.sessions_client
                    .list_providers(ctx, None)
                    .await
                    .ok()
                    .and_then(|list| list.into_iter().find(|p| p.id == *pid).map(|p| p.name))
            } else {
                None
            }
        };
        let proxy_fut = async {
            if let Some(ref pid) = launch.proxy {
                self.sessions_client
                    .list_proxies(ctx, None)
                    .await
                    .ok()
                    .and_then(|list| list.into_iter().find(|p| p.id == *pid).map(|p| p.name))
            } else {
                None
            }
        };
        tokio::join!(provider_fut, proxy_fut)
    }

    async fn view_session_link(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        session: &ChatSession,
    ) -> Result<Option<Arc<ChatLink>>, String> {
        let r = SessionRef {
            target_id: session.target_id.clone(),
            session_id: session.session.id.clone(),
        };
        let link = self
            .link(&acct.owner(), &r)
            .await
            .map_err(|e| e.message)?;
        let _subscription = link.subscribe();
        link.ensure(false);
        match link.wait_live(Duration::from_secs(20)).await {
            Ok(_) => Ok(Some(link)),
            Err(_) if link.state() == LinkState::Stopped => Ok(None),
            Err(error) => Err(format!("@{}: {error}", session.handle)),
        }
    }

    pub async fn call_agent_tool(
        self: &Arc<Self>,
        owner: &Owner,
        caller_ref: Option<&SessionRef>,
        tool: &str,
        args: Value,
    ) -> Result<Value, String> {
        let acct = self.account(owner);
        self.fresh(&acct).await.map_err(|e| e.message)?;
        let obj = args.as_object().cloned().unwrap_or_default();

        match tool {
            "list_machines" => {
                let g = acct.inner.lock();
                let machines: Vec<Value> = g
                    .targets
                    .iter()
                    .map(|t| {
                        let count = g.view.iter().filter(|s| s.target_id == t.id).count();
                        let mut m = Map::new();
                        m.insert("id".into(), Value::String(t.id.clone()));
                        m.insert("machine".into(), Value::String(t.name.clone()));
                        m.insert("sessions".into(), json!(count));
                        m.insert("reachable".into(), Value::Bool(t.error.is_none()));
                        if let Some(ref p) = t.error {
                            m.insert("problem".into(), Value::String(p.clone()));
                        }
                        Value::Object(m)
                    })
                    .collect();
                return Ok(json!({ "machines": machines }));
            }
            "list_sessions" => {
                let sessions_out: Vec<Value> = {
                    let g = acct.inner.lock();
                    g.view
                        .iter()
                        .filter(|s| match caller_ref {
                            Some(c) => s.target_id != c.target_id || s.session.id != c.session_id,
                            None => true,
                        })
                        .map(|s| {
                            let mut item = Map::new();
                            item.insert("handle".into(), Value::String(format!("@{}", s.handle)));
                            item.insert("id".into(), Value::String(s.session.id.clone()));
                            item.insert("name".into(), Value::String(s.session.name.clone()));
                            item.insert("tool".into(), json!(s.session.tool));
                            item.insert("machine".into(), Value::String(s.target.clone()));
                            item.insert("directory".into(), Value::String(s.session.root_dir.clone()));
                            item.insert("status".into(), json!(s.session.status));
                            item.insert("activity".into(), json!(s.session.activity.state));
                            item.insert("runningIn".into(), json!(s.session.driver));
                            item.insert("delivery".into(), json!(s.session.delivery));
                            if let Some(ref model) = s.session.config.launch.model {
                                item.insert("model".into(), Value::String(model.clone()));
                            }
                            if !s.session.config.launch.args.is_empty() {
                                item.insert(
                                    "args".into(),
                                    Value::String(s.session.config.launch.args.clone()),
                                );
                            }
                            if let Some(ref conv) = s.session.conversation {
                                item.insert("conversation".into(), Value::String(conv.clone()));
                            }
                            Value::Object(item)
                        })
                        .collect()
                };
                let channels: Vec<String> = if let Some(c) = caller_ref {
                    self.store
                        .list_channels(&acct.user_id)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|ch| {
                            ch.members.iter().any(|m| {
                                m.target_id == c.target_id && m.session_id == c.session_id
                            })
                        })
                        .map(|ch| format!("#{}", ch.name))
                        .collect()
                } else {
                    Vec::new()
                };
                return Ok(json!({ "sessions": sessions_out, "channels": channels }));
            }
            _ => {}
        }

        let Some(caller_ref) = caller_ref else {
            return Err("This tool requires a managed Outpost session.".into());
        };
        let sender = acct.find_session(caller_ref);

        match tool {
            "list_session_options" => {
                Box::pin(self.agent_list_session_options(owner, &acct, caller_ref, &obj)).await
            }
            "message_session" => {
                let message = obj
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Write a message.")?;
                if message.len() > CHAT_MAX_TEXT {
                    return Err("The message is too long.".into());
                }
                let recipient = self.resolve_named_session(
                    &acct,
                    obj.get("session").and_then(Value::as_str),
                )?;
                if recipient.target_id == caller_ref.target_id
                    && recipient.session.id == caller_ref.session_id
                {
                    return Err("That is this session.".into());
                }
                if !self.allow_rate(&self.sends_rate, caller_ref, 60_000, CHAT_SENDS_PER_MINUTE, true) {
                    return Err("Too many messages this minute. Wait, or report back to the user.".into());
                }
                let (thread_id, hop) = self.next_thread(&acct, caller_ref).await?;
                self.send_session_message(
                    &acct,
                    caller_ref,
                    sender.as_ref(),
                    &SessionRef {
                        target_id: recipient.target_id.clone(),
                        session_id: recipient.session.id.clone(),
                    },
                    thread_id,
                    hop,
                    message,
                )
                .await
                .map_err(|e| e.message)?;
                let via_terminal = recipient.session.driver == Some(DriverKind::Terminal)
                    || (recipient.session.driver.is_none()
                        && recipient.session.tool.supports_terminal());
                let note = if via_terminal && recipient.session.delivery == DeliveryMode::Manual {
                    "That session takes messages when its user delivers them. The reply arrives here as a new message."
                } else {
                    "The reply arrives here later as a new message."
                };
                Ok(json!({
                    "sent": true,
                    "to": format!("@{}", recipient.handle),
                    "note": note,
                }))
            }
            "read_session" => Box::pin(self.agent_read_session(owner, &acct, &obj)).await,
            "start_session" => {
                Box::pin(self.agent_start_session(owner, &acct, caller_ref, sender.as_ref(), &obj))
                    .await
            }
            "update_session" => {
                Box::pin(self.agent_update_session(owner, &acct, caller_ref, &obj)).await
            }
            "stop_session" => {
                Box::pin(self.agent_stop_session(owner, &acct, caller_ref, &obj)).await
            }
            "new_conversation" => {
                Box::pin(self.agent_new_conversation(owner, &acct, caller_ref, &obj)).await
            }
            "delete_session" => {
                Box::pin(self.agent_delete_session(owner, &acct, caller_ref, &obj)).await
            }
            "post_to_channel" => {
                let message = obj
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Write a message.")?;
                if message.len() > CHAT_MAX_TEXT {
                    return Err("The message is too long.".into());
                }
                let raw_name = obj
                    .get("channel")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .trim_start_matches('#')
                    .to_ascii_lowercase();
                let channels = self
                    .store
                    .list_channels(&acct.user_id)
                    .await
                    .map_err(|e| e.message)?;
                let channel = channels.into_iter().find(|ch| {
                    ch.name.to_ascii_lowercase() == raw_name
                        && ch.members.iter().any(|m| {
                            m.target_id == caller_ref.target_id
                                && m.session_id == caller_ref.session_id
                        })
                });
                let Some(channel) = channel else {
                    return Err(format!(
                        "This session is not in #{}. list_sessions shows its channels.",
                        if raw_name.is_empty() { "?" } else { &raw_name }
                    ));
                };
                let member = channel
                    .members
                    .iter()
                    .find(|m| {
                        m.target_id == caller_ref.target_id
                            && m.session_id == caller_ref.session_id
                    })
                    .cloned()
                    .unwrap();
                if !self.allow_rate(&self.sends_rate, caller_ref, 60_000, CHAT_SENDS_PER_MINUTE, true) {
                    return Err("Too many messages this minute. Wait, or report back to the user.".into());
                }
                let origin = self.running_origin(&acct, caller_ref).await;
                let running_source = self
                    .store
                    .active_deliveries(&acct.user_id)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .find(|d| {
                        not_stopped(d)
                            && matches!(&d.source, DeliverySource::Channel { channel_id, .. } if channel_id == &channel.id)
                            && delivery_ref(d).key() == caller_ref.key()
                    })
                    .and_then(|d| match d.source {
                        DeliverySource::Channel { root, hop, .. } => Some((root, hop)),
                        _ => None,
                    });
                let id = Uuid::new_v4().to_string();
                let known: Vec<String> = channel.members.iter().map(|m| m.handle.clone()).collect();
                let found = parse_mentions(message, &known);
                let mentions = if found.everyone { known } else { found.handles };
                let (root, hop) = match running_source {
                    Some((r, h)) => (r, h + 1),
                    None => (id.clone(), if origin.is_some() { 1 } else { 0 }),
                };
                let msg = ChannelMessage {
                    id,
                    channel_id: channel.id.clone(),
                    at: now_iso(),
                    author: MessageAuthor::Session {
                        target_id: member.target_id.clone(),
                        session_id: member.session_id.clone(),
                        name: member.name.clone(),
                        handle: member.handle.clone(),
                    },
                    text: message.trim().to_owned(),
                    mentions,
                    root,
                    hop,
                    turn: None,
                    key: None,
                    files: Vec::new(),
                };
                self.store
                    .append_message_dedup(&msg)
                    .await
                    .map_err(|e| e.message)?;
                acct.broadcast(ChatServerMessage::Message { message: msg.clone() });
                self.route_channel_message(&acct, &channel, &msg, Some(caller_ref))
                    .await;
                Ok(json!({ "posted": true, "channel": format!("#{}", channel.name) }))
            }
            "fetch_file" => {
                let src_sess = self.resolve_named_session(
                    &acct,
                    obj.get("session").and_then(Value::as_str),
                )?;
                let wanted = obj
                    .get("file")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("Name the file or give its ID.")?;
                let src_ctx = resolve_target(
                    &self.deployment,
                    &self.machines,
                    self.multiplex_dir.clone(),
                    owner,
                    &src_sess.target_id,
                )
                .await
                .map_err(|e| e.message)?;
                let files = self
                    .files_client
                    .list(&src_ctx, &src_sess.session.id, None)
                    .await
                    .map_err(|e| e.message)?;
                let file = files
                    .iter()
                    .find(|f| f.id == wanted)
                    .or_else(|| files.iter().rev().find(|f| f.name == wanted))
                    .cloned();
                let Some(file) = file else {
                    let names = files
                        .iter()
                        .map(|f| f.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    return Err(format!(
                        "@{} has no file {wanted}. Its files: {}.",
                        src_sess.handle,
                        if names.is_empty() { "none" } else { &names }
                    ));
                };
                let (meta, stream) = self
                    .files_client
                    .open_read_stream(&src_ctx, &src_sess.session.id, &file.id, None)
                    .await
                    .map_err(|e| e.message)?;
                let dest_ctx = resolve_target(
                    &self.deployment,
                    &self.machines,
                    self.multiplex_dir.clone(),
                    owner,
                    &caller_ref.target_id,
                )
                .await
                .map_err(|e| e.message)?;
                let stored = self
                    .files_client
                    .receive_stream(
                        &dest_ctx,
                        &caller_ref.session_id,
                        &file.name,
                        meta.size,
                        stream,
                        None,
                    )
                    .await
                    .map_err(|e| e.message)?;
                Ok(json!({
                    "stored": true,
                    "file": stored,
                    "from": format!("@{}", src_sess.handle),
                }))
            }
            "schedule_task" => {
                let name = obj
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && s.chars().count() <= 80)
                    .ok_or("Name the schedule in one line of at most 80 characters.")?
                    .to_owned();
                let message = obj
                    .get("message")
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Write the message to send.")?
                    .to_owned();
                if message.len() > CHAT_MAX_SCHEDULE_PROMPT {
                    return Err("The message is too long.".into());
                }
                let when = parse_agent_schedule_when(&obj)?;
                if !self.allow_rate(&self.sends_rate, caller_ref, 60_000, CHAT_SENDS_PER_MINUTE, true) {
                    return Err("Too many messages this minute. Wait, or report back to the user.".into());
                }
                let sched = self
                    .save_schedule_inner(
                        &acct,
                        ScheduleInput {
                            id: None,
                            name,
                            target_id: caller_ref.target_id.clone(),
                            session_id: caller_ref.session_id.clone(),
                            prompt: message,
                            when,
                            enabled: true,
                        },
                        ScheduleCreator::Session,
                    )
                    .await
                    .map_err(|e| e.message)?;
                let mut out = schedule_agent_view(&sched);
                if let Some(m) = out.as_object_mut() {
                    m.insert("scheduled".into(), Value::Bool(true));
                    m.insert("now".into(), Value::String(now_iso()));
                    m.insert(
                        "note".into(),
                        Value::String(
                            "Outpost sends the message to this session then, as a new turn. The user sees it under Schedules in Chat.".into(),
                        ),
                    );
                }
                Ok(out)
            }
            "list_schedules" => {
                let (list, _) = self
                    .store
                    .list_schedules(&acct.user_id)
                    .await
                    .map_err(|e| e.message)?;
                let mine: Vec<Value> = list
                    .iter()
                    .filter(|s| {
                        s.target_id == caller_ref.target_id && s.session_id == caller_ref.session_id
                    })
                    .map(schedule_agent_view)
                    .collect();
                Ok(json!({ "now": now_iso(), "schedules": mine }))
            }
            "cancel_schedule" => {
                let wanted = obj
                    .get("schedule")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("Name the schedule or give its ID.")?;
                let (list, _) = self
                    .store
                    .list_schedules(&acct.user_id)
                    .await
                    .map_err(|e| e.message)?;
                let mine: Vec<Schedule> = list
                    .into_iter()
                    .filter(|s| {
                        s.target_id == caller_ref.target_id && s.session_id == caller_ref.session_id
                    })
                    .collect();
                let named: Vec<&Schedule> = mine
                    .iter()
                    .filter(|s| s.name.eq_ignore_ascii_case(wanted))
                    .collect();
                let found = mine
                    .iter()
                    .find(|s| s.id == wanted)
                    .or_else(|| if named.len() == 1 { Some(named[0]) } else { None })
                    .cloned();
                let Some(found) = found else {
                    return Err(if !named.is_empty() {
                        format!("Several schedules are named {wanted}; use an ID from list_schedules.")
                    } else {
                        format!("This session has no schedule {wanted}. list_schedules shows them.")
                    });
                };
                if found.created_by != ScheduleCreator::Session {
                    return Err(format!(
                        "The user set up {}. Ask them to change it in Chat.",
                        found.name
                    ));
                }
                self.remove_schedule_inner(&acct, &found.id, ScheduleCreator::Session)
                    .await
                    .map_err(|e| e.message)?;
                Ok(json!({ "cancelled": true, "id": found.id, "name": found.name }))
            }
            "alert_user" => {
                let raw_style = obj
                    .get("style")
                    .and_then(Value::as_str)
                    .ok_or("Specify style: incident, approval, warning, or spotlight.")?;
                let style = UrgentAlertStyle::parse(raw_style)
                    .ok_or("style must be one of: incident, approval, warning, or spotlight.")?;
                let title: String = obj
                    .get("title")
                    .and_then(Value::as_str)
                    .map(|s| {
                        s.chars()
                            .map(|c| if c == '\r' || c == '\n' || c == '\t' { ' ' } else { c })
                            .filter(|c| !c.is_control())
                            .collect::<String>()
                    })
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .ok_or("Give a short title for the alert.")?;
                if title.chars().count() > MAX_URGENT_ALERT_TITLE_CHARS {
                    return Err(format!(
                        "Alert title must be at most {MAX_URGENT_ALERT_TITLE_CHARS} characters."
                    ));
                }
                let message: String = obj
                    .get("message")
                    .and_then(Value::as_str)
                    .map(|s| {
                        s.chars()
                            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
                            .collect::<String>()
                    })
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
                    .ok_or("Give a message explaining what needs immediate attention.")?;
                if message.chars().count() > MAX_URGENT_ALERT_MESSAGE_CHARS {
                    return Err(format!(
                        "Alert message must be at most {MAX_URGENT_ALERT_MESSAGE_CHARS} characters."
                    ));
                }
                let url = match obj.get("url") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(raw)) => {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            None
                        } else if !outpost_protocol::validate::is_valid_http_url(
                            trimmed,
                            MAX_URGENT_ALERT_URL_BYTES,
                        ) {
                            return Err("url must be a valid http:// or https:// URL.".into());
                        } else {
                            Some(trimmed.to_owned())
                        }
                    }
                    Some(_) => return Err("url must be an http:// or https:// string.".into()),
                };
                let action_label = match obj.get("action_label") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(raw)) => {
                        let cleaned: String = raw
                            .chars()
                            .map(|c| if c == '\r' || c == '\n' || c == '\t' { ' ' } else { c })
                            .filter(|c| !c.is_control())
                            .collect();
                        let trimmed = cleaned.trim();
                        if trimmed.is_empty() {
                            None
                        } else if trimmed.chars().count() > MAX_URGENT_ALERT_ACTION_LABEL_CHARS {
                            return Err(format!(
                                "action_label must be at most {MAX_URGENT_ALERT_ACTION_LABEL_CHARS} characters."
                            ));
                        } else {
                            Some(trimmed.to_owned())
                        }
                    }
                    Some(_) => return Err("action_label must be a string.".into()),
                };
                let badge = match obj.get("badge") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(raw)) => {
                        let cleaned: String = raw
                            .chars()
                            .map(|c| if c == '\r' || c == '\n' || c == '\t' { ' ' } else { c })
                            .filter(|c| !c.is_control())
                            .collect();
                        let trimmed = cleaned.trim();
                        if trimmed.is_empty() {
                            None
                        } else if trimmed.chars().count() > MAX_URGENT_ALERT_BADGE_CHARS {
                            return Err(format!(
                                "badge must be at most {MAX_URGENT_ALERT_BADGE_CHARS} characters."
                            ));
                        } else {
                            Some(trimmed.to_owned())
                        }
                    }
                    Some(_) => return Err("badge must be a string.".into()),
                };
                if !self.allow_rate(&self.alerts_rate, caller_ref, 600_000, 4, true) {
                    return Err(
                        "Rate limit reached: at most 4 urgent alerts per 10 minutes per session."
                            .into(),
                    );
                }
                let (target_name, session_name) = {
                    let g = acct.inner.lock();
                    let tname = g
                        .targets
                        .iter()
                        .find(|t| t.id == caller_ref.target_id)
                        .map(|t| t.name.clone())
                        .or_else(|| sender.as_ref().map(|s| s.target.clone()))
                        .unwrap_or_else(|| caller_ref.target_id.clone());
                    let sname = sender
                        .as_ref()
                        .map(|s| s.session.name.clone())
                        .unwrap_or_else(|| caller_ref.session_id.clone());
                    (tname, sname)
                };
                let level = match style {
                    UrgentAlertStyle::Incident => LogLevel::Error,
                    UrgentAlertStyle::Approval | UrgentAlertStyle::Warning => LogLevel::Warning,
                    UrgentAlertStyle::Spotlight => LogLevel::Info,
                };
                let mut input = LogInput::info(
                    LogKind::Agent,
                    "alert",
                    format!("[{}] {title}: {message}", style.label()),
                )
                .level(level)
                .machine(caller_ref.target_id.clone(), target_name)
                .session(caller_ref.session_id.clone(), session_name)
                .detail("style", LogDetailValue::String(style.as_str().to_owned()))
                .detail("title", LogDetailValue::String(title.clone()))
                .detail("message", LogDetailValue::String(message.clone()));
                if let Some(ref b) = badge {
                    input = input.detail("badge", LogDetailValue::String(b.clone()));
                }
                if let Some(ref u) = url {
                    input = input.detail("url", LogDetailValue::String(u.clone()));
                    if let Some(ref lbl) = action_label {
                        input = input.detail("actionLabel", LogDetailValue::String(lbl.clone()));
                    }
                }
                let ev = self
                    .activity
                    .record_sync(&acct.owner(), input)
                    .await
                    .map_err(|e| e.message)?;
                Ok(json!({
                    "alerted": true,
                    "id": ev.id,
                    "style": style.as_str(),
                    "title": title,
                    "at": ev.time,
                }))
            }
            _ => Err("Unknown Outpost tool.".into()),
        }
    }

    async fn agent_list_session_options(
        self: &Arc<Self>,
        owner: &Owner,
        acct: &Arc<AccountState>,
        caller_ref: &SessionRef,
        obj: &Map<String, Value>,
    ) -> Result<Value, String> {
        let target_id = match obj
            .get("machine")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(m) => self.resolve_named_machine(acct, Some(m))?,
            None => caller_ref.target_id.clone(),
        };
        let ctx = resolve_target(
            &self.deployment,
            &self.machines,
            self.multiplex_dir.clone(),
            owner,
            &target_id,
        )
        .await
        .map_err(|e| e.message)?;
        let (opts, templates) = tokio::try_join!(
            build_session_form_options(&self.software, &self.sessions_client, |_| true, &ctx, None),
            self.deployment
                .db
                .list_session_templates(acct.user_id.clone()),
        )
        .map_err(|e| e.message)?;

        let mut out = Map::new();
        out.insert("machine".into(), Value::String(ctx.target.name().to_owned()));
        out.insert("machineId".into(), Value::String(ctx.target.id().to_owned()));
        out.insert("tools".into(), json!(opts.tools));
        out.insert("missing".into(), json!(opts.missing));
        out.insert("providers".into(), json!(opts.providers));
        out.insert("proxies".into(), json!(opts.proxies));
        out.insert(
            "templates".into(),
            json!(templates
                .into_iter()
                .map(|t| json!({
                    "id": t.id,
                    "name": t.name,
                    "description": t.description,
                    "variables": t.variables,
                    "fields": t.fields,
                }))
                .collect::<Vec<_>>()),
        );
        if let Some(prefix) = obj
            .get("directory")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let dirs = self
                .sessions_client
                .directories(&ctx, prefix, None)
                .await
                .map_err(|e| e.message)?;
            out.insert("directories".into(), json!(dirs.directories));
            out.insert("directoriesTruncated".into(), Value::Bool(dirs.truncated));
        }
        Ok(Value::Object(out))
    }

    async fn agent_read_session(
        self: &Arc<Self>,
        owner: &Owner,
        acct: &Arc<AccountState>,
        obj: &Map<String, Value>,
    ) -> Result<Value, String> {
        let count = match present_field(obj, "turns") {
            None => 3usize,
            Some(v) => {
                let n = v.as_u64().ok_or("turns is a whole number from 1 to 10.")?;
                if !(1..=10).contains(&n) {
                    return Err("turns is a whole number from 1 to 10.".into());
                }
                n as usize
            }
        };
        let session =
            self.resolve_named_session(acct, obj.get("session").and_then(Value::as_str))?;
        let (fresh_session, provider_name, proxy_name) = match resolve_target(
            &self.deployment,
            &self.machines,
            self.multiplex_dir.clone(),
            owner,
            &session.target_id,
        )
        .await
        {
            Ok(ctx) => {
                let latest = self
                    .sessions_client
                    .get(&ctx, &session.session.id, None)
                    .await
                    .unwrap_or_else(|_| session.session.clone());
                let (pn, pxn) = self.resolve_launch_labels(&ctx, &latest.config.launch).await;
                (latest, pn, pxn)
            }
            Err(_) => (session.session.clone(), None, None),
        };

        let mut out = Map::new();
        out.insert("session".into(), Value::String(format!("@{}", session.handle)));
        out.insert("id".into(), Value::String(fresh_session.id.clone()));
        out.insert("name".into(), Value::String(fresh_session.name.clone()));
        out.insert("tool".into(), json!(fresh_session.tool));
        out.insert("machine".into(), Value::String(session.target.clone()));
        out.insert("directory".into(), Value::String(fresh_session.root_dir.clone()));
        out.insert("status".into(), json!(fresh_session.status));
        out.insert("delivery".into(), json!(fresh_session.delivery));
        out.insert("revision".into(), json!(fresh_session.config.revision));
        out.insert("runningRevision".into(), json!(fresh_session.running_revision));
        out.insert("conversation".into(), json!(fresh_session.conversation));
        out.insert("conversations".into(), json!(fresh_session.conversations));
        out.insert(
            "config".into(),
            session_config_json(
                &fresh_session,
                provider_name.as_deref(),
                proxy_name.as_deref(),
            ),
        );
        out.insert(
            "startCommand".into(),
            Value::String(session_start_command(&fresh_session)),
        );

        let Some(link) = self.view_session_link(acct, &session).await? else {
            out.insert("running".into(), Value::Bool(false));
            out.insert(
                "note".into(),
                Value::String(format!(
                    "@{} is stopped. Its earlier conversations are in search_history and read_context with sessionId {}.",
                    session.handle, fresh_session.id
                )),
            );
            return Ok(Value::Object(out));
        };
        let entries = link.journal_entries();
        let act = link
            .info()
            .map(|i| i.activity.state)
            .unwrap_or(fresh_session.activity.state);
        let dig = digest_journal(&entries, count);
        out.insert("running".into(), Value::Bool(true));
        out.insert("activity".into(), json!(act));
        out.insert("runningIn".into(), json!(fresh_session.driver));
        if let Some(dmap) = dig.as_object() {
            for (k, v) in dmap {
                out.insert(k.clone(), v.clone());
            }
        }
        Ok(Value::Object(out))
    }

    async fn agent_start_session(
        self: &Arc<Self>,
        owner: &Owner,
        acct: &Arc<AccountState>,
        caller_ref: &SessionRef,
        sender: Option<&ChatSession>,
        obj: &Map<String, Value>,
    ) -> Result<Value, String> {
        let message = match present_field(obj, "message") {
            None => None,
            Some(Value::String(s)) if s.trim().is_empty() => None,
            Some(Value::String(s)) => {
                if s.len() > CHAT_MAX_TEXT {
                    return Err("The message is too long.".into());
                }
                Some(s.as_str())
            }
            Some(_) => return Err("message must be a string.".into()),
        };

        let fork_from_raw = obj
            .get("fork_from")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let copy_from_raw = obj
            .get("copy_from")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let fork_branch = obj
            .get("fork_branch")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        if fork_from_raw.is_some() && copy_from_raw.is_some() {
            return Err("Specify at most one of fork_from or copy_from.".into());
        }
        if fork_branch.is_some() && fork_from_raw.is_none() {
            return Err("fork_branch requires fork_from.".into());
        }

        let rendered_template = if let Some(tmpl_raw) = obj
            .get("template")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let tmpl = self.resolve_template(&acct.user_id, tmpl_raw).await?;
            let vars = match present_field(obj, "template_variables") {
                None => BTreeMap::new(),
                Some(v) => parse_string_map(v, "template_variables")?,
            };
            let missing: Vec<&str> = tmpl
                .variables
                .iter()
                .filter(|v| !vars.contains_key(v.as_str()))
                .map(String::as_str)
                .collect();
            if !missing.is_empty() {
                return Err(format!(
                    "Template '{}' requires template_variables: {}.",
                    tmpl.name,
                    missing.join(", ")
                ));
            }
            Some(render_template_fields(&tmpl.fields, &vars))
        } else {
            None
        };

        let fork_chat = match fork_from_raw {
            Some(raw) => Some(self.resolve_named_session(acct, Some(raw))?),
            None => None,
        };
        let copy_chat = match copy_from_raw {
            Some(raw) => Some(self.resolve_named_session(acct, Some(raw))?),
            None => None,
        };

        let target_id = if let Some(m) = obj
            .get("machine")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.resolve_named_machine(acct, Some(m))?
        } else if let Some(ref f) = fork_chat {
            f.target_id.clone()
        } else if let Some(tid) = rendered_template
            .as_ref()
            .and_then(|t| t.target_id.as_deref())
        {
            self.resolve_named_machine(acct, Some(tid))?
        } else {
            caller_ref.target_id.clone()
        };

        if let Some(ref f) = fork_chat
            && f.target_id != target_id
        {
            return Err(
                "fork_from must be a session on the target machine; use copy_from to copy settings from another machine."
                    .into(),
            );
        }

        let ctx = resolve_target(
            &self.deployment,
            &self.machines,
            self.multiplex_dir.clone(),
            owner,
            &target_id,
        )
        .await
        .map_err(|e| e.message)?;

        let fork_source: Option<Session> = if let Some(ref f) = fork_chat {
            Some(
                self.sessions_client
                    .get(&ctx, &f.session.id, None)
                    .await
                    .map_err(|e| e.message)?,
            )
        } else {
            None
        };
        let copy_source: Option<(String, Session)> = if let Some(ref c) = copy_chat {
            let c_ctx = if c.target_id == target_id {
                ctx.clone()
            } else {
                resolve_target(
                    &self.deployment,
                    &self.machines,
                    self.multiplex_dir.clone(),
                    owner,
                    &c.target_id,
                )
                .await
                .map_err(|e| e.message)?
            };
            let s = self
                .sessions_client
                .get(&c_ctx, &c.session.id, None)
                .await
                .map_err(|e| e.message)?;
            Some((c.target_id.clone(), s))
        } else {
            None
        };

        let mut launch = LaunchSettings::default();
        let mut base_tool: Option<HarnessId> = None;
        if let Some(ref src) = fork_source {
            launch = src.config.launch.clone();
            base_tool = Some(src.tool);
        } else if let Some((ref src_target, ref src)) = copy_source {
            launch = src.config.launch.clone();
            if src_target != &target_id {
                launch.provider = None;
                launch.proxy = None;
            }
            base_tool = Some(src.tool);
        }

        if let Some(ref tmpl) = rendered_template {
            if let Some(t) = tmpl.tool {
                base_tool = Some(t);
            }
            if !tmpl.instructions.trim().is_empty() {
                launch.instructions = Some(tmpl.instructions.clone());
            }
            if !tmpl.model.trim().is_empty() {
                launch.model = Some(tmpl.model.trim().to_owned());
            }
            if !tmpl.context_window.trim().is_empty() {
                launch.context_window = parse_opt_context_window(&tmpl.context_window)
                    .map_err(|e| format!("Invalid template context_window: {}", e.message))?;
            }
            if !tmpl.reasoning_effort.trim().is_empty() {
                launch.reasoning_effort = parse_opt_reasoning_effort(&tmpl.reasoning_effort)
                    .map_err(|e| format!("Invalid template reasoning_effort: {}", e.message))?;
            }
            if !tmpl.mode.trim().is_empty() {
                launch.mode = Some(tmpl.mode.trim().to_owned());
            }
            if !tmpl.args.trim().is_empty() {
                launch.args = tmpl.args.clone();
            }
            for row in &tmpl.env {
                let k = row.name.trim();
                if !k.is_empty() {
                    launch.env.insert(k.to_owned(), row.value.clone());
                }
            }
            if !tmpl.mcp_servers.trim().is_empty() {
                let parsed: BTreeMap<String, McpServer> =
                    serde_json::from_str(&tmpl.mcp_servers)
                        .map_err(|e| format!("Invalid mcpServers JSON in template: {e}"))?;
                for (k, v) in parsed {
                    launch.mcp_servers.insert(k, v);
                }
            }
            let same_template_target = tmpl.target_id.is_none()
                || tmpl.target_id.as_deref() == Some(target_id.as_str());
            if same_template_target {
                if let Some(ref p) = tmpl.provider {
                    launch.provider = Some(p.clone());
                }
                if let Some(ref p) = tmpl.proxy {
                    launch.proxy = Some(p.clone());
                }
            }
        }

        if let Some(v) = present_field(obj, "instructions") {
            launch.instructions = parse_opt_string_clearable(v, "instructions", false)?;
        }
        if let Some(v) = present_field(obj, "model") {
            launch.model = parse_opt_string_clearable(v, "model", true)?;
        }
        if let Some(v) = present_field(obj, "context_window") {
            launch.context_window = parse_opt_context_window_value(v)?;
        }
        if let Some(v) = present_field(obj, "reasoning_effort") {
            launch.reasoning_effort =
                match parse_opt_string_clearable(v, "reasoning_effort", true)? {
                    None => None,
                    Some(raw) => parse_opt_reasoning_effort(&raw).map_err(|e| e.message)?,
                };
        }
        if let Some(v) = present_field(obj, "mode") {
            launch.mode = parse_opt_string_clearable(v, "mode", true)?;
        }
        if let Some(v) = present_field(obj, "args") {
            launch.args = v
                .as_str()
                .ok_or("args must be a string.")?
                .to_owned();
        }
        if let Some(v) = present_field(obj, "env") {
            let extra = parse_string_map(v, "env")?;
            for (k, val) in extra {
                launch.env.insert(k, val);
            }
        }
        if let Some(v) = present_field(obj, "mcp_servers") {
            let extra = parse_mcp_servers_value(v)?;
            for (k, srv) in extra {
                launch.mcp_servers.insert(k, srv);
            }
        }
        if let Some(v) = present_field(obj, "provider") {
            launch.provider = match parse_opt_string_clearable(v, "provider", true)? {
                None => None,
                Some(raw) => Some(self.resolve_provider_ref(&ctx, &raw).await?),
            };
        }
        if let Some(v) = present_field(obj, "proxy") {
            launch.proxy = match parse_opt_string_clearable(v, "proxy", true)? {
                None => None,
                Some(raw) => Some(self.resolve_proxy_ref(&ctx, &raw).await?),
            };
        }

        let delivery = match present_field(obj, "delivery") {
            None => None,
            Some(v) => Some(parse_delivery_mode(v)?),
        };

        let harness: HarnessId = match present_field(obj, "tool") {
            Some(v) => parse_harness_value(v)?,
            None => base_tool
                .or_else(|| sender.map(|s| s.session.tool))
                .ok_or("Specify tool.")?,
        };

        let root_dir = if let Some(d) = obj
            .get("directory")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            d.to_owned()
        } else if let (Some(src), Some(branch)) = (fork_source.as_ref(), fork_branch.as_deref()) {
            worktree_path(&src.root_dir, branch)
        } else if let Some(d) = rendered_template
            .as_ref()
            .map(|t| t.root_dir.trim())
            .filter(|s| !s.is_empty())
        {
            d.to_owned()
        } else if let Some(ref src) = fork_source {
            src.root_dir.clone()
        } else if let Some((ref src_target, ref src)) = copy_source
            && src_target == &target_id
        {
            src.root_dir.clone()
        } else if target_id == caller_ref.target_id {
            sender
                .map(|s| s.session.root_dir.clone())
                .ok_or("Give the directory on that machine.")?
        } else {
            return Err("Give the directory on that machine.".into());
        };

        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                rendered_template
                    .as_ref()
                    .map(|t| t.session_name.trim())
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            })
            .ok_or("Name the session.")?;

        let mut input = SessionInput {
            name,
            root_dir,
            tool: harness,
            create_directory: obj.get("create_directory").and_then(Value::as_bool),
            instructions: launch.instructions,
            model: launch.model,
            context_window: launch.context_window,
            reasoning_effort: launch.reasoning_effort,
            mode: launch.mode,
            mcp_servers: (!launch.mcp_servers.is_empty()).then_some(launch.mcp_servers),
            args: (!launch.args.is_empty()).then_some(launch.args),
            env: (!launch.env.is_empty()).then_some(launch.env),
            proxy: launch.proxy,
            provider: launch.provider,
            fork: fork_source.as_ref().map(|src| ForkInput {
                session: src.id.clone(),
                branch: fork_branch.clone(),
            }),
        };
        if input.create_directory != Some(true) {
            input.create_directory = None;
        }
        input
            .validate()
            .map_err(|e| format!("The session settings are not valid: {}", e.message))?;

        if !self.allow_rate(
            &self.starts_rate,
            caller_ref,
            3_600_000,
            CHAT_SESSION_STARTS_PER_HOUR,
            false,
        ) {
            return Err(format!(
                "This session started {CHAT_SESSION_STARTS_PER_HOUR} sessions in the last hour. Message an existing one instead."
            ));
        }
        if message.is_some()
            && !self.allow_rate(&self.sends_rate, caller_ref, 60_000, CHAT_SENDS_PER_MINUTE, false)
        {
            return Err("Too many messages this minute. Wait, or report back to the user.".into());
        }
        let mut created = self
            .sessions_client
            .create(&ctx, &input, None)
            .await
            .map_err(|e| e.message)?;
        if delivery == Some(DeliveryMode::Manual) {
            let upd = SessionUpdate {
                revision: created.config.revision,
                delivery: Patch::Set(DeliveryMode::Manual),
                ..Default::default()
            };
            created = self
                .sessions_client
                .update(&ctx, &created.id, &upd)
                .await
                .map_err(|e| e.message)?;
        }
        let by = sender
            .map(|s| format!("@{}", s.handle))
            .unwrap_or_else(|| "a session".into());
        log_session_created(
            &self.activity,
            &ctx,
            &created,
            fork_source.as_ref(),
            fork_branch.as_deref(),
            Some(&by),
        );
        self.allow_rate(
            &self.starts_rate,
            caller_ref,
            3_600_000,
            CHAT_SESSION_STARTS_PER_HOUR,
            true,
        );
        let _ = self.refresh(acct).await;
        let created_ref = SessionRef {
            target_id: target_id.clone(),
            session_id: created.id.clone(),
        };
        let created_view = acct.find_session(&created_ref);
        let (started, note) = if let Some(msg) = message {
            self.allow_rate(&self.sends_rate, caller_ref, 60_000, CHAT_SENDS_PER_MINUTE, true);
            let (thread_id, hop) = self.next_thread(acct, caller_ref).await?;
            self.send_session_message(
                acct,
                caller_ref,
                sender,
                &created_ref,
                thread_id,
                hop,
                msg,
            )
            .await
            .map_err(|e| e.message)?;
            let n = if created.delivery == DeliveryMode::Manual && created.tool.supports_terminal()
            {
                "Session created in manual delivery mode; the first message is queued until the user delivers it."
            } else if created.tool.supports_terminal() {
                "It works on the message in its own terminal, and its reply arrives here later as a new message. Follow it with read_session; the user sees it with their other sessions."
            } else {
                "It works on the message in its own chat, and its reply arrives here later as a new message. Follow it with read_session; the user sees it with their other sessions."
            };
            (true, n)
        } else {
            (
                false,
                "Session created without an initial message. Send it a task with message_session or let the user open it.",
            )
        };
        let (pn, pxn) = self.resolve_launch_labels(&ctx, &created.config.launch).await;
        Ok(json!({
            "created": true,
            "started": started,
            "session": created_view.as_ref().map(|s| format!("@{}", s.handle)).unwrap_or_else(|| created.name.clone()),
            "id": created.id,
            "name": created.name,
            "tool": created.tool,
            "machine": acct.machine_name(&target_id),
            "directory": created.root_dir,
            "delivery": created.delivery,
            "conversation": created.conversation,
            "config": session_config_json(&created, pn.as_deref(), pxn.as_deref()),
            "startCommand": session_start_command(&created),
            "note": note,
        }))
    }

    async fn agent_update_session(
        self: &Arc<Self>,
        owner: &Owner,
        acct: &Arc<AccountState>,
        caller_ref: &SessionRef,
        obj: &Map<String, Value>,
    ) -> Result<Value, String> {
        let target = self.resolve_named_session(acct, obj.get("session").and_then(Value::as_str))?;
        let is_self = target.target_id == caller_ref.target_id
            && target.session.id == caller_ref.session_id;
        let restart = obj.get("restart").and_then(Value::as_bool).unwrap_or(false);
        if restart && is_self {
            return Err(
                "Cannot restart this session from itself; omit restart to save settings for its next restart."
                    .into(),
            );
        }
        let reclaim = obj.get("reclaim").and_then(Value::as_bool).unwrap_or(false);

        let ctx = resolve_target(
            &self.deployment,
            &self.machines,
            self.multiplex_dir.clone(),
            owner,
            &target.target_id,
        )
        .await
        .map_err(|e| e.message)?;
        let current = self
            .sessions_client
            .get(&ctx, &target.session.id, None)
            .await
            .map_err(|e| e.message)?;

        let mut update = SessionUpdate {
            revision: current.config.revision,
            ..Default::default()
        };
        if let Some(v) = present_field(obj, "name") {
            let s = v
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("name must be a non-empty string.")?;
            update.name = Patch::Set(s.to_owned());
        }
        if let Some(v) = present_field(obj, "tool") {
            update.tool = Patch::Set(parse_harness_value(v)?);
        }
        if let Some(v) = present_field(obj, "directory") {
            let s = v
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("directory must be a non-empty string.")?;
            update.root_dir = Patch::Set(s.to_owned());
        }
        if let Some(v) = present_field(obj, "delivery") {
            update.delivery = Patch::Set(parse_delivery_mode(v)?);
        }
        if let Some(v) = present_field(obj, "instructions") {
            update.instructions = Patch::Set(parse_opt_string_clearable(v, "instructions", false)?);
        }
        if let Some(v) = present_field(obj, "model") {
            update.model = Patch::Set(parse_opt_string_clearable(v, "model", true)?);
        }
        if let Some(v) = present_field(obj, "context_window") {
            update.context_window = Patch::Set(parse_opt_context_window_value(v)?);
        }
        if let Some(v) = present_field(obj, "reasoning_effort") {
            let parsed = match parse_opt_string_clearable(v, "reasoning_effort", true)? {
                None => None,
                Some(raw) => parse_opt_reasoning_effort(&raw).map_err(|e| e.message)?,
            };
            update.reasoning_effort = Patch::Set(parsed);
        }
        if let Some(v) = present_field(obj, "mode") {
            update.mode = Patch::Set(parse_opt_string_clearable(v, "mode", true)?);
        }
        if let Some(v) = present_field(obj, "args") {
            let s = v
                .as_str()
                .ok_or("args must be a string.")?
                .to_owned();
            update.args = Patch::Set(s);
        }
        if let Some(v) = present_field(obj, "env") {
            update.env = Patch::Set(parse_string_map(v, "env")?);
        }
        if let Some(v) = present_field(obj, "mcp_servers") {
            update.mcp_servers = Patch::Set(parse_mcp_servers_value(v)?);
        }
        if let Some(v) = present_field(obj, "provider") {
            let resolved = match parse_opt_string_clearable(v, "provider", true)? {
                None => None,
                Some(raw) => Some(self.resolve_provider_ref(&ctx, &raw).await?),
            };
            update.provider = Patch::Set(resolved);
        }
        if let Some(v) = present_field(obj, "proxy") {
            let resolved = match parse_opt_string_clearable(v, "proxy", true)? {
                None => None,
                Some(raw) => Some(self.resolve_proxy_ref(&ctx, &raw).await?),
            };
            update.proxy = Patch::Set(resolved);
        }

        let mut reclaim_conversation: Option<String> = None;
        if let Some(v) = present_field(obj, "conversation") {
            let parsed = parse_opt_string_clearable(v, "conversation", true)?;
            if reclaim {
                let Some(conv) = parsed else {
                    return Err("reclaim requires a non-empty conversation ID.".into());
                };
                reclaim_conversation = Some(conv);
            } else {
                update.conversation = Patch::Set(parsed);
            }
        } else if reclaim {
            return Err("reclaim requires conversation.".into());
        }

        if !update.has_changes() && reclaim_conversation.is_none() {
            return Err("Specify at least one field to update.".into());
        }
        if update.has_changes() {
            update
                .validate()
                .map_err(|e| format!("Invalid session update: {}", e.message))?;
        }

        let mut updated = current;
        if update.has_changes() {
            updated = self
                .sessions_client
                .update(&ctx, &target.session.id, &update)
                .await
                .map_err(|e| e.message)?;
            let changes = describe_session_changes(&update);
            if !changes.is_empty() {
                let joined = changes.join(", ");
                self.activity.record(
                    owner,
                    LogInput::info(
                        LogKind::Session,
                        "edited",
                        format!("{} was edited: {joined}", updated.name),
                    )
                    .machine(ctx.target.id(), ctx.target.name())
                    .session(&updated.id, &updated.name)
                    .detail("changed", LogDetailValue::String(joined)),
                );
            }
        }

        let mut restarted = false;
        if restart {
            updated = self
                .sessions_client
                .terminate(&ctx, &target.session.id)
                .await
                .map_err(|e| e.message)?;
            self.broker
                .close_target(owner, &target.target_id, Some(&target.session.id));
            self.activity.record(
                owner,
                LogInput::info(
                    LogKind::Session,
                    "terminated",
                    format!("{} was stopped to apply updated settings", updated.name),
                )
                .machine(ctx.target.id(), ctx.target.name())
                .session(&updated.id, &updated.name),
            );
            restarted = true;
        }

        if let Some(conv) = reclaim_conversation {
            updated = self
                .sessions_client
                .switch(&ctx, &target.session.id, &conv, true)
                .await
                .map_err(|e| e.message)?;
            self.activity.record(
                owner,
                LogInput::info(
                    LogKind::Session,
                    "resumed",
                    format!("{} will continue an earlier conversation", updated.name),
                )
                .machine(ctx.target.id(), ctx.target.name())
                .session(&updated.id, &updated.name)
                .detail("conversation", LogDetailValue::String(conv))
                .detail("reclaim", LogDetailValue::Bool(true)),
            );
        }

        let _ = self.refresh(acct).await;
        let refreshed_view = acct.find_session(&SessionRef {
            target_id: target.target_id.clone(),
            session_id: updated.id.clone(),
        });
        let restart_required = updated
            .running_revision
            .is_some_and(|r| r != updated.config.revision);
        let (pn, pxn) = self.resolve_launch_labels(&ctx, &updated.config.launch).await;
        let note = if restarted {
            "Settings saved and the running coding tool was stopped. The next message_session or terminal connect will launch with the new settings."
        } else if restart_required {
            "Settings saved, but the session is still running an older revision. Call stop_session (or pass restart: true) so the new launch settings take effect."
        } else {
            "Settings saved."
        };
        Ok(json!({
            "updated": true,
            "restarted": restarted,
            "restartRequired": restart_required,
            "session": refreshed_view.as_ref().map(|s| format!("@{}", s.handle)).unwrap_or_else(|| format!("@{}", target.handle)),
            "id": updated.id,
            "name": updated.name,
            "tool": updated.tool,
            "machine": acct.machine_name(&target.target_id),
            "directory": updated.root_dir,
            "delivery": updated.delivery,
            "revision": updated.config.revision,
            "runningRevision": updated.running_revision,
            "conversation": updated.conversation,
            "config": session_config_json(&updated, pn.as_deref(), pxn.as_deref()),
            "startCommand": session_start_command(&updated),
            "note": note,
        }))
    }

    async fn agent_stop_session(
        self: &Arc<Self>,
        owner: &Owner,
        acct: &Arc<AccountState>,
        caller_ref: &SessionRef,
        obj: &Map<String, Value>,
    ) -> Result<Value, String> {
        let target = self.resolve_named_session(acct, obj.get("session").and_then(Value::as_str))?;
        if target.target_id == caller_ref.target_id && target.session.id == caller_ref.session_id {
            return Err("Cannot stop this session from itself.".into());
        }
        let ctx = resolve_target(
            &self.deployment,
            &self.machines,
            self.multiplex_dir.clone(),
            owner,
            &target.target_id,
        )
        .await
        .map_err(|e| e.message)?;
        let stopped = self
            .sessions_client
            .terminate(&ctx, &target.session.id)
            .await
            .map_err(|e| e.message)?;
        self.broker
            .close_target(owner, &target.target_id, Some(&target.session.id));
        self.activity.record(
            owner,
            LogInput::info(
                LogKind::Session,
                "terminated",
                format!("{} was stopped", stopped.name),
            )
            .machine(ctx.target.id(), ctx.target.name())
            .session(&stopped.id, &stopped.name),
        );
        let _ = self.refresh(acct).await;
        Ok(json!({
            "stopped": true,
            "session": format!("@{}", target.handle),
            "id": stopped.id,
            "name": stopped.name,
            "machine": acct.machine_name(&target.target_id),
            "note": "Coding tool stopped. Configuration and conversation history are preserved; the next message_session or connect will resume it.",
        }))
    }

    async fn agent_new_conversation(
        self: &Arc<Self>,
        owner: &Owner,
        acct: &Arc<AccountState>,
        caller_ref: &SessionRef,
        obj: &Map<String, Value>,
    ) -> Result<Value, String> {
        let target = self.resolve_named_session(acct, obj.get("session").and_then(Value::as_str))?;
        if target.target_id == caller_ref.target_id && target.session.id == caller_ref.session_id {
            return Err("Cannot start a new conversation in this session from itself.".into());
        }
        let target_ref = SessionRef {
            target_id: target.target_id.clone(),
            session_id: target.session.id.clone(),
        };
        let ctx = resolve_target(
            &self.deployment,
            &self.machines,
            self.multiplex_dir.clone(),
            owner,
            &target.target_id,
        )
        .await
        .map_err(|e| e.message)?;

        let live_chat_link = if target.session.driver == Some(DriverKind::Chat) {
            self.links
                .get(&link_key(&acct.user_id, &target_ref))
                .map(|e| e.value().clone())
                .filter(|l| l.state() == LinkState::Live)
        } else {
            None
        };

        let conversation = if let Some(link) = live_chat_link {
            let req_id = Uuid::new_v4().to_string();
            let r = link
                .request(
                    ChatHostRequest::New { id: req_id.clone() },
                    req_id,
                    Duration::from_secs(60),
                    None,
                )
                .await;
            if !r.ok {
                return Err(r
                    .message
                    .unwrap_or_else(|| "Could not start a new conversation.".into()));
            }
            self.sessions_client
                .get(&ctx, &target.session.id, None)
                .await
                .ok()
                .and_then(|s| s.conversation)
        } else {
            let updated = self
                .sessions_client
                .new_conversation(&ctx, &target.session.id)
                .await
                .map_err(|e| e.message)?;
            updated.conversation
        };

        let mut log = LogInput::info(
            LogKind::Session,
            "edited",
            format!("{} started a new conversation", target.session.name),
        )
        .machine(ctx.target.id(), ctx.target.name())
        .session(&target.session.id, &target.session.name);
        if let Some(ref c) = conversation {
            log = log.detail("conversation", LogDetailValue::String(c.clone()));
        }
        self.activity.record(owner, log);
        let _ = self.refresh(acct).await;
        Ok(json!({
            "started": true,
            "session": format!("@{}", target.handle),
            "id": target.session.id,
            "name": target.session.name,
            "machine": acct.machine_name(&target.target_id),
            "conversation": conversation,
            "note": "Started a fresh conversation while keeping the session’s settings. Earlier conversations remain in its history.",
        }))
    }

    async fn agent_delete_session(
        self: &Arc<Self>,
        owner: &Owner,
        acct: &Arc<AccountState>,
        caller_ref: &SessionRef,
        obj: &Map<String, Value>,
    ) -> Result<Value, String> {
        let target = self.resolve_named_session(acct, obj.get("session").and_then(Value::as_str))?;
        if target.target_id == caller_ref.target_id && target.session.id == caller_ref.session_id {
            return Err("Cannot delete this session from itself.".into());
        }
        let ctx = resolve_target(
            &self.deployment,
            &self.machines,
            self.multiplex_dir.clone(),
            owner,
            &target.target_id,
        )
        .await
        .map_err(|e| e.message)?;
        self.sessions_client
            .remove(&ctx, &target.session.id)
            .await
            .map_err(|e| e.message)?;
        let _ = self
            .deployment
            .db
            .delete_session_todo(
                owner.user_id.clone(),
                target.target_id.clone(),
                target.session.id.clone(),
            )
            .await;
        self.broker
            .close_target(owner, &target.target_id, Some(&target.session.id));
        self.session_deleted(
            owner,
            &SessionRef {
                target_id: target.target_id.clone(),
                session_id: target.session.id.clone(),
            },
        )
        .await;
        self.activity.record(
            owner,
            LogInput::info(
                LogKind::Session,
                "deleted",
                format!("{} was deleted", target.session.name),
            )
            .machine(ctx.target.id(), ctx.target.name())
            .session(&target.session.id, &target.session.name),
        );
        Ok(json!({
            "deleted": true,
            "session": format!("@{}", target.handle),
            "id": target.session.id,
            "name": target.session.name,
            "machine": acct.machine_name(&target.target_id),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_session_message(
        self: &Arc<Self>,
        acct: &Arc<AccountState>,
        caller_ref: &SessionRef,
        sender: Option<&ChatSession>,
        recipient: &SessionRef,
        thread_id: String,
        hop: u32,
        text: &str,
    ) -> ServerResult<()> {
        let from_name = sender
            .map(|s| s.session.name.clone())
            .unwrap_or_else(|| "session".into());
        let from_handle = sender
            .map(|s| s.handle.clone())
            .unwrap_or_else(|| "session".into());
        let delivery = new_delivery(
            recipient,
            DeliverySource::Session {
                thread_id: thread_id.clone(),
                hop,
                from: ChannelMember {
                    target_id: caller_ref.target_id.clone(),
                    session_id: caller_ref.session_id.clone(),
                    name: from_name.clone(),
                    handle: from_handle.clone(),
                },
                reply: false,
            },
            Some(session_prompt(&from_handle, text)),
            Some(ChatOrigin::Session {
                from: OriginPeer {
                    target_id: caller_ref.target_id.clone(),
                    session_id: caller_ref.session_id.clone(),
                    name: from_name,
                },
                thread_id,
                summary: summary(text),
            }),
        );
        self.add_delivery(acct, &delivery).await?;
        self.dispatch(acct, delivery);
        Ok(())
    }
}

fn present_field<'a>(obj: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    obj.get(key).filter(|v| !v.is_null())
}

fn resolve_named_choice(
    singular: &str,
    plural: &str,
    machine_name: &str,
    choices: &[(&str, &str)],
    raw: &str,
) -> Result<String, String> {
    let wanted = raw.trim();
    if let Some(&(id, _)) = choices.iter().find(|&&(id, _)| id == wanted) {
        return Ok(id.to_owned());
    }
    let matches: Vec<&(&str, &str)> = choices
        .iter()
        .filter(|&&(_, name)| name.eq_ignore_ascii_case(wanted))
        .collect();
    match matches.len() {
        1 => Ok(matches[0].0.to_owned()),
        0 => {
            let avail = choices
                .iter()
                .map(|&(id, name)| format!("{name} ({id})"))
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!(
                "No {singular} named '{wanted}' on {machine_name}. Available {plural}: {}.",
                if avail.is_empty() { "none" } else { &avail }
            ))
        }
        _ => {
            let ids = matches
                .iter()
                .map(|&&(id, name)| format!("{name} ({id})"))
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!(
                "Several {plural} are named '{wanted}' on {machine_name}; use an ID: {ids}."
            ))
        }
    }
}

fn parse_harness_value(v: &Value) -> Result<HarnessId, String> {
    serde_json::from_value(v.clone()).map_err(|_| {
        format!(
            "tool is one of {}.",
            HarnessId::ALL
                .iter()
                .map(|h| h.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )
    })
}

fn parse_delivery_mode(v: &Value) -> Result<DeliveryMode, String> {
    match v.as_str().map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("auto") => Ok(DeliveryMode::Auto),
        Some("manual") => Ok(DeliveryMode::Manual),
        _ => Err("delivery must be 'auto' or 'manual'.".into()),
    }
}

fn parse_opt_string_clearable(
    v: &Value,
    field: &str,
    trim: bool,
) -> Result<Option<String>, String> {
    match v {
        Value::String(s) => {
            if s.trim().is_empty() {
                Ok(None)
            } else if trim {
                Ok(Some(s.trim().to_owned()))
            } else {
                Ok(Some(s.clone()))
            }
        }
        _ => Err(format!(
            "{field} must be a string (or empty string '' to clear)."
        )),
    }
}

fn parse_opt_context_window_value(v: &Value) -> Result<Option<u64>, String> {
    match v {
        Value::Number(n) => {
            let tokens = n
                .as_u64()
                .ok_or("context_window must be a positive integer token count.")?;
            validate_context_window(tokens)
                .map(Some)
                .map_err(|e| e.message)
        }
        Value::String(s) => parse_opt_context_window(s).map_err(|e| e.message),
        _ => Err(
            "context_window must be a token count string like '200k', '500k', '1M', or '200000' (or empty string '' to clear)."
                .into(),
        ),
    }
}

fn parse_string_map(v: &Value, field: &str) -> Result<BTreeMap<String, String>, String> {
    let Some(map) = v.as_object() else {
        return Err(format!(
            "{field} must be a JSON object of string key-value pairs."
        ));
    };
    let mut out = BTreeMap::new();
    for (k, val) in map {
        let Some(s) = val.as_str() else {
            return Err(format!("{field}.{k} must be a string."));
        };
        out.insert(k.clone(), s.to_owned());
    }
    Ok(out)
}

fn parse_mcp_servers_value(v: &Value) -> Result<BTreeMap<String, McpServer>, String> {
    serde_json::from_value(v.clone()).map_err(|e| {
        format!(
            "Invalid mcp_servers: {e}. Each entry must be stdio {{\"type\":\"stdio\",\"command\":\"...\",\"args\":[...],\"env\":{{...}}}} or http {{\"type\":\"http\",\"url\":\"https://...\",\"headers\":{{...}}}}."
        )
    })
}

fn session_config_json(
    session: &Session,
    provider_name: Option<&str>,
    proxy_name: Option<&str>,
) -> Value {
    let l = &session.config.launch;
    json!({
        "instructions": l.instructions,
        "model": l.model,
        "contextWindow": l.context_window,
        "reasoningEffort": l.reasoning_effort,
        "mode": l.mode,
        "args": l.args,
        "env": l.env,
        "mcpServers": l.mcp_servers,
        "provider": l.provider,
        "providerName": provider_name,
        "proxy": l.proxy,
        "proxyName": proxy_name,
    })
}

fn session_start_command(session: &Session) -> String {
    let l = &session.config.launch;
    preview_start_command(
        session.tool,
        l.instructions.as_deref(),
        l.model.as_deref(),
        l.context_window,
        l.reasoning_effort.as_deref(),
        &l.args,
        session.conversation.as_deref(),
    )
    .command
}

fn parse_agent_schedule_when(obj: &Map<String, Value>) -> Result<ScheduleWhen, String> {
    let mut given = Vec::new();
    for k in ["delay_minutes", "at", "cron"] {
        if obj.contains_key(k) {
            given.push(k);
        }
    }
    if given.len() != 1 {
        return Err("Give exactly one of delay_minutes, at or cron.".into());
    }
    if obj.contains_key("time_zone") && given[0] != "cron" {
        return Err("time_zone applies only to cron.".into());
    }
    match given[0] {
        "delay_minutes" => {
            let delay = obj
                .get("delay_minutes")
                .and_then(Value::as_i64)
                .filter(|&d| d >= 1)
                .ok_or("delay_minutes is a whole number of minutes, at least 1.")?;
            if delay > 366 * 24 * 60 {
                return Err("Choose a time within a year.".into());
            }
            let ts = Timestamp::from_millisecond(now_ms() + delay * 60_000)
                .map_err(|_| "Invalid delay_minutes.".to_owned())?;
            Ok(ScheduleWhen::Once { at: ts.to_string() })
        }
        "at" => {
            let at = obj
                .get("at")
                .and_then(Value::as_str)
                .ok_or("at is an ISO 8601 date and time with its offset, e.g. 2026-12-01T09:00:00+01:00.")?;
            let ts: Timestamp = at
                .parse()
                .map_err(|_| "at is an ISO 8601 date and time with its offset, e.g. 2026-12-01T09:00:00+01:00.")?;
            Ok(ScheduleWhen::Once { at: ts.to_string() })
        }
        _ => {
            let cron = obj
                .get("cron")
                .and_then(Value::as_str)
                .ok_or("cron is a five-field cron expression and time_zone an IANA time zone.")?
                .trim()
                .to_owned();
            let time_zone = match obj.get("time_zone") {
                None => "UTC".to_owned(),
                Some(v) => v
                    .as_str()
                    .ok_or("cron is a five-field cron expression and time_zone an IANA time zone.")?
                    .to_owned(),
            };
            Ok(ScheduleWhen::Repeat { cron, time_zone })
        }
    }
}

fn schedule_agent_view(schedule: &Schedule) -> Value {
    let when_text = match &schedule.when {
        ScheduleWhen::Once { at } => format!("once, at {at}"),
        ScheduleWhen::Repeat { cron, time_zone } => format!("{cron} in {time_zone}"),
    };
    let next = if schedule.enabled {
        next_schedule_run(&schedule.when, Timestamp::now())
            .ok()
            .flatten()
            .map(|t| t.to_string())
    } else {
        None
    };
    json!({
        "id": schedule.id,
        "name": schedule.name,
        "message": summary(&schedule.prompt),
        "when": when_text,
        "next": next,
        "enabled": schedule.enabled,
        "setUpBy": if schedule.created_by == ScheduleCreator::Session { "this session" } else { "the user" },
        "lastRun": schedule.last_run,
    })
}
