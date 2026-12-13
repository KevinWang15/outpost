//! Remote session operations shared by the native clients. UI state and
//! authentication live with the caller. Only validated IDs reach a path.
use crate::{
    ServiceError,
    api::{self, Call},
    auth::{MAX_SAFE_INTEGER, parse, text, valid_id},
    creation::target_path,
    error::Result,
    types::is_harness_id,
};
use outpost_protocol::session::{
    Session, SessionSettings, SessionTodo, SessionTodoInput, SessionUpdate,
};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
#[derive(Debug, Deserialize)]
pub struct Details {
    pub session: Session,
    pub conversations: BTreeMap<String, String>,
    pub remembered: BTreeMap<String, Vec<String>>,
}

/// A saved session: what the restart question shows.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Saved {
    pub name: String,
    pub tool: String,
    pub tool_label: String,
    pub root_dir: String,
    pub restart: bool,
    pub command: String,
    pub working: bool,
}

/// Parse and validate JSON source into `SessionSettings` locally via `outpost-protocol`.
pub fn parse_session_source(source: &str) -> Result<SessionSettings> {
    let settings: SessionSettings = serde_json::from_str(source).map_err(|err| {
        ServiceError::new(format!("This is not valid JSON: {err}")).with_status(400)
    })?;
    settings.validate()?;
    Ok(settings)
}

#[derive(Debug, Clone)]
pub struct RemoteSession(String);
impl RemoteSession {
    pub fn new(target_id: &str, session_id: &str) -> Result<Self> {
        if !valid_id(session_id) {
            return Err(ServiceError::new("Choose a session."));
        }
        Ok(Self(format!(
            "{}/sessions/{session_id}",
            target_path(target_id)?
        )))
    }
    pub fn get(&self) -> Call {
        Call::get(&self.0)
    }
    pub fn update(&self, update: &SessionUpdate) -> Result<Call> {
        update.validate()?;
        Ok(Call::new(Method::PATCH, &self.0).json(serde_json::to_value(update)?))
    }
    pub fn terminate(&self) -> Call {
        Call::post(format!("{}/terminate", self.0))
    }
    pub fn todo(&self) -> Call {
        Call::get(format!("{}/todo", self.0))
    }
    pub fn save_todo(&self, input: &SessionTodoInput) -> Result<Call> {
        input.validate()?;
        Ok(Call::new(Method::PUT, format!("{}/todo", self.0)).json(serde_json::to_value(input)?))
    }
}
pub fn details(value: Option<Value>) -> Result<Details> {
    let resp: Details = parse(value, "Invalid session response.")?;
    if resp.session.config.revision > MAX_SAFE_INTEGER as u64
        || !resp
            .conversations
            .keys()
            .chain(resp.remembered.keys())
            .all(|tool| is_harness_id(tool))
    {
        return Err(ServiceError::new("Invalid session response."));
    }

    Ok(resp)
}
pub fn saved(value: Option<Value>) -> Result<Saved> {
    let saved: Saved = parse(value, "Invalid session response.")?;
    if !is_harness_id(&saved.tool) || !text(&saved.tool_label, 80) {
        return Err(ServiceError::new("Invalid session response."));
    }
    Ok(saved)
}
pub fn todo(value: Option<Value>) -> Result<SessionTodo> {
    parse(value, "Invalid session TODO response.")
}
#[derive(Serialize, Deserialize)]
pub struct Suggestions {
    pub directories: Vec<String>,
    pub truncated: bool,
}
pub fn directories_call(target_id: &str, prefix: &str) -> Result<Call> {
    Ok(Call::get(format!(
        "{}/directories?path={}",
        target_path(target_id)?,
        api::encode(prefix)
    )))
}
pub fn directories(value: Option<Value>) -> Result<Suggestions> {
    let invalid = "Invalid directory suggestions.";
    let found: Suggestions = parse(value, invalid)?;
    if found.directories.len() > 200 || !found.directories.iter().all(|dir| text(dir, 4096)) {
        return Err(ServiceError::new(invalid));
    }
    Ok(found)
}
/// A fork's suggested name, as the web suggests it (`forkName` in shared/sessionSettings.ts):
/// `name (fork)`, then `name (fork 2)`, … until no session in `taken` has it, ignoring case.
pub fn fork_name(name: &str, taken: &[String]) -> String {
    let used: Vec<String> = taken.iter().map(|t| t.to_lowercase()).collect();
    (1..)
        .map(|n| {
            let suffix = if n == 1 {
                " (fork)".to_owned()
            } else {
                format!(" (fork {n})")
            };
            let base: String = name.chars().take(80 - suffix.chars().count()).collect();
            format!("{}{suffix}", base.trim_end())
        })
        .find(|candidate| !used.contains(&candidate.to_lowercase()))
        .unwrap()
}

/// A fork's suggested worktree, as the web suggests it (`worktreePath`): the source
/// directory with the branch in dash case after it.
pub fn worktree_path(root: &str, branch: &str) -> String {
    let chars: Vec<char> = branch.trim().chars().collect();
    let mut split = String::new();
    for (i, &c) in chars.iter().enumerate() {
        if i > 0 && c.is_ascii_uppercase() {
            let before = chars[i - 1];
            if before.is_ascii_lowercase()
                || before.is_ascii_digit()
                || (before.is_ascii_uppercase()
                    && chars.get(i + 1).is_some_and(|n| n.is_ascii_lowercase()))
            {
                split.push('-');
            }
        }
        split.push(c);
    }
    let mut suffix = String::new();
    for c in split.to_lowercase().chars() {
        if c.is_alphanumeric() {
            suffix.push(c);
        } else if !suffix.ends_with('-') {
            suffix.push('-');
        }
    }
    let suffix = suffix.trim_matches('-');
    if suffix.is_empty() {
        return String::new();
    }
    let root = root.trim_end_matches('/');
    format!("{}-{suffix}", if root.is_empty() { "/" } else { root })
}
