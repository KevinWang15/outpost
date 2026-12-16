//! Project the shared Chat journal into the rows and decisions the phone can show.
use outpost_protocol::chat::{ChatEntryBody as Entry, ChatJournal, ChatOrigin};
use serde_json::Value;

pub(super) struct Approval {
    pub request: String,
    pub title: String,
    pub detail: Option<String>,
    pub options: Vec<(String, String)>,
}

fn sender(origin: &ChatOrigin) -> String {
    match origin {
        ChatOrigin::User => "You".into(),
        ChatOrigin::Channel { channel, .. } => format!("#{channel}"),
        ChatOrigin::Schedule { name, .. } => format!("Scheduled · {name}"),
        ChatOrigin::Session { from, .. } => format!("From {}", from.name),
        ChatOrigin::Reply { from, .. } => format!("Reply from {}", from.name),
    }
}

fn detail(tool: &Value) -> Option<String> {
    let input = tool.get("rawInput")?;
    let text = ["command", "file_path", "path", "url"]
        .iter()
        .find_map(|field| input[*field].as_str())
        .or_else(|| input.as_str());
    match text {
        Some(value) if !value.trim().is_empty() => Some(value.to_owned()),
        _ if input.is_null() || input.as_object().is_some_and(|v| v.is_empty()) => None,
        _ => Some(input.to_string()),
    }
}

fn approvals(journal: &ChatJournal) -> Vec<Approval> {
    // Some ACP adapters send input on the preceding tool call and reference
    // it by ID in the permission request. Never infer it from a tool title.
    let mut pending = Vec::new();
    for item in journal.entries() {
        match &item.body {
            Entry::Permission {
                id,
                tool_call,
                options,
                turn,
            } => pending.push((id, tool_call, options, turn, item.seq)),
            Entry::Resolved { id, .. } => pending.retain(|(key, ..)| *key != id),
            _ => {}
        }
    }
    pending
        .into_iter()
        .map(|(id, tool, options, turn, seq)| {
            let detail = detail(tool).or_else(|| {
                let call = tool["toolCallId"].as_str()?;
                journal.entries().iter().rev().find_map(|e| match &e.body {
                    Entry::Update {
                        turn: Some(owner),
                        update,
                    } if e.seq < seq && owner == turn && update["toolCallId"] == call => {
                        detail(update)
                    }
                    _ => None,
                })
            });
            Approval {
                request: id.clone(),
                title: tool["title"].as_str().unwrap_or("Tool").to_owned(),
                detail,
                options: options
                    .iter()
                    .filter_map(|v| {
                        Some((
                            v["optionId"].as_str()?.to_owned(),
                            v["name"].as_str()?.to_owned(),
                        ))
                    })
                    .collect(),
            }
        })
        .collect()
}

// The journal merges streamed chunks. Only materialize the visible messages
// and one extra row to decide whether to offer earlier messages.
pub(super) fn transcript(
    journal: &ChatJournal,
    limit: usize,
) -> (Vec<(String, String)>, Vec<Approval>) {
    let mut messages: Vec<_> = journal
        .entries()
        .iter()
        .rev()
        .filter_map(|item| match &item.body {
            Entry::Queued { origin, prompt, .. } => Some((
                sender(origin),
                prompt
                    .iter()
                    .filter_map(|p| p["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            )),
            Entry::Update { update, .. } => match update["sessionUpdate"].as_str()? {
                "agent_message_chunk" => Some((
                    "Agent".into(),
                    update["content"]["text"].as_str()?.to_owned(),
                )),
                "user_message_chunk" => {
                    Some(("You".into(), update["content"]["text"].as_str()?.to_owned()))
                }
                "tool_call" => Some((
                    "Tool".into(),
                    update["title"].as_str().unwrap_or("Tool call").to_owned(),
                )),
                _ => None,
            },
            Entry::Notice { text, .. } => Some(("Outpost".into(), text.clone())),
            Entry::Ended {
                error: Some(text), ..
            } => Some(("Error".into(), text.clone())),
            Entry::File { file, .. } => Some(("File".into(), file.name.clone())),
            _ => None,
        })
        .take(limit + 1)
        .collect();
    messages.reverse();
    (messages, approvals(journal))
}

#[cfg(test)]
mod tests {
    use super::{ChatJournal, ChatOrigin, Entry, transcript};
    use serde_json::json;
    #[test]
    fn scheduled_prompts_and_tool_approvals_retain_their_context() {
        let mut log = ChatJournal::default();
        log.record(
            Entry::Queued {
                turn: "1".into(),
                key: None,
                origin: ChatOrigin::Schedule {
                    schedule_id: "timer".into(),
                    name: "Nightly checks".into(),
                },
                prompt: vec![json!({"type":"text","text":"Run tests"})],
            },
            String::new(),
        );
        for (id, command) in [("test", "cargo test"), ("build", "cargo build")] {
            log.record(Entry::Update {
                turn: Some("1".into()),
                update: json!({"sessionUpdate":"tool_call", "toolCallId":id, "rawInput":{"command":command}}),
            }, String::new());
        }
        for (id, tool) in [
            ("one", json!({"toolCallId":"test","title":"Execute"})),
            (
                "two",
                json!({"title":"Edit","rawInput":{"file_path":"src/lib.rs"}}),
            ),
        ] {
            log.record(
                Entry::Permission {
                    turn: "1".into(),
                    id: id.into(),
                    tool_call: tool,
                    options: vec![],
                },
                String::new(),
            );
        }
        let (rows, approvals) = transcript(&log, 50);
        assert_eq!(rows[0].0, "Scheduled · Nightly checks");
        assert_eq!(approvals[0].detail.as_deref(), Some("cargo test"));
        assert_eq!(approvals[1].detail.as_deref(), Some("src/lib.rs"));
    }
    #[test]
    fn chat_merges_streamed_text_and_removes_resolved_approvals() {
        let mut log = ChatJournal::default();
        for text in ["构建", " finished"] {
            log.record(
                Entry::Update {
                    turn: Some("t".into()),
                    update: json!({
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type":"text","text":text}
                    }),
                },
                String::new(),
            );
        }
        log.record(
            Entry::Permission {
                turn: "t".into(),
                id: "request".into(),
                tool_call: json!({"title":"Run tests"}),
                options: vec![json!({"optionId":"once","name":"Allow once"})],
            },
            String::new(),
        );
        let (messages, pending) = transcript(&log, 50);
        assert_eq!(
            messages,
            vec![("Agent".to_owned(), "构建 finished".to_owned())]
        );
        assert_eq!(pending[0].options[0].0, "once");
        log.record(
            Entry::Resolved {
                turn: "t".into(),
                id: "request".into(),
                option_id: None,
            },
            String::new(),
        );
        assert!(transcript(&log, 50).1.is_empty());
    }
}
