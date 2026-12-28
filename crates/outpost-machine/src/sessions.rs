//! Session management on the machine backed by `machine.sqlite` (WAL) and native OS locks.
//!
//! Handles creation idempotency receipts, Git worktree forking, optimistic-concurrency edits,
//! conversation ownership transfer/reclaim, deletion reconciliation, and live driver probing.

use crate::activity::{acknowledge_resting, resting_activity};
use crate::db::{
    normalize_launch_settings, record_event_best_effort, CreationReceipt, MachineDb,
    StoredConversation, StoredSession,
};
use crate::drivers::{driver_status, stop_driver};
use crate::error::{MachineError, MachineResult};
use crate::files::remove_session_files;
use crate::harnesses::get_harness;
use crate::ipc;
use crate::providers::session_provider;
use crate::proxies::session_proxy;
use crate::state::{
    expand_home_path, now_iso, sha256_hex, validate_shell_args, which, ShellArgsProblem, StateDir,
};
use outpost_protocol::error::{ErrorCode, ErrorField};
use outpost_protocol::harness::{args_select_session, HarnessId};
use outpost_protocol::machine::MachineEvent;
use outpost_protocol::provider::{provider_compatibility_warning, provider_model_warning};
use outpost_protocol::session::{
    Conversation, DeliveryMode, LaunchSettings, MovedToSession, Session, SessionConfig,
    SessionInput, SessionStatus, SessionUpdate,
};
use outpost_protocol::validate::{is_hex_lower, Patch};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::time::Duration;
use uuid::Uuid;

const MAX_CONVERSATIONS: usize = 200;

/// Resolve the native store directory a session uses for `tool`.
pub fn session_storage_for(session: &StoredSession, tool: HarnessId) -> String {
    if session.tool == tool {
        return session.primary_storage_home();
    }
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    for (k, v) in &session.config.launch.env {
        env.insert(k.clone(), v.clone());
    }
    get_harness(tool).home(&env, Some(Path::new(&session.root_dir)))
}

fn owns_conversation(
    session: &StoredSession,
    tool: HarnessId,
    storage_home: &str,
    conversation_id: &str,
) -> bool {
    session_storage_for(session, tool) == storage_home
        && session
            .conversations
            .iter()
            .any(|c| c.tool == tool && c.id == conversation_id && c.moved_to.is_none())
}

pub fn find_conversation_owner<'a>(
    sessions: &'a [StoredSession],
    tool: HarnessId,
    storage_home: &str,
    conversation_id: &str,
    except_session_id: Option<&str>,
) -> Option<&'a StoredSession> {
    sessions.iter().find(|cand| {
        except_session_id.is_none_or(|ex| cand.id != ex)
            && owns_conversation(cand, tool, storage_home, conversation_id)
    })
}

/// Move `conversation` into `session_id` (updating `moved_to` on any previous owner sharing the
/// same `(tool, storage_home)`). Returns `true` if state changed.
pub fn switch_conversation_in_list(
    sessions: &mut [StoredSession],
    session_id: &str,
    conversation: &str,
    replacing: bool,
) -> MachineResult<bool> {
    let target_idx = sessions
        .iter()
        .position(|s| s.id == session_id)
        .ok_or_else(|| MachineError::not_found("Session not found"))?;
    let target_tool = sessions[target_idx].tool;
    if !get_harness(target_tool).valid_id(conversation) {
        return Err(MachineError::conflict(
            "The coding tool reported an invalid conversation ID.",
        ));
    }
    {
        let target = &mut sessions[target_idx];
        let latest = target.current_conversation().cloned();
        if let Some(ref cur) = latest
            && cur.id == conversation
            && cur.moved_to.is_none()
            && target.conversation.as_deref() == Some(conversation)
        {
            return Ok(false);
        }
        target.conversations.retain(|item| {
            let same_new = item.id == conversation && item.tool == target_tool;
            let drop_replaced = replacing
                && latest
                    .as_ref()
                    .is_some_and(|l| item.id == l.id && item.tool == l.tool);
            !same_new && !drop_replaced
        });
        target.conversations.push(StoredConversation {
            id: conversation.to_owned(),
            tool: target_tool,
            started_at: now_iso(),
            moved_to: None,
        });
        if target.conversations.len() > MAX_CONVERSATIONS {
            let excess = target.conversations.len() - MAX_CONVERSATIONS;
            target.conversations.drain(..excess);
        }
        target.conversation = Some(conversation.to_owned());
    }

    let target_storage = sessions[target_idx].primary_storage_home();
    let target_id = sessions[target_idx].id.clone();
    for (idx, other) in sessions.iter_mut().enumerate() {
        if idx == target_idx {
            continue;
        }
        if session_storage_for(other, target_tool) != target_storage {
            continue;
        }
        for item in &mut other.conversations {
            if item.moved_to.is_none() && item.tool == target_tool && item.id == conversation {
                item.moved_to = Some(target_id.clone());
            }
        }
    }
    Ok(true)
}

/// Record that the running coding tool switched to `conversation`.
pub async fn follow_conversation(
    state: &StateDir,
    session_id: &str,
    driver: outpost_protocol::harness::DriverKind,
    conversation: &str,
    replacing: bool,
) -> MachineResult<()> {
    let _guard = state.lock("registry", Duration::from_secs(15)).await?;
    let mut db = MachineDb::open(state)?;
    let mut all = db.list_sessions()?;
    let previous = all
        .iter()
        .find(|s| s.id == session_id)
        .ok_or_else(|| MachineError::not_found("Session not found"))?
        .conversation
        .clone();
    let changed = switch_conversation_in_list(&mut all, session_id, conversation, replacing)?;
    if changed {
        db.save_sessions_atomic(&all)?;
        record_event_best_effort(
            state,
            MachineEvent::Conversation {
                at: now_iso(),
                session: session_id.to_owned(),
                driver,
                conversation: conversation.to_owned(),
                previous,
            },
        );
    }
    Ok(())
}

pub async fn describe_session(
    state: &StateDir,
    record: &StoredSession,
    all_sessions: &[StoredSession],
) -> MachineResult<Session> {
    let drivers = driver_status(state, &record.id).await?;
    let running = drivers.terminal.as_ref().or(drivers.chat.as_ref());
    let conversations: Vec<Conversation> = record
        .conversations
        .iter()
        .map(|item| {
            let moved_to = item.moved_to.as_ref().map(|owner_id| {
                let name = all_sessions
                    .iter()
                    .find(|s| s.id == *owner_id)
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| "another session".into());
                MovedToSession { id: owner_id.clone(), name }
            });
            Conversation {
                id: item.id.clone(),
                tool: item.tool,
                started_at: item.started_at.clone(),
                moved_to,
            }
        })
        .collect();
    let status = match running {
        Some(r) if r.clients > 0 => SessionStatus::Attached,
        Some(_) => SessionStatus::Detached,
        None if record.last_connected_at.is_some() => SessionStatus::Stopped,
        None => SessionStatus::Ready,
    };
    let driver = if drivers.terminal.is_some() {
        Some(outpost_protocol::harness::DriverKind::Terminal)
    } else if drivers.chat.is_some() {
        Some(outpost_protocol::harness::DriverKind::Chat)
    } else {
        None
    };
    let activity = running
        .map(|r| r.activity.clone())
        .unwrap_or_else(|| resting_activity(state, &record.id));
    Ok(Session {
        id: record.id.clone(),
        name: record.name.clone(),
        tool: record.tool,
        root_dir: record.root_dir.clone(),
        created_at: record.created_at.clone(),
        last_connected_at: record.last_connected_at.clone(),
        storage: record.storage.clone(),
        delivery: record.delivery,
        config: record.config.clone(),
        conversation: record.current_conversation().map(|c| c.id.clone()),
        conversations,
        status,
        driver,
        running_revision: running.map(|r| u64::from(r.revision)),
        activity,
        pending_prompts: 0,
    })
}

pub async fn list_sessions(state: &StateDir) -> MachineResult<Vec<Session>> {
    let db = MachineDb::open(state)?;
    let all = db.list_sessions()?;
    let mut out = Vec::with_capacity(all.len());
    for rec in &all {
        out.push(describe_session(state, rec, &all).await?);
    }
    out.sort_by(|a, b| b.last_used_at().cmp(a.last_used_at()).then_with(|| a.id.cmp(&b.id)));
    Ok(out)
}

pub async fn get_session(state: &StateDir, id: &str) -> MachineResult<Session> {
    let db = MachineDb::open(state)?;
    let all = db.list_sessions()?;
    let rec = all
        .iter()
        .find(|s| s.id == id)
        .ok_or_else(|| MachineError::not_found("Session not found"))?;
    describe_session(state, rec, &all).await
}

fn validate_launch(state: &StateDir, launch: &LaunchSettings, tool: HarnessId) -> MachineResult<()> {
    if let Some(ref proxy_id) = launch.proxy {
        let _ = session_proxy(state, proxy_id)?;
    }
    if let Some(ref provider_id) = launch.provider {
        let resolved = session_provider(state, provider_id)?;
        if let Some(problem) = provider_compatibility_warning(resolved.api, tool) {
            return Err(MachineError::bad_request(problem).with_field(ErrorField::Provider));
        }
        if let Some(problem) = provider_model_warning(
            resolved.model.as_deref(),
            resolved.api,
            tool,
            launch.model.as_deref(),
        ) {
            return Err(MachineError::bad_request(problem).with_field(ErrorField::Model));
        }
    }
    let payload_size = serde_json::to_vec(&serde_json::json!({
        "env": &launch.env,
        "args": &launch.args,
        "mcpServers": &launch.mcp_servers,
    }))
    .map(|v| v.len())
    .unwrap_or(0);
    if payload_size > 32 * 1024 {
        return Err(MachineError::bad_request(
            "Environment variables, arguments and MCP servers must fit within 32 KiB.",
        ));
    }
    if let Some(problem) = validate_shell_args(&launch.args, None) {
        return match problem {
            ShellArgsProblem::MissingShell => Err(MachineError::conflict(
                "Bash is missing on this machine. Ask an administrator to install it.",
            )),
            ShellArgsProblem::SyntaxError(err) => Err(MachineError::bad_request(format!(
                "Invalid Bash argument syntax: {err}"
            ))
            .with_field(ErrorField::Args)),
        };
    }
    Ok(())
}

fn ensure_unique_name(
    sessions: &[StoredSession],
    name: &str,
    except_id: Option<&str>,
) -> MachineResult<()> {
    let needle = name.to_ascii_lowercase();
    if sessions
        .iter()
        .any(|s| except_id.is_none_or(|ex| s.id != ex) && s.name.to_ascii_lowercase() == needle)
    {
        return Err(MachineError::conflict(
            "A session with this name already exists on this machine. Choose another name.",
        )
        .with_field(ErrorField::Name));
    }
    Ok(())
}

async fn create_worktree(source: &str, destination: &Path, branch: &str) -> MachineResult<()> {
    let git = which("git", None).ok_or_else(|| {
        MachineError::conflict(
            "Git is missing on this machine. Install Git before forking a session.",
        )
    })?;
    if destination.exists() {
        return Err(MachineError::conflict(
            "The worktree directory already exists. Choose a new directory.",
        )
        .with_field(ErrorField::RootDir));
    }
    let run_git = |args: Vec<String>| {
        let git = git.clone();
        let source = source.to_owned();
        async move {
            let fut = tokio::process::Command::new(&git)
                .arg("-C")
                .arg(&source)
                .args(&args)
                .stdin(std::process::Stdio::null())
                .output();
            let output = tokio::time::timeout(Duration::from_secs(90), fut)
                .await
                .map_err(|_| {
                    MachineError::new(
                        504,
                        "Git worktree creation timed out. Check the machine before retrying.",
                    )
                })?
                .map_err(|e| MachineError::conflict(format!("Could not run git: {e}")))?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                let detail = if !stderr.is_empty() { stderr } else { stdout };
                let tail: String = detail
                    .chars()
                    .rev()
                    .take(4096)
                    .collect::<String>()
                    .chars()
                    .rev()
                    .collect();
                return Err(MachineError::conflict(format!(
                    "Could not create Git worktree: {tail}"
                ))
                .with_field(ErrorField::Branch));
            }
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        }
    };
    let checked = run_git(vec![
        "check-ref-format".into(),
        "--branch".into(),
        branch.to_owned(),
    ])
    .await?;
    if checked != branch {
        return Err(MachineError::bad_request("Enter a literal new Git branch name.")
            .with_field(ErrorField::Branch));
    }
    run_git(vec![
        "worktree".into(),
        "add".into(),
        "-b".into(),
        branch.to_owned(),
        "--".into(),
        destination.to_string_lossy().into_owned(),
        "HEAD".into(),
    ])
    .await?;
    Ok(())
}

pub async fn create_session(
    state: &StateDir,
    input: SessionInput,
    creation_key: Option<&str>,
) -> MachineResult<Session> {
    input.validate()?;
    if let Some(key) = creation_key
        && !is_hex_lower(key, 64)
    {
        return Err(MachineError::bad_request("Invalid creation request identity."));
    }

    let worktree = if let Some(ref fork) = input.fork {
        let db = MachineDb::open(state)?;
        let source = db.require_session(&fork.session)?;
        if let Some(ref branch) = fork.branch {
            if branch.is_empty() || branch != branch.trim() || branch.len() > 256 {
                return Err(MachineError::bad_request("Enter a valid new Git branch name.")
                    .with_field(ErrorField::Branch));
            }
            Some((source.root_dir, branch.clone()))
        } else {
            None
        }
    } else {
        None
    };

    let launch = normalize_launch_settings(input.to_launch());
    let fingerprint_payload = serde_json::json!({
        "name": input.name,
        "rootDir": input.root_dir,
        "createDirectory": if worktree.is_some() { None } else { input.create_directory },
        "tool": input.tool,
        "launch": &launch,
        "worktree": worktree.as_ref().map(|(s, b)| serde_json::json!({ "source": s, "branch": b })),
    });
    let fingerprint = sha256_hex(&serde_json::to_vec(&fingerprint_payload)?);

    let _creation_guard = state.lock("creation", Duration::from_secs(60)).await?;
    {
        let db = MachineDb::open(state)?;
        if let Some(key) = creation_key
            && let Some(receipt) = db.get_creation_receipt(key)?
        {
            if receipt.fingerprint != fingerprint {
                return Err(MachineError::conflict(
                    "This creation request was already used with different session settings.",
                ));
            }
            let all = db.list_sessions()?;
            let existing = all.iter().find(|s| s.id == receipt.session_id).ok_or_else(|| {
                MachineError::gone("The session from this creation request has been deleted.")
            })?;
            return describe_session(state, existing, &all).await;
        }
        let all = db.list_sessions()?;
        ensure_unique_name(&all, input.name.trim(), None)?;
    }

    validate_launch(state, &launch, input.tool)?;
    let expanded = expand_home_path(&input.root_dir);
    if !expanded.is_absolute() {
        return Err(
            MachineError::bad_request("Root directory must be absolute or begin with ~/")
                .with_field(ErrorField::RootDir),
        );
    }

    let adapter = get_harness(input.tool);
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    for (k, v) in &launch.env {
        env.insert(k.clone(), v.clone());
    }
    let path_env = env.get("PATH").map(String::as_str);
    let executable = which(adapter.command(), path_env).ok_or_else(|| {
        MachineError::conflict(format!(
            "{} is missing on this machine. Check Software on the machine page and your login PATH.",
            adapter.command()
        ))
    })?;

    if let Some((ref source, ref branch)) = worktree {
        create_worktree(source, &expanded, branch).await?;
    } else if input.create_directory == Some(true) {
        std::fs::create_dir_all(&expanded)?;
    }

    if !expanded.is_dir() {
        return Err(MachineError::bad_request(
            "The directory does not exist on this machine. Create it, or choose an existing one.",
        )
        .with_code(ErrorCode::DirectoryMissing)
        .with_field(ErrorField::RootDir));
    }

    let root = std::fs::canonicalize(&expanded)?
        .to_string_lossy()
        .into_owned();
    let storage = adapter.storage(adapter.home(&env, Some(Path::new(&root))));
    let created_at = now_iso();
    let mut record = StoredSession {
        id: Uuid::new_v4().to_string(),
        name: input.name.trim().to_owned(),
        tool: input.tool,
        root_dir: root.clone(),
        created_at: created_at.clone(),
        last_connected_at: None,
        storage,
        delivery: DeliveryMode::Auto,
        config: SessionConfig { revision: 1, launch },
        conversation: None,
        conversations: Vec::new(),
    };

    let conversation = if args_select_session(input.tool, &record.config.launch.args) {
        None
    } else {
        let create_env =
            crate::launch::create_environment_for(state, &record, adapter, &executable).await?;
        match adapter.create(&root, &create_env, &executable).await {
            Ok(c) => c,
            Err(err) => {
                if worktree.is_some() {
                    return Err(MachineError::conflict(format!(
                        "Worktree created at {root}, but session creation failed: {}",
                        err.message
                    )));
                }
                return Err(err);
            }
        }
    };

    record.conversations = conversation
        .as_ref()
        .map(|cid| {
            vec![StoredConversation {
                id: cid.clone(),
                tool: input.tool,
                started_at: created_at,
                moved_to: None,
            }]
        })
        .unwrap_or_default();
    record.conversation = conversation;

    let _reg_guard = state.lock("registry", Duration::from_secs(15)).await?;
    let mut db = MachineDb::open(state)?;
    let existing = db.list_sessions()?;
    ensure_unique_name(&existing, &record.name, None)?;
    let receipt = creation_key.map(|k| CreationReceipt {
        request_key: k.to_owned(),
        fingerprint,
        session_id: record.id.clone(),
    });
    db.insert_session(&record, receipt.as_ref())?;
    let all = db.list_sessions()?;
    describe_session(state, &record, &all).await
}

pub async fn update_session(
    state: &StateDir,
    id: &str,
    update: SessionUpdate,
) -> MachineResult<Session> {
    update.validate()?;
    let resolved_root = match update.root_dir {
        Patch::Set(ref dir) => {
            let expanded = expand_home_path(dir);
            if !expanded.is_absolute() {
                return Err(MachineError::bad_request(
                    "Root directory must be absolute or begin with ~/",
                )
                .with_field(ErrorField::RootDir));
            }
            if !expanded.is_dir() {
                return Err(MachineError::bad_request("Root directory does not exist.")
                    .with_field(ErrorField::RootDir));
            }
            Some(std::fs::canonicalize(&expanded)?.to_string_lossy().into_owned())
        }
        Patch::Unchanged => None,
    };

    let _reg_guard = state.lock("registry", Duration::from_secs(15)).await?;
    let mut db = MachineDb::open(state)?;
    let mut all = db.list_sessions()?;
    let idx = all
        .iter()
        .position(|s| s.id == id)
        .ok_or_else(|| MachineError::not_found("Session not found"))?;
    if all[idx].config.revision != update.revision {
        return Err(MachineError::conflict(
            "This session changed; review the new settings.",
        ));
    }
    if let Patch::Set(ref name) = update.name {
        let trimmed = name.trim();
        ensure_unique_name(&all, trimmed, Some(id))?;
        all[idx].name = trimmed.to_owned();
    }
    if let Patch::Set(delivery) = update.delivery {
        all[idx].delivery = delivery;
    }

    let previous_tool = all[idx].tool;
    let next_tool = match update.tool {
        Patch::Set(t) => t,
        Patch::Unchanged => previous_tool,
    };
    let tool_changed = next_tool != previous_tool;

    let current_launch = all[idx].config.launch.clone();
    let mut next_launch = current_launch.clone();
    if let Patch::Set(v) = update.instructions {
        next_launch.instructions = v;
    }
    if let Patch::Set(v) = update.model {
        next_launch.model = v;
    }
    if let Patch::Set(v) = update.context_window {
        next_launch.context_window = v;
    }
    if let Patch::Set(v) = update.reasoning_effort {
        next_launch.reasoning_effort = v;
    }
    if let Patch::Set(v) = update.mode {
        next_launch.mode = v;
    }
    if let Patch::Set(v) = update.mcp_servers {
        next_launch.mcp_servers = v;
    }
    if let Patch::Set(v) = update.args {
        next_launch.args = v;
    }
    if let Patch::Set(v) = update.env {
        next_launch.env = v;
    }
    if let Patch::Set(v) = update.proxy {
        next_launch.proxy = v;
    }
    if let Patch::Set(v) = update.provider {
        next_launch.provider = v;
    }
    next_launch = normalize_launch_settings(next_launch);
    let launch_changed = next_launch != normalize_launch_settings(current_launch.clone());
    if launch_changed || tool_changed {
        validate_launch(state, &next_launch, next_tool)?;
    }

    let next_root = resolved_root.unwrap_or_else(|| all[idx].root_dir.clone());
    let root_changed = next_root != all[idx].root_dir;
    let previous_conv = all[idx].current_conversation().map(|c| c.id.clone());

    all[idx].tool = next_tool;
    all[idx].root_dir = next_root.clone();

    let next_adapter = get_harness(next_tool);
    let storage_key = &next_adapter.definition().storage_key;
    let storage_changed = |key: &str| next_launch.env.get(key) != current_launch.env.get(key);
    if tool_changed || storage_changed(storage_key)
        || (next_tool == HarnessId::Opencode && storage_changed("XDG_DATA_HOME"))
    {
        let mut env: BTreeMap<String, String> = std::env::vars().collect();
        for (k, v) in &next_launch.env {
            env.insert(k.clone(), v.clone());
        }
        all[idx].storage = next_adapter.storage(next_adapter.home(&env, Some(Path::new(&next_root))));
    }

    let next_conv = match update.conversation {
        Patch::Set(c) => c,
        Patch::Unchanged if tool_changed => {
            all[idx].latest_conversation_for(next_tool).map(|c| c.id.clone())
        }
        Patch::Unchanged => previous_conv.clone(),
    };

    if let Some(ref cid) = next_conv
        && !next_adapter.valid_id(cid)
    {
        return Err(MachineError::bad_request(format!(
            "Invalid conversation ID for {}: expected {}.",
            next_adapter.definition().label,
            next_tool.native_id_hint()
        )));
    }

    let conv_changed = next_conv != previous_conv;
    match next_conv {
        None => {
            all[idx].conversation = None;
        }
        Some(ref cid) if conv_changed || tool_changed => {
            switch_conversation_in_list(&mut all, id, cid, false)?;
        }
        Some(_) => {}
    }

    if tool_changed || root_changed || launch_changed || conv_changed {
        all[idx].config = SessionConfig {
            revision: all[idx].config.revision + 1,
            launch: next_launch,
        };
    }

    db.save_sessions_atomic(&all)?;
    let updated = all[idx].clone();
    describe_session(state, &updated, &all).await
}

pub async fn switch_session(
    state: &StateDir,
    id: &str,
    conversation: &str,
    reclaim: bool,
) -> MachineResult<Session> {
    let _sess_lock = state.lock(&format!("session-{id}"), Duration::from_secs(60)).await?;
    let drivers = driver_status(state, id).await?;
    if drivers.terminal.is_some() || drivers.chat.is_some() {
        return Err(MachineError::conflict(
            "Stop the session before switching its conversation.",
        ));
    }
    if reclaim {
        let db = MachineDb::open(state)?;
        let all = db.list_sessions()?;
        let cur = all
            .iter()
            .find(|s| s.id == id)
            .ok_or_else(|| MachineError::not_found("Session not found"))?;
        if let Some(entry) = cur.conversations.iter().find(|c| c.id == conversation) {
            let storage_home = session_storage_for(cur, entry.tool);
            if let Some(holder) =
                find_conversation_owner(&all, entry.tool, &storage_home, &entry.id, Some(&cur.id))
            {
                let hd = driver_status(state, &holder.id).await?;
                if hd.terminal.is_some() || hd.chat.is_some() {
                    return Err(MachineError::conflict(format!(
                        "Stop \"{}\" before moving this conversation back here.",
                        holder.name
                    )));
                }
            }
        }
    }

    let _reg_guard = state.lock("registry", Duration::from_secs(15)).await?;
    let mut db = MachineDb::open(state)?;
    let mut all = db.list_sessions()?;
    let idx = all
        .iter()
        .position(|s| s.id == id)
        .ok_or_else(|| MachineError::not_found("Session not found"))?;
    let entry = all[idx]
        .conversations
        .iter()
        .find(|c| c.id == conversation)
        .cloned()
        .ok_or_else(|| MachineError::not_found("This conversation is not in the session."))?;
    if entry.moved_to.is_some() && !reclaim {
        return Err(MachineError::conflict(
            "This conversation moved to another session.",
        ));
    }
    if entry.tool != all[idx].tool {
        let storage_home = session_storage_for(&all[idx], entry.tool);
        all[idx].tool = entry.tool;
        all[idx].storage = get_harness(entry.tool).storage(storage_home);
        all[idx].config.revision += 1;
    }
    switch_conversation_in_list(&mut all, id, &entry.id, false)?;
    db.save_sessions_atomic(&all)?;
    let updated = all[idx].clone();
    describe_session(state, &updated, &all).await
}

pub async fn new_session_conversation(state: &StateDir, id: &str) -> MachineResult<Session> {
    let _sess_lock = state.lock(&format!("session-{id}"), Duration::from_secs(60)).await?;
    let drivers = driver_status(state, id).await?;
    if drivers.terminal.is_some() || drivers.chat.is_some() {
        return Err(MachineError::conflict(
            "Stop the session before starting a new conversation.",
        ));
    }
    let record = MachineDb::open(state)?.require_session(id)?;
    let adapter = get_harness(record.tool);
    let mut env: BTreeMap<String, String> = std::env::vars().collect();
    for (k, v) in &record.config.launch.env {
        env.insert(k.clone(), v.clone());
    }
    for (k, v) in &record.storage {
        env.insert(k.clone(), v.clone());
    }
    let executable = which(adapter.command(), env.get("PATH").map(String::as_str)).ok_or_else(|| {
        MachineError::conflict(format!(
            "{} is missing on this machine. Check Software on the machine page and your login PATH.",
            adapter.command()
        ))
    })?;
    let create_env =
        crate::launch::create_environment_for(state, &record, adapter, &executable).await?;
    let conversation = adapter.create(&record.root_dir, &create_env, &executable).await?;

    let _reg_guard = state.lock("registry", Duration::from_secs(15)).await?;
    let mut db = MachineDb::open(state)?;
    let mut all = db.list_sessions()?;
    let idx = all
        .iter()
        .position(|s| s.id == id)
        .ok_or_else(|| MachineError::not_found("Session not found"))?;
    if let Some(cid) = conversation {
        switch_conversation_in_list(&mut all, id, &cid, false)?;
    } else {
        all[idx].conversation = None;
    }
    db.save_sessions_atomic(&all)?;
    let updated = all[idx].clone();
    describe_session(state, &updated, &all).await
}

pub async fn delete_session(state: &StateDir, id: &str) -> MachineResult<()> {
    let _sess_lock = state.lock(&format!("session-{id}"), Duration::from_secs(60)).await?;
    let drivers = driver_status(state, id).await?;
    if drivers.terminal.is_some() || drivers.chat.is_some() {
        return Err(MachineError::conflict(
            "Stop the session or exit the coding tool before deleting it.",
        ));
    }

    {
        let _reg_guard = state.lock("registry", Duration::from_secs(15)).await?;
        let mut db = MachineDb::open(state)?;
        let all = db.list_sessions()?;
        if !all.iter().any(|s| s.id == id) {
            return Err(MachineError::not_found("Session not found"));
        }
        let mut surviving: Vec<StoredSession> =
            all.into_iter().filter(|s| s.id != id).collect();

        // Reconcile any conversations in surviving sessions whose `moved_to` pointed to `id`.
        struct OrphanRef {
            sess_idx: usize,
            conv_idx: usize,
            is_current: bool,
            started_at: String,
        }
        let mut orphaned: HashMap<(HarnessId, String, String), Vec<OrphanRef>> = HashMap::new();
        for (sess_idx, other) in surviving.iter().enumerate() {
            let active_id = other.current_conversation().map(|c| c.id.clone());
            for (conv_idx, entry) in other.conversations.iter().enumerate() {
                if entry.moved_to.as_deref() != Some(id) {
                    continue;
                }
                let storage = session_storage_for(other, entry.tool);
                let is_current =
                    active_id.as_deref() == Some(entry.id.as_str()) && entry.tool == other.tool;
                orphaned
                    .entry((entry.tool, storage, entry.id.clone()))
                    .or_default()
                    .push(OrphanRef {
                        sess_idx,
                        conv_idx,
                        is_current,
                        started_at: entry.started_at.clone(),
                    });
            }
        }
        for ((tool, storage, conv_id), mut refs) in orphaned {
            if let Some(holder) =
                find_conversation_owner(&surviving, tool, &storage, &conv_id, None)
            {
                let holder_id = holder.id.clone();
                for r in refs {
                    surviving[r.sess_idx].conversations[r.conv_idx].moved_to =
                        Some(holder_id.clone());
                }
                continue;
            }
            refs.sort_by(|a, b| {
                b.is_current
                    .cmp(&a.is_current)
                    .then_with(|| b.started_at.cmp(&a.started_at))
            });
            let winner = &refs[0];
            let winner_id = surviving[winner.sess_idx].id.clone();
            surviving[winner.sess_idx].conversations[winner.conv_idx].moved_to = None;
            for r in &refs[1..] {
                surviving[r.sess_idx].conversations[r.conv_idx].moved_to = Some(winner_id.clone());
            }
        }

        db.delete_session(id, &surviving)?;
    }

    for rel in [
        StateDir::terminal_socket_rel(id),
        StateDir::chat_socket_rel(id),
        format!("logs/{id}.log"),
        format!("logs/{id}.chat.log"),
        format!("clipboard/{id}"),
        format!("integrations/opencode/{id}.md"),
    ] {
        let p = state.path(&rel);
        if p.is_dir() {
            let _ = std::fs::remove_dir_all(&p);
        } else {
            let _ = std::fs::remove_file(&p);
        }
    }
    remove_session_files(state, id).await?;
    Ok(())
}

pub async fn terminate_session(state: &StateDir, id: &str) -> MachineResult<Session> {
    let _sess_lock = state.lock(&format!("session-{id}"), Duration::from_secs(60)).await?;
    let _ = MachineDb::open(state)?.require_session(id)?;
    stop_driver(state, id).await;
    get_session(state, id).await
}

pub async fn acknowledge_session(
    state: &StateDir,
    id: &str,
    completion_id: &str,
) -> MachineResult<Session> {
    if !is_hex_lower(completion_id, 64) {
        return Err(MachineError::bad_request("Invalid completion ID"));
    }
    let _ = MachineDb::open(state)?.require_session(id)?;
    let drivers = driver_status(state, id).await?;
    if drivers.terminal.is_some() {
        let _ = ipc::request(
            state,
            &StateDir::terminal_socket_rel(id),
            &serde_json::json!({ "type": "acknowledge", "completionId": completion_id }),
            Duration::from_secs(5),
        )
        .await?;
    } else if drivers.chat.is_some() {
        let _ = ipc::request(
            state,
            &StateDir::chat_socket_rel(id),
            &serde_json::json!({ "type": "seen", "completionId": completion_id }),
            Duration::from_secs(5),
        )
        .await?;
    } else {
        acknowledge_resting(state, id, completion_id);
    }
    get_session(state, id).await
}

pub async fn touch_session(state: &StateDir, id: &str) -> MachineResult<()> {
    let _reg_guard = state.lock("registry", Duration::from_secs(15)).await?;
    let mut db = MachineDb::open(state)?;
    db.touch_session(id)
}
