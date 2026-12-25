//! Outpost prompt headers, channel/session/schedule prompt builders, reply text extraction,
//! and `read_session` journal transcript digest.

use outpost_protocol::chat::{
    Channel, ChannelMessage, ChatEntry, ChatEntryBody, ChatOrigin, MessageAuthor, Schedule,
    ScheduleCreator, CHAT_DELTA_BYTES, CHAT_DELTA_MESSAGES,
};
use outpost_protocol::files::SessionFile;
use serde_json::{json, Value};
use std::collections::HashMap;

const PROMPT_CHARS: usize = 2000;
const REPLY_CHARS: usize = 4000;
const TOOL_COUNT: usize = 10;
const TOOL_CHARS: usize = 120;

pub fn prompt_header(label: &str) -> String {
    let clean: String = label
        .chars()
        .map(|c| if c == ']' || c == '\n' { ' ' } else { c })
        .take(200)
        .collect();
    format!("[Outpost: {clean}]\n")
}

pub fn parse_prompt_header(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix("[Outpost: ")?;
    let end = rest.find("]\n")?;
    let label = &rest[..end];
    if label.is_empty() || label.contains('\n') || label.chars().count() > 200 {
        return None;
    }
    Some((label, &rest[end + 2..]))
}

pub fn strip_prompt_header(text: &str) -> &str {
    parse_prompt_header(text).map(|(_, body)| body).unwrap_or(text)
}

pub fn summary(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() > 200 {
        format!("{}…", chars[..197].iter().collect::<String>())
    } else {
        text.to_owned()
    }
}

fn author_name(author: &MessageAuthor) -> String {
    match author {
        MessageAuthor::User => "the user".into(),
        MessageAuthor::Session { handle, .. } => format!("@{handle}"),
        MessageAuthor::Outpost { .. } => "Outpost".into(),
    }
}

fn file_names(msg: &ChannelMessage) -> String {
    if msg.files.is_empty() {
        String::new()
    } else {
        let names: Vec<&str> = msg.files.iter().map(|f| f.name.as_str()).collect();
        format!(" [attached: {}]", names.join(", "))
    }
}

pub fn channel_prompt(
    channel: &Channel,
    handle: &str,
    messages: &[ChannelMessage],
    missing: &[String],
) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut bytes = 0usize;
    let mut omitted = 0usize;
    for msg in messages.iter().rev() {
        let line = format!("{}: {}{}", author_name(&msg.author), msg.text, file_names(msg));
        if lines.len() >= CHAT_DELTA_MESSAGES || bytes + line.len() > CHAT_DELTA_BYTES {
            omitted += 1;
            continue;
        }
        bytes += line.len();
        lines.push(line);
    }
    lines.reverse();

    let members: Vec<String> = channel.members.iter().map(|m| format!("@{}", m.handle)).collect();
    let topic_part = if channel.topic.is_empty() {
        String::new()
    } else {
        format!(" ({})", channel.topic)
    };
    let omitted_part = if omitted > 0 {
        format!("; {omitted} older ones are not shown")
    } else {
        String::new()
    };

    let mut parts = vec![
        format!("{}{}", prompt_header(&format!("#{}", channel.name)), lines.join("\n")),
        String::new(),
        format!(
            "You are @{handle} in the Outpost channel #{}{topic_part}. Members: {}. Above are the new messages since your last reply, oldest first{omitted_part}.",
            channel.name,
            members.join(", ")
        ),
    ];
    if !missing.is_empty() {
        parts.push(format!("Files that could not be attached: {}.", missing.join("; ")));
    }
    parts.push(
        "Your final message is posted to the channel. To hand work to a member, mention them, e.g. @name."
            .into(),
    );
    parts.join("\n")
}

pub fn session_prompt(from: &str, text: &str) -> String {
    format!(
        "{}{text}\n\nThis is a message from the Outpost session @{from}. Your final message is sent back to @{from} as the reply.",
        prompt_header(&format!("From @{from}"))
    )
}

pub fn reply_prompt(from: &str, text: &str) -> String {
    let body = if text.is_empty() { "(no reply text)" } else { text };
    format!(
        "{}{body}\n\nThis is the reply from the Outpost session @{from}.",
        prompt_header(&format!("Reply from @{from}"))
    )
}

pub fn schedule_prompt(schedule: &Schedule) -> String {
    let note = if schedule.created_by == ScheduleCreator::Session {
        format!(
            "This is the scheduled task \"{}\", which you set up with schedule_task.",
            schedule.name
        )
    } else {
        format!("This is the scheduled task \"{}\".", schedule.name)
    };
    format!(
        "{}{}\n\n{note} Always end with a brief one-line status update, even when everything is normal or nothing needs attention.",
        prompt_header(&format!("Scheduled · {}", schedule.name)),
        schedule.prompt
    )
}

pub fn turn_files(entries: &[ChatEntry], turn: &str) -> Vec<SessionFile> {
    entries
        .iter()
        .filter_map(|e| match &e.body {
            ChatEntryBody::File { turn: Some(t), file } if t == turn => Some(file.clone()),
            _ => None,
        })
        .collect()
}

pub fn reply_text(entries: &[ChatEntry], turn: &str, limit: usize) -> String {
    let mut messages: Vec<(Option<String>, String)> = Vec::new();
    let mut unkeyed_open = false;
    for entry in entries {
        let ChatEntryBody::Update { turn: Some(t), update } = &entry.body else {
            continue;
        };
        if t != turn {
            continue;
        }
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("agent_message_chunk") => {
                if let Some(content) = update.get("content")
                    && content.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(text) = content.get("text").and_then(Value::as_str)
                {
                    let msg_id = update
                        .get("messageId")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    match msg_id {
                        Some(id) => {
                            unkeyed_open = false;
                            if let Some((last_id, last_text)) = messages.last_mut()
                                && last_id.as_deref() == Some(id.as_str())
                            {
                                last_text.push_str(text);
                            } else {
                                messages.push((Some(id), text.to_owned()));
                            }
                        }
                        None => {
                            if unkeyed_open
                                && let Some((None, last_text)) = messages.last_mut()
                            {
                                last_text.push_str(text);
                            } else {
                                messages.push((None, text.to_owned()));
                                unkeyed_open = true;
                            }
                        }
                    }
                }
            }
            // Start a fresh bubble after tool calls or thoughts when chunks lack `messageId`.
            Some("tool_call" | "tool_call_update" | "agent_thought_chunk") => {
                unkeyed_open = false;
            }
            _ => {}
        }
    }
    let text = messages
        .into_iter()
        .rev()
        .find_map(|(_, t)| {
            let trimmed = t.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_owned())
            }
        })
        .unwrap_or_default();
    let chars: Vec<char> = text.chars().collect();
    if chars.len() > limit {
        format!(
            "{}\n\n[Reply truncated by Outpost.]",
            chars[..limit].iter().collect::<String>()
        )
    } else {
        text
    }
}

fn label_of(origin: Option<&ChatOrigin>, prompt: &[Value]) -> Option<String> {
    if let Some(o) = origin
        && !matches!(o, ChatOrigin::User)
    {
        return Some(match o {
            ChatOrigin::Channel { channel, .. } => format!("#{channel}"),
            ChatOrigin::Schedule { name, .. } => format!("Scheduled · {name}"),
            ChatOrigin::Session { from, .. } => format!("From {}", from.name),
            ChatOrigin::Reply { from, .. } => format!("Reply from {}", from.name),
            ChatOrigin::User => unreachable!(),
        });
    }
    let first_text = prompt
        .first()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .and_then(|b| b.get("text").and_then(Value::as_str))?;
    parse_prompt_header(first_text).map(|(l, _)| l.to_owned())
}

fn truncate_start(s: &str, limit: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() > limit {
        format!("{}…", chars[..limit].iter().collect::<String>())
    } else {
        s.to_owned()
    }
}

fn truncate_end(s: &str, limit: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() > limit {
        format!("…{}", chars[chars.len() - limit..].iter().collect::<String>())
    } else {
        s.to_owned()
    }
}

#[derive(Clone)]
struct ToolInfo {
    id: String,
    title: String,
    status: String,
}

#[derive(Clone)]
struct PermInfo {
    id: String,
    title: Option<String>,
    resolved: bool,
}

#[derive(Clone)]
struct DigestTurn {
    id: String,
    origin: Option<ChatOrigin>,
    label: Option<String>,
    prompt: Vec<Value>,
    status: String,
    error: Option<String>,
    texts: Vec<(Option<String>, String)>,
    unkeyed_open: bool,
    tools: Vec<ToolInfo>,
    perms: Vec<PermInfo>,
    started_at: Option<String>,
    ended_at: Option<String>,
}

impl DigestTurn {
    fn new(id: String, status: &str) -> Self {
        Self {
            id,
            origin: None,
            label: None,
            prompt: Vec::new(),
            status: status.to_owned(),
            error: None,
            texts: Vec::new(),
            unkeyed_open: false,
            tools: Vec::new(),
            perms: Vec::new(),
            started_at: None,
            ended_at: None,
        }
    }

    fn apply_update(&mut self, update: &Value, live: bool) {
        match update.get("sessionUpdate").and_then(Value::as_str) {
            Some("user_message_chunk") if !live => {
                if let Some(c) = update.get("content") {
                    self.prompt.push(c.clone());
                    self.label = label_of(self.origin.as_ref(), &self.prompt);
                }
            }
            Some("agent_message_chunk") => {
                if let Some(content) = update.get("content")
                    && content.get("type").and_then(Value::as_str) == Some("text")
                    && let Some(text) = content.get("text").and_then(Value::as_str)
                {
                    let mid = update
                        .get("messageId")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    match mid {
                        Some(id) => {
                            self.unkeyed_open = false;
                            if let Some((lid, ltext)) = self.texts.last_mut()
                                && lid.as_deref() == Some(id.as_str())
                            {
                                ltext.push_str(text);
                            } else {
                                self.texts.push((Some(id), text.to_owned()));
                            }
                        }
                        None => {
                            if self.unkeyed_open
                                && let Some((None, ltext)) = self.texts.last_mut()
                            {
                                ltext.push_str(text);
                            } else {
                                self.texts.push((None, text.to_owned()));
                                self.unkeyed_open = true;
                            }
                        }
                    }
                }
            }
            Some("agent_thought_chunk") => {
                self.unkeyed_open = false;
            }
            Some("tool_call") | Some("tool_call_update") => {
                self.unkeyed_open = false;
                let Some(tc_id) = update.get("toolCallId").and_then(Value::as_str) else {
                    return;
                };
                let title = update
                    .get("title")
                    .or_else(|| update.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                let status = update.get("status").and_then(Value::as_str);
                if let Some(existing) = self.tools.iter_mut().find(|t| t.id == tc_id) {
                    if let Some(t) = title {
                        existing.title = t.to_owned();
                    }
                    if let Some(s) = status {
                        existing.status = s.to_owned();
                    }
                } else {
                    self.tools.push(ToolInfo {
                        id: tc_id.to_owned(),
                        title: title.unwrap_or("Tool call").to_owned(),
                        status: status.unwrap_or("pending").to_owned(),
                    });
                }
            }
            _ => {}
        }
    }
}

/// Produce the compact `read_session` digest (`turns`, `earlier`, `queued`) from a `ChatJournal`.
pub fn digest_journal(entries: &[ChatEntry], count: usize) -> Value {
    let mut turns: Vec<DigestTurn> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut history_idx: Option<usize> = None;
    let mut history_msg: Option<String> = None;

    let ensure_live = |turns: &mut Vec<DigestTurn>,
                       by_id: &mut HashMap<String, usize>,
                       id: &str|
     -> usize {
        if let Some(&idx) = by_id.get(id) {
            return idx;
        }
        let idx = turns.len();
        turns.push(DigestTurn::new(id.to_owned(), "running"));
        by_id.insert(id.to_owned(), idx);
        idx
    };

    for entry in entries {
        match &entry.body {
            ChatEntryBody::Queued { turn, origin, prompt, .. } => {
                let mut t = DigestTurn::new(turn.clone(), "queued");
                t.origin = Some(origin.clone());
                t.prompt = prompt.clone();
                t.label = label_of(t.origin.as_ref(), &t.prompt);
                let idx = turns.len();
                turns.push(t);
                by_id.insert(turn.clone(), idx);
                history_idx = None;
            }
            ChatEntryBody::Unqueued { turn } => {
                let idx = ensure_live(&mut turns, &mut by_id, turn);
                turns[idx].status = "removed".into();
            }
            ChatEntryBody::Started { turn } => {
                let idx = ensure_live(&mut turns, &mut by_id, turn);
                let mut item = turns.remove(idx);
                // Reindex map after moving turn to the end (order they ran).
                item.status = "running".into();
                item.started_at = Some(entry.at.clone());
                turns.push(item);
                by_id.clear();
                for (i, t) in turns.iter().enumerate() {
                    if !t.id.starts_with("history:") {
                        by_id.insert(t.id.clone(), i);
                    }
                }
                history_idx = None;
            }
            ChatEntryBody::Ended { turn, stop_reason, error } => {
                let idx = ensure_live(&mut turns, &mut by_id, turn);
                turns[idx].status = match stop_reason.as_str() {
                    "cancelled" => "cancelled".into(),
                    "error" => "error".into(),
                    _ => "done".into(),
                };
                turns[idx].error = error.clone();
                turns[idx].ended_at = Some(entry.at.clone());
            }
            ChatEntryBody::History { .. } => {
                history_idx = None;
                history_msg = None;
            }
            ChatEntryBody::Update { turn, update } => {
                if let Some(tid) = turn {
                    let idx = ensure_live(&mut turns, &mut by_id, tid);
                    turns[idx].apply_update(update, true);
                } else {
                    if update.get("sessionUpdate").and_then(Value::as_str)
                        == Some("user_message_chunk")
                    {
                        let mid = update
                            .get("messageId")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned);
                        let need_new = match history_idx {
                            None => true,
                            Some(hi) => {
                                !turns[hi].texts.is_empty()
                                    || !turns[hi].tools.is_empty()
                                    || mid.is_none()
                                    || mid != history_msg
                            }
                        };
                        if need_new {
                            let idx = turns.len();
                            turns.push(DigestTurn::new(format!("history:{idx}"), "history"));
                            history_idx = Some(idx);
                        }
                        history_msg = mid;
                    }
                    let hi = match history_idx {
                        Some(i) => i,
                        None => {
                            let idx = turns.len();
                            turns.push(DigestTurn::new(format!("history:{idx}"), "history"));
                            history_idx = Some(idx);
                            idx
                        }
                    };
                    turns[hi].apply_update(update, false);
                }
            }
            ChatEntryBody::Permission { turn, id, tool_call, .. } => {
                let idx = ensure_live(&mut turns, &mut by_id, turn);
                let title = tool_call
                    .get("title")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                turns[idx].perms.push(PermInfo { id: id.clone(), title, resolved: false });
            }
            ChatEntryBody::Resolved { turn, id, .. } => {
                let idx = ensure_live(&mut turns, &mut by_id, turn);
                if let Some(p) = turns[idx].perms.iter_mut().find(|p| p.id == *id) {
                    p.resolved = true;
                }
            }
            ChatEntryBody::Notice { turn, .. } => {
                if turn.is_none() {
                    history_idx = None;
                }
            }
            ChatEntryBody::File { .. } => {}
        }
    }

    let queued = turns.iter().filter(|t| t.status == "queued").count();
    let shown: Vec<&DigestTurn> = turns
        .iter()
        .filter(|t| t.status != "queued" && t.status != "removed")
        .collect();
    let earlier = shown.len().saturating_sub(count);
    let tail = &shown[shown.len().saturating_sub(count)..];

    let out_turns: Vec<Value> = tail
        .iter()
        .map(|t| {
            let raw_prompt: String = t
                .prompt
                .iter()
                .filter_map(|b| match b.get("type").and_then(Value::as_str) {
                    Some("text") => b.get("text").and_then(Value::as_str).map(ToOwned::to_owned),
                    Some("resource_link") => b
                        .get("name")
                        .and_then(Value::as_str)
                        .map(|n| format!("[{n}]")),
                    _ => None,
                })
                .collect();
            let prompt = truncate_start(strip_prompt_header(&raw_prompt).trim(), PROMPT_CHARS);
            let reply_raw = t
                .texts
                .iter()
                .rev()
                .find_map(|(_, s)| {
                    let tr = s.trim();
                    if tr.is_empty() { None } else { Some(tr) }
                })
                .unwrap_or("");
            let reply = truncate_end(reply_raw, REPLY_CHARS);
            let tool_tail = &t.tools[t.tools.len().saturating_sub(TOOL_COUNT)..];
            let tools_list: Vec<String> = tool_tail
                .iter()
                .map(|tl| truncate_start(&tl.title, TOOL_CHARS))
                .collect();
            let mut obj = serde_json::Map::new();
            obj.insert("status".into(), Value::String(t.status.clone()));
            obj.insert(
                "from".into(),
                Value::String(t.label.clone().unwrap_or_else(|| "the user".into())),
            );
            obj.insert("prompt".into(), Value::String(prompt));
            obj.insert("reply".into(), Value::String(reply));
            obj.insert("steps".into(), json!(t.tools.len()));
            obj.insert("tools".into(), json!(tools_list));
            if t.status == "running"
                && let Some(latest) = t.tools.last()
            {
                obj.insert(
                    "doing".into(),
                    Value::String(format!("{} ({})", latest.title, latest.status)),
                );
            }
            if let Some(asking) = t.perms.iter().find(|p| !p.resolved) {
                obj.insert(
                    "waitingFor".into(),
                    Value::String(format!(
                        "approval: {}",
                        asking.title.as_deref().unwrap_or("a tool call")
                    )),
                );
            }
            if let Some(ref err) = t.error {
                obj.insert("error".into(), Value::String(err.clone()));
            }
            obj.insert("startedAt".into(), json!(t.started_at));
            obj.insert("endedAt".into(), json!(t.ended_at));
            Value::Object(obj)
        })
        .collect();

    json!({
        "turns": out_turns,
        "earlier": earlier,
        "queued": queued,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update_entry(seq: u64, turn: &str, update: Value) -> ChatEntry {
        ChatEntry {
            seq,
            at: "2026-12-10T00:00:00Z".into(),
            body: ChatEntryBody::Update { turn: Some(turn.into()), update },
        }
    }

    #[test]
    fn reply_text_splits_unkeyed_chunks_across_tool_calls_and_thoughts() {
        let entries = vec![
            update_entry(
                1,
                "t1",
                json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Let me check "}}),
            ),
            update_entry(
                2,
                "t1",
                json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "the repo..."}}),
            ),
            update_entry(
                3,
                "t1",
                json!({"sessionUpdate": "tool_call", "toolCallId": "tc1", "title": "Read file"}),
            ),
            update_entry(
                4,
                "t1",
                json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Final "}}),
            ),
            update_entry(
                5,
                "t1",
                json!({"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "answer."}}),
            ),
        ];
        assert_eq!(reply_text(&entries, "t1", 1000), "Final answer.");

        // Explicit `messageId` keeps chunks with the same ID merged and still picks the latest bubble.
        let keyed = vec![
            update_entry(
                1,
                "t2",
                json!({"sessionUpdate": "agent_message_chunk", "messageId": "m1", "content": {"type": "text", "text": "First"}}),
            ),
            update_entry(
                2,
                "t2",
                json!({"sessionUpdate": "tool_call", "toolCallId": "tc1", "title": "Run"}),
            ),
            update_entry(
                3,
                "t2",
                json!({"sessionUpdate": "agent_message_chunk", "messageId": "m2", "content": {"type": "text", "text": "Second "}}),
            ),
            update_entry(
                4,
                "t2",
                json!({"sessionUpdate": "agent_message_chunk", "messageId": "m2", "content": {"type": "text", "text": "bubble"}}),
            ),
        ];
        assert_eq!(reply_text(&keyed, "t2", 1000), "Second bubble");
    }

    #[test]
    fn schedule_prompt_requests_one_line_status_update() {
        use outpost_protocol::chat::ScheduleWhen;
        let base = |created_by| Schedule {
            id: "sched-1".into(),
            name: "Check CI".into(),
            target_id: "t1".into(),
            session_id: "s1".into(),
            prompt: "Inspect build status.".into(),
            when: ScheduleWhen::Once { at: "2026-12-25T12:00:00Z".into() },
            enabled: true,
            created_at: "2026-12-25T10:00:00Z".into(),
            created_by,
            last_run: None,
        };

        let session_msg = schedule_prompt(&base(ScheduleCreator::Session));
        assert_eq!(
            session_msg,
            "[Outpost: Scheduled · Check CI]\nInspect build status.\n\nThis is the scheduled task \"Check CI\", which you set up with schedule_task. Always end with a brief one-line status update, even when everything is normal or nothing needs attention."
        );

        let user_msg = schedule_prompt(&base(ScheduleCreator::User));
        assert_eq!(
            user_msg,
            "[Outpost: Scheduled · Check CI]\nInspect build status.\n\nThis is the scheduled task \"Check CI\". Always end with a brief one-line status update, even when everything is normal or nothing needs attention."
        );
    }
}
