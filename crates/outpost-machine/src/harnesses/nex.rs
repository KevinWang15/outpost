//! Nex harness adapter: 8-hex JSONL sessions (`~/.config/nex/sessions/<id>.jsonl`),
//! clear/compact/undo replay, Linux `/proc/<pid>/fd` + `/proc/<pid>/task/*/children` open-session
//! discovery, `HC_TERMINAL_ID`, and content-hashed overlay `HOME` provider directory.

use crate::db::StoredSession;
use crate::error::{MachineError, MachineResult};
use crate::harnesses::{
    ChatLaunch, Harness, HistoryMessage, HistoryMessageKind, HistoryMessageRole, LaunchContext,
    NativeConversation, ProviderLaunch,
};
use crate::state::{ensure_private_dir, sha256_hex, write_if_changed, StateDir};
use crate::stores::{glob_confined, join_extracted_strings, timestamp_from_value, visit_lines, Scan, ScanCache};
use futures_util::future::BoxFuture;
use outpost_protocol::harness::{DriverKind, HarnessId};
use outpost_protocol::provider::Provider;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct NexHarness;

fn sessions_dir(home: &Path) -> PathBuf {
    home.join(".config/nex/sessions")
}

fn is_nex_session_filename(name: &str) -> Option<&str> {
    let stem = name.strip_suffix(".jsonl")?;
    (stem.len() == 8 && stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))).then_some(stem)
}

fn spoken_nex(msg: &Map<String, Value>) -> Option<(HistoryMessageRole, String)> {
    if msg.contains_key("tool_result") && !msg["tool_result"].is_null() {
        return None;
    }
    let content = msg.get("content").and_then(Value::as_str)?;
    if content.trim().is_empty() {
        return None;
    }
    match msg.get("role").and_then(Value::as_str)? {
        "assistant" => Some((HistoryMessageRole::Assistant, content.to_owned())),
        "user" => {
            if msg.get("synthetic").and_then(Value::as_bool) != Some(true) {
                Some((HistoryMessageRole::User, content.to_owned()))
            } else {
                content
                    .strip_prefix("[steer]\n")
                    .map(|rest| (HistoryMessageRole::User, rest.to_owned()))
            }
        }
        _ => None,
    }
}

/// Replay a Nex conversation with `clear`, `compact`, and `undo` applied (used by `agent nex`).
pub fn replay_nex_messages(home: &Path, conversation: &str) -> Vec<(HistoryMessageRole, String)> {
    if !HarnessId::Nex.valid_native_id(conversation) {
        return Vec::new();
    }
    let matches = glob_confined(&sessions_dir(home), &format!("{conversation}.jsonl"), None);
    let Some(path) = matches.first() else {
        return Vec::new();
    };
    let mut view: Vec<Map<String, Value>> = Vec::new();
    let mut summary_id: Option<String> = None;

    visit_lines(path, 0, |line| {
        let Some(rec) = line.record else {
            return true;
        };
        match rec.get("type").and_then(Value::as_str) {
            Some("clear") => view.clear(),
            Some("message") => {
                if let Some(msg) = rec.get("msg").and_then(Value::as_object) {
                    view.push(msg.clone());
                }
            }
            Some("compact") => {
                if let Some(summary) = rec.get("summary").and_then(Value::as_object) {
                    summary_id = summary.get("id").and_then(Value::as_str).map(str::to_owned);
                    let tail = if let Some(tail_from) = rec.get("tail_from").and_then(Value::as_str)
                        && let Some(pos) = view
                            .iter()
                            .position(|m| m.get("id").and_then(Value::as_str) == Some(tail_from))
                    {
                        view.split_off(pos)
                    } else {
                        Vec::new()
                    };
                    view.clear();
                    view.push(summary.clone());
                    view.extend(tail);
                }
            }
            Some("undo") => {
                if let Some(anchor) = rec.get("anchor_id").and_then(Value::as_str)
                    && let Some(pos) = view
                        .iter()
                        .position(|m| m.get("id").and_then(Value::as_str) == Some(anchor))
                {
                    view.truncate(pos);
                }
            }
            _ => {}
        }
        true
    });

    let mut out = Vec::new();
    for msg in &view {
        if let Some(pair) = spoken_nex(msg) {
            out.push(pair);
        } else if summary_id.is_some()
            && msg.get("id").and_then(Value::as_str) == summary_id.as_deref()
            && let Some(c) = msg.get("content").and_then(Value::as_str)
            && !c.trim().is_empty()
        {
            out.push((HistoryMessageRole::Assistant, c.to_owned()));
        }
    }
    out
}

fn ensure_symlink(target: &Path, link_path: &Path) {
    if std::fs::symlink_metadata(link_path).is_ok() {
        return;
    }
    #[cfg(unix)]
    {
        let _ = std::os::unix::fs::symlink(target, link_path);
    }
    #[cfg(windows)]
    {
        let is_dir = std::fs::symlink_metadata(target)
            .map(|m| m.is_dir())
            .unwrap_or(false);
        if is_dir {
            let _ = std::os::windows::fs::symlink_dir(target, link_path);
        } else {
            let _ = std::os::windows::fs::symlink_file(target, link_path);
        }
    }
}

/// Apply a reasoning effort override to a Nex `model[effort]` spec, replacing any prior bracketed
/// effort suffix and translating `"off"` to `"none"` for the Responses API.
fn apply_nex_reasoning_effort(model: &str, effort: &str) -> String {
    let base = if model.ends_with(']')
        && let Some(idx) = model.rfind('[')
        && idx > 0
    {
        &model[..idx]
    } else {
        model
    };
    let mapped = outpost_protocol::harness::map_reasoning_effort_for_harness(HarnessId::Nex, effort);
    format!("{base}[{mapped}]")
}

/// Build a content-hashed overlay `HOME` whose `.config/nex/config.json` overrides provider,
/// model, context window, and/or reasoning effort settings while symlinking real sessions and
/// config siblings.
fn prepare_nex_overlay_home(
    state: &StateDir,
    real_home: &Path,
    provider: Option<&Provider>,
    model: Option<&str>,
    context_window: Option<u64>,
    reasoning_effort: Option<&str>,
) -> MachineResult<PathBuf> {
    let real_nex_dir = real_home.join(".config/nex");
    let real_cfg_path = real_nex_dir.join("config.json");
    let mut base: Map<String, Value> = std::fs::read(&real_cfg_path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();

    let mut next_provider = base
        .get("provider")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    if let Some(provider) = provider {
        next_provider.insert("base_url".into(), json!(provider.base_url));
        next_provider.insert("api_key".into(), json!("${OUTPOST_PROVIDER_API_KEY}"));
        if let Some(m) = model {
            next_provider.insert("model".into(), json!(m));
        } else {
            next_provider.remove("model");
        }
    } else if let Some(m) = model {
        next_provider.insert("model".into(), json!(m));
    }
    if let Some(effort) = reasoning_effort
        && let Some(current_model) = next_provider
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    {
        next_provider.insert(
            "model".into(),
            json!(apply_nex_reasoning_effort(&current_model, effort)),
        );
    }
    if let Some(tokens) = context_window {
        next_provider.insert("context_windows".into(), json!({ ".*": tokens }));
    }
    base.insert("provider".into(), Value::Object(next_provider));

    let content = format!("{}\n", serde_json::to_string_pretty(&Value::Object(base))?);
    let hash = &sha256_hex(content.as_bytes())[..16];
    let overlay = state.path(format!("providers/nex/{hash}"));
    let overlay_cfg_dir = overlay.join(".config");
    let overlay_nex_dir = overlay_cfg_dir.join("nex");
    ensure_private_dir(&overlay_nex_dir)?;
    write_if_changed(&overlay_nex_dir.join("config.json"), content.as_bytes(), 0o600)?;

    let real_sessions = real_nex_dir.join("sessions");
    let _ = std::fs::create_dir_all(&real_sessions);
    ensure_symlink(&real_sessions, &overlay_nex_dir.join("sessions"));

    for (src, dst, skip) in [
        (real_nex_dir.as_path(), overlay_nex_dir.as_path(), "config.json"),
        (&real_home.join(".config"), overlay_cfg_dir.as_path(), "nex"),
        (real_home, overlay.as_path(), ".config"),
    ] {
        if let Ok(rd) = std::fs::read_dir(src) {
            for entry in rd.flatten() {
                let name = entry.file_name();
                if name.to_string_lossy() == skip {
                    continue;
                }
                ensure_symlink(&entry.path(), &dst.join(name));
            }
        }
    }
    Ok(overlay)
}

/// Build a content-hashed overlay `HOME` whose `.config/nex/config.json` points to the
/// 3rd-party provider (`api_key: "${OUTPOST_PROVIDER_API_KEY}"`) while symlinking real sessions.
pub fn prepare_nex_provider_home(
    state: &StateDir,
    real_home: &Path,
    provider: &Provider,
    model: Option<&str>,
) -> MachineResult<PathBuf> {
    prepare_nex_overlay_home(state, real_home, Some(provider), model, None, None)
}

#[cfg(target_os = "linux")]
fn scan_proc_open_nex(pid: u32, sessions_dir: &Path, depth: u8) -> Option<String> {
    if let Ok(rd) = std::fs::read_dir(format!("/proc/{pid}/fd")) {
        for entry in rd.flatten() {
            if let Ok(target) = std::fs::read_link(entry.path())
                && target.parent() == Some(sessions_dir)
                && let Some(name) = target.file_name().and_then(|s| s.to_str())
                && let Some(id) = is_nex_session_filename(name)
            {
                return Some(id.to_owned());
            }
        }
    }
    if depth >= 2 {
        return None;
    }
    if let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) {
        for task in tasks.flatten() {
            let children_path = task.path().join("children");
            if let Ok(text) = std::fs::read_to_string(children_path) {
                for tok in text.split_whitespace() {
                    if let Ok(child_pid) = tok.parse::<u32>()
                        && let Some(found) = scan_proc_open_nex(child_pid, sessions_dir, depth + 1)
                    {
                        return Some(found);
                    }
                }
            }
        }
    }
    None
}

impl Harness for NexHarness {
    fn id(&self) -> HarnessId {
        HarnessId::Nex
    }

    fn transcript(&self, session: &StoredSession, conversation: &str) -> Option<PathBuf> {
        if !self.valid_id(conversation) {
            return None;
        }
        let dir = sessions_dir(Path::new(&session.primary_storage_home()));
        glob_confined(&dir, &format!("{conversation}.jsonl"), None)
            .into_iter()
            .next()
    }

    fn open_conversation(&self, pid: u32, session: &StoredSession) -> Option<String> {
        #[cfg(target_os = "linux")]
        {
            let dir = sessions_dir(Path::new(&session.primary_storage_home()));
            scan_proc_open_nex(pid, &dir, 0)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (pid, session);
            None
        }
    }

    fn history_paths(&self, home: &Path) -> Vec<PathBuf> {
        glob_confined(&sessions_dir(home), "*.jsonl", None)
            .into_iter()
            .filter(|p| {
                p.file_name()
                    .and_then(|s| s.to_str())
                    .and_then(is_nex_session_filename)
                    .is_some()
            })
            .collect()
    }

    fn history_session(
        &self,
        path: &Path,
        home: &Path,
        _scan: &Scan,
        _cache: &ScanCache,
    ) -> MachineResult<NativeConversation> {
        let dir = sessions_dir(home);
        let rel = path
            .strip_prefix(&dir)
            .map_err(|_| MachineError::bad_request("Invalid Nex history path"))?;
        let parts: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if parts.len() != 1 || is_nex_session_filename(&parts[0]).is_none() {
            return Err(MachineError::bad_request("Invalid Nex history path"));
        }
        let mut header: Option<Map<String, Value>> = None;
        visit_lines(path, 0, |line| {
            header = line.record;
            false
        });
        let header = header
            .filter(|h| h.get("type").and_then(Value::as_str) == Some("session"))
            .ok_or_else(|| MachineError::bad_request("Invalid Nex session file"))?;
        let id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_owned();
        Ok(NativeConversation {
            id,
            root: header
                .get("cwd")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned(),
            created: timestamp_from_value(header.get("time")),
            updated: None,
            history: vec![path.to_path_buf()],
            storage: self.storage(home.to_string_lossy().into_owned()),
            format: String::new(),
            forked_from: None,
        })
    }

    fn history_messages(&self, record: &Map<String, Value>, _format: &str) -> Vec<HistoryMessage> {
        let at = timestamp_from_value(record.get("time"));
        if record.get("type").and_then(Value::as_str) == Some("compact")
            && let Some(summary) = record.get("summary").and_then(Value::as_object)
        {
            let text = summary
                .get("content")
                .map(join_extracted_strings)
                .unwrap_or_default();
            if !text.trim().is_empty() {
                return vec![HistoryMessage::new(
                    HistoryMessageRole::Assistant,
                    text,
                    at,
                    None,
                    HistoryMessageKind::Summary,
                    summary.get("id").and_then(Value::as_str).map(str::to_owned),
                )];
            }
            return Vec::new();
        }
        if record.get("type").and_then(Value::as_str) != Some("message") {
            return Vec::new();
        }
        let Some(msg) = record.get("msg").and_then(Value::as_object) else {
            return Vec::new();
        };
        let ident = msg.get("id").and_then(Value::as_str).map(str::to_owned);
        if let Some(tr) = msg.get("tool_result").and_then(Value::as_object) {
            let text = tr
                .get("content")
                .map(join_extracted_strings)
                .unwrap_or_default();
            if !text.trim().is_empty() {
                return vec![HistoryMessage::new(
                    HistoryMessageRole::Tool,
                    text,
                    at,
                    None,
                    HistoryMessageKind::ToolResult,
                    ident,
                )];
            }
            return Vec::new();
        }
        if let Some((role, text)) = spoken_nex(msg) {
            return vec![HistoryMessage::new(
                role,
                text,
                at,
                None,
                HistoryMessageKind::Message,
                ident,
            )];
        }
        Vec::new()
    }

    fn ends_turn(&self, record: &Map<String, Value>, _format: &str) -> bool {
        if record.get("type").and_then(Value::as_str) != Some("message") {
            return false;
        }
        let Some(msg) = record.get("msg").and_then(Value::as_object) else {
            return false;
        };
        if msg.get("role").and_then(Value::as_str) != Some("assistant") {
            return false;
        }
        let has_calls = msg
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        let text = msg
            .get("content")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        // Nex asks the model to continue after either form of trailing colon.
        !has_calls && !text.is_empty() && !text.ends_with([':', '：'])
    }

    fn terminal_environment(&self, launch: &LaunchContext) -> BTreeMap<String, String> {
        let mut env = BTreeMap::new();
        env.insert(
            "HC_TERMINAL_ID".into(),
            format!("outpost-{}", launch.session.id),
        );
        env
    }

    fn configure_launch(&self, launch: &mut LaunchContext, _driver: DriverKind) -> MachineResult<()> {
        if launch.provider.is_some() {
            return Ok(());
        }
        let model = launch
            .session
            .config
            .launch
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let context_window = launch.session.config.launch.context_window;
        let reasoning_effort = launch
            .session
            .config
            .launch
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if model.is_none() && context_window.is_none() && reasoning_effort.is_none() {
            return Ok(());
        }
        let real_home = PathBuf::from(launch.session.primary_storage_home());
        let overlay = prepare_nex_overlay_home(
            &launch.state,
            &real_home,
            None,
            model,
            context_window,
            reasoning_effort,
        )?;
        launch
            .environment
            .insert("HOME".into(), overlay.to_string_lossy().into_owned());
        Ok(())
    }

    fn provider<'a>(
        &'a self,
        launch: &'a LaunchContext,
        provider: &'a Provider,
    ) -> BoxFuture<'a, MachineResult<ProviderLaunch>> {
        Box::pin(async move {
            let model = launch
                .session
                .config
                .launch
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    provider
                        .model
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                });
            let reasoning_effort = launch
                .session
                .config
                .launch
                .reasoning_effort
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let real_home = PathBuf::from(launch.session.primary_storage_home());
            let overlay = prepare_nex_overlay_home(
                &launch.state,
                &real_home,
                Some(provider),
                model,
                launch.session.config.launch.context_window,
                reasoning_effort,
            )?;
            let mut env = BTreeMap::new();
            env.insert("HOME".into(), overlay.to_string_lossy().into_owned());
            env.insert("OUTPOST_PROVIDER_API_KEY".into(), provider.api_key.clone());
            Ok(ProviderLaunch { env, ..Default::default() })
        })
    }

    fn resume(&self, session: &StoredSession, conversation: &str) -> Vec<String> {
        if self.transcript(session, conversation).is_some() {
            vec!["-r".into(), conversation.to_owned()]
        } else {
            Vec::new()
        }
    }

    fn chat_resumable(&self, session: &StoredSession, conversation: &str) -> bool {
        self.transcript(session, conversation).is_some()
    }

    fn chat(
        &self,
        state: &StateDir,
        executable: &Path,
        _launch: Option<&LaunchContext>,
    ) -> MachineResult<ChatLaunch> {
        Ok(ChatLaunch {
            command: vec![
                state.executable_path().to_string_lossy().into_owned(),
                "agent".into(),
                "nex".into(),
                executable.to_string_lossy().into_owned(),
            ],
            env: BTreeMap::new(),
        })
    }

    fn is_interactive_invocation(&self, args: &[String]) -> bool {
        if args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-h" | "--help" | "-V" | "--version" | "-v" | "-version"
            )
        }) {
            return false;
        }
        if let Some(first) = args.first()
            && matches!(first.as_str(), "acp" | "ls" | "update")
        {
            return false;
        }
        let mut i = 0usize;
        while i < args.len() {
            let arg = &args[i];
            if arg == "-p"
                || arg == "--profile"
                || ((arg == "-r" || arg == "--resume")
                    && args
                        .get(i + 1)
                        .is_some_and(|next| HarnessId::Nex.valid_native_id(next)))
            {
                i += 2;
            } else if !arg.starts_with('-') {
                return false;
            } else {
                i += 1;
            }
        }
        true
    }
}
