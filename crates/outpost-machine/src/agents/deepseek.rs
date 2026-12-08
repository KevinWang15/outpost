//! `outpost-terminal agent deepseek <dsh>`: exposes DeepSeek Harness's `session/resume`
//! as ACP `session/load`, replaying native Zstd history before forwarding the response.

use crate::agents::{relay, RelayHooks, ResumeAsLoad};
use crate::error::MachineResult;
use crate::harnesses::deepseek::{committed_messages, DeepSeekHarness};
use crate::harnesses::{Harness, HistoryMessageRole};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

struct DeepSeekHooks<F> {
    initializing: HashSet<String>,
    reopen: ResumeAsLoad<F>,
    resume: bool,
}

impl<F> RelayHooks for DeepSeekHooks<F>
where
    F: Fn(&str) -> Vec<(HistoryMessageRole, String)> + Send,
{
    fn to_agent(&mut self, message: &mut Map<String, Value>) {
        if message.get("method").and_then(Value::as_str) == Some("initialize")
            && let Some(id) = message.get("id")
        {
            self.initializing.insert(serde_json::to_string(id).unwrap_or_default());
        }
        if self.resume {
            self.reopen.on_to_agent(message);
        }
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
                    let has_resume = caps_obj
                        .get("sessionCapabilities")
                        .and_then(|s| s.get("resume"))
                        .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));
                    let has_load = caps_obj
                        .get("loadSession")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    self.resume = has_resume && !has_load;
                    if self.resume {
                        caps_obj.insert("loadSession".into(), Value::Bool(true));
                    }
                }
            }
        }
        self.reopen.on_to_client(message)
    }
}

pub async fn run_deepseek_agent(executable: &str) -> MachineResult<i32> {
    let env: BTreeMap<String, String> = std::env::vars().collect();
    let home = PathBuf::from(DeepSeekHarness.home(&env, None));
    let reopen = ResumeAsLoad::new(
        move |session_id| committed_messages(&home, session_id),
        "DeepSeek",
    );
    let mut args = vec!["--profile".into(), "acp".into()];
    if let Ok(patch) = std::env::var("OUTPOST_DSH_PATCH")
        && !patch.is_empty()
    {
        args.push("--patch".into());
        args.push(patch);
    }
    relay(
        executable,
        &args,
        DeepSeekHooks { initializing: HashSet::new(), reopen, resume: false },
    )
    .await
}
