//! `outpost-terminal agent kimi <kimi>`: strips `<system-reminder>…</system-reminder>`
//! injections from Kimi Code's replayed `user_message_chunk`s during `session/load`.

use crate::agents::{relay, RelayHooks};
use crate::error::MachineResult;
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::OnceLock;

fn reminder_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<system-reminder>.*?</system-reminder>").expect("regex"))
}

/// Remove `<system-reminder>` blocks from replayed text; returns `None` if nothing remains.
pub fn without_reminders(text: &str) -> Option<String> {
    let stripped = reminder_regex().replace_all(text, "");
    if stripped == text {
        Some(text.to_owned())
    } else {
        let trimmed = stripped.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    }
}

struct KimiHooks {
    loading: HashMap<String, String>,
}

impl RelayHooks for KimiHooks {
    fn to_agent(&mut self, message: &mut Map<String, Value>) {
        if message.get("method").and_then(Value::as_str) == Some("session/load")
            && let Some(id) = message.get("id")
            && let Some(sid) = message
                .get("params")
                .and_then(|p| p.get("sessionId"))
                .and_then(Value::as_str)
        {
            self.loading
                .insert(serde_json::to_string(id).unwrap_or_default(), sid.to_owned());
        }
    }

    fn to_client(&mut self, mut message: Map<String, Value>) -> Vec<Map<String, Value>> {
        if let Some(id) = message.get("id")
            && (message.contains_key("result") || message.contains_key("error"))
        {
            self.loading
                .remove(&serde_json::to_string(id).unwrap_or_default());
        }
        if message.get("method").and_then(Value::as_str) != Some("session/update") {
            return vec![message];
        }
        let Some(params) = message.get_mut("params").and_then(Value::as_object_mut) else {
            return vec![message];
        };
        let sid = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !self.loading.values().any(|s| s == sid) {
            return vec![message];
        }
        let Some(update) = params.get_mut("update").and_then(Value::as_object_mut) else {
            return vec![message];
        };
        if update.get("sessionUpdate").and_then(Value::as_str) != Some("user_message_chunk") {
            return vec![message];
        }
        let Some(content) = update.get_mut("content").and_then(Value::as_object_mut) else {
            return vec![message];
        };
        if content.get("type").and_then(Value::as_str) != Some("text") {
            return vec![message];
        }
        let Some(text) = content.get("text").and_then(Value::as_str) else {
            return vec![message];
        };
        match without_reminders(text) {
            None => Vec::new(),
            Some(cleaned) => {
                content.insert("text".into(), Value::String(cleaned));
                vec![message]
            }
        }
    }
}

pub async fn run_kimi_agent(executable: &str) -> MachineResult<i32> {
    relay(executable, &["acp".into()], KimiHooks { loading: HashMap::new() }).await
}
