//! `outpost-terminal agent antigravity <agy>`: pins `.gemini` dir and maps ACP
//! `systemPrompt` append + HTTP MCP capabilities onto `agy acp`'s `_meta.antigravity`.

use crate::agents::{relay, RelayHooks};
use crate::error::MachineResult;
use serde_json::{json, Map, Value};
use std::collections::HashSet;

struct AntigravityHooks {
    initializing: HashSet<String>,
    system_prompt_meta: bool,
}

impl RelayHooks for AntigravityHooks {
    fn to_agent(&mut self, message: &mut Map<String, Value>) {
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        if method == "initialize"
            && let Some(id) = message.get("id")
        {
            self.initializing.insert(serde_json::to_string(id).unwrap_or_default());
        }
        if !matches!(method, "session/new" | "session/load") || !self.system_prompt_meta {
            return;
        }
        let Some(params) = message.get_mut("params").and_then(Value::as_object_mut) else {
            return;
        };
        let Some(system) = params.get("systemPrompt").and_then(Value::as_object) else {
            return;
        };
        if system.get("mode").and_then(Value::as_str) != Some("append") {
            return;
        }
        let Some(content) = system.get("content").and_then(Value::as_array) else {
            return;
        };
        let text: String = content
            .iter()
            .filter_map(|b| {
                let o = b.as_object()?;
                if o.get("type").and_then(Value::as_str) == Some("text") {
                    o.get("text").and_then(Value::as_str)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        let mut meta = params
            .get("_meta")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut agy = meta
            .get("antigravity")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        agy.insert("systemPrompt".into(), json!({ "append": text }));
        meta.insert("antigravity".into(), Value::Object(agy));
        params.insert("_meta".into(), Value::Object(meta));
        params.remove("systemPrompt");
    }

    fn to_client(&mut self, mut message: Map<String, Value>) -> Vec<Map<String, Value>> {
        if let Some(id) = message.get("id") {
            let key = serde_json::to_string(id).unwrap_or_default();
            if self.initializing.remove(&key)
                && let Some(result) = message.get_mut("result").and_then(Value::as_object_mut)
            {
                let caps = result
                    .entry("agentCapabilities")
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Some(caps_obj) = caps.as_object_mut() {
                    let meta_append = caps_obj
                        .get("_meta")
                        .and_then(|m| m.get("antigravity"))
                        .and_then(|a| a.get("systemPrompt"))
                        .and_then(|s| s.get("append"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let sess_caps = caps_obj
                        .entry("sessionCapabilities")
                        .or_insert_with(|| Value::Object(Map::new()));
                    if let Some(sc) = sess_caps.as_object_mut()
                        && meta_append
                        && !sc.contains_key("systemPrompt")
                    {
                        self.system_prompt_meta = true;
                        sc.insert("systemPrompt".into(), json!({}));
                    }
                    let mcp_caps = caps_obj
                        .entry("mcpCapabilities")
                        .or_insert_with(|| Value::Object(Map::new()));
                    if let Some(mc) = mcp_caps.as_object_mut() {
                        mc.entry("http").or_insert(Value::Bool(true));
                    }
                }
            }
        }
        vec![message]
    }
}

pub async fn run_antigravity_agent(executable: &str, extra_args: &[String]) -> MachineResult<i32> {
    let mut args = vec!["acp".to_owned()];
    if let Ok(gemini_dir) = std::env::var("ANTIGRAVITY_GEMINI_DIR")
        && !gemini_dir.is_empty()
    {
        args.push("--gemini-dir".into());
        args.push(gemini_dir);
    }
    args.extend_from_slice(extra_args);
    relay(
        executable,
        &args,
        AntigravityHooks { initializing: HashSet::new(), system_prompt_meta: false },
    )
    .await
}
