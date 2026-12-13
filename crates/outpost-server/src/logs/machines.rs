//! Machine activity events reader (`events` RPC with monotonic integer `seq` cursors stored in
//! `outpost.sqlite:machine_log_cursors`). Coalesces concurrent wakeups per `(user_id, target_id)`
//! and runs a 60-second background sweep across all active owners.

use crate::activity_bus::{ActivityBus, LogInput};
use crate::auth::{Deployment, Owner};
use crate::machines::Machines;
use crate::sessions::{resolve_target, SessionClient, TargetContext};
use dashmap::DashMap;
use outpost_protocol::activity::ActivityState;
use outpost_protocol::harness::DriverKind;
use outpost_protocol::logs::{LogDetailValue, LogKind, LogLevel};
use outpost_protocol::machine::{MachineEvent, MachineEvents};
use rusqlite::{params, OptionalExtension};
use serde_json::json;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct MachineCursorState {
    cursor: Option<i64>,
    session_names: HashMap<String, String>,
    reachable: Option<bool>,
    reading: bool,
    again: bool,
}

pub struct MachineEventLog {
    deployment: Arc<Deployment>,
    machines: Arc<Machines>,
    sessions: SessionClient,
    activity: Arc<ActivityBus>,
    multiplex_dir: Option<PathBuf>,
    states: DashMap<String, MachineCursorState>,
    cancel: CancellationToken,
}

impl MachineEventLog {
    pub fn new(
        deployment: Arc<Deployment>,
        machines: Arc<Machines>,
        activity: Arc<ActivityBus>,
        multiplex_dir: Option<PathBuf>,
    ) -> Arc<Self> {
        Arc::new(Self {
            deployment,
            machines,
            sessions: SessionClient,
            activity,
            multiplex_dir,
            states: DashMap::new(),
            cancel: CancellationToken::new(),
        })
    }

    pub fn start(self: &Arc<Self>) {
        let this = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                tokio::select! {
                    _ = this.cancel.cancelled() => return,
                    _ = interval.tick() => {
                        this.sweep().await;
                    }
                }
            }
        });
    }

    pub fn close(&self) {
        self.cancel.cancel();
    }

    async fn sweep(self: &Arc<Self>) {
        let owners = match self.deployment.background_owners().await {
            Ok(o) => o,
            Err(_) => return,
        };
        for owner in owners {
            if let Ok(targets) = self.deployment.db.list_targets(owner.user_id.clone()).await {
                for target in targets {
                    self.read(owner.clone(), target.id().to_owned());
                }
            }
        }
    }

    pub async fn forget_target(&self, owner: &Owner, target_id: &str) {
        let key = format!("{}\0{target_id}", owner.user_id);
        self.states.remove(&key);
        let uid = owner.user_id.clone();
        let tid = target_id.to_owned();
        let _ = self
            .deployment
            .db
            .write(move |conn| {
                conn.execute(
                    "DELETE FROM machine_log_cursors WHERE user_id = ?1 AND target_id = ?2",
                    params![uid, tid],
                )?;
                Ok(())
            })
            .await;
    }

    /// Trigger an asynchronous event drain for `(owner, target_id)`. Concurrent requests
    /// coalesce into a single follow-up drain.
    pub fn read(self: &Arc<Self>, owner: Owner, target_id: String) {
        if self.cancel.is_cancelled() {
            return;
        }
        let key = format!("{}\0{target_id}", owner.user_id);
        {
            let mut entry = self.states.entry(key.clone()).or_default();
            if entry.reading {
                entry.again = true;
                return;
            }
            entry.reading = true;
        }
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                this.drain(&owner, &target_id, &key).await;
                let run_again = if let Some(mut st) = this.states.get_mut(&key) {
                    if st.again && !this.cancel.is_cancelled() {
                        st.again = false;
                        true
                    } else {
                        st.reading = false;
                        false
                    }
                } else {
                    false
                };
                if !run_again {
                    break;
                }
            }
        });
    }

    async fn load_cursor(&self, user_id: &str, target_id: &str) -> Result<Option<i64>, String> {
        let uid = user_id.to_owned();
        let tid = target_id.to_owned();
        self.deployment
            .db
            .read(move |conn| {
                conn.query_row(
                    "SELECT last_event_seq FROM machine_log_cursors WHERE user_id = ?1 AND target_id = ?2",
                    params![uid, tid],
                    |r| r.get::<_, i64>(0),
                )
                .optional()
                .map_err(Into::into)
            })
            .await
            .map_err(|e| e.message)
    }

    async fn save_cursor(&self, user_id: &str, target_id: &str, seq: i64) -> Result<(), String> {
        let uid = user_id.to_owned();
        let tid = target_id.to_owned();
        self.deployment
            .db
            .write(move |conn| {
                conn.execute(
                    "INSERT INTO machine_log_cursors (user_id, target_id, last_event_seq)
                     VALUES (?1, ?2, ?3)
                     ON CONFLICT(user_id, target_id) DO UPDATE SET last_event_seq = excluded.last_event_seq",
                    params![uid, tid, seq],
                )?;
                Ok(())
            })
            .await
            .map_err(|e| e.message)
    }

    async fn drain(&self, owner: &Owner, target_id: &str, key: &str) {
        let ctx = match resolve_target(
            &self.deployment,
            &self.machines,
            self.multiplex_dir.clone(),
            owner,
            target_id,
        )
        .await
        {
            Ok(c) => c,
            Err(_) => return,
        };
        let target_name = ctx.target.name().to_owned();

        let mut cursor = self.states.get(key).and_then(|s| s.cursor);
        if cursor.is_none() {
            match self.load_cursor(&owner.user_id, target_id).await {
                Ok(c) => cursor = c,
                Err(err) => {
                    self.activity.record(
                        owner,
                        LogInput::info(
                            LogKind::Machine,
                            "event-cursor-error",
                            format!("Could not read the activity log cursor for {target_name}: {err}"),
                        )
                        .level(LogLevel::Error)
                        .machine(target_id, &target_name),
                    );
                    return;
                }
            }
        }

        let mut more = true;
        while more && !self.cancel.is_cancelled() {
            let args = match cursor {
                Some(after) => json!({ "after": after }),
                None => json!({ "after": serde_json::Value::Null }),
            };
            match ctx
                .machine
                .call::<MachineEvents>("events", args, Duration::from_secs(30), None)
                .await
            {
                Ok(page) => {
                    for event in page.events {
                        self.record_event(owner, &ctx, target_id, &target_name, key, event)
                            .await;
                    }
                    cursor = Some(page.cursor);
                    more = page.more;
                }
                Err(err) => {
                    let was_unreachable = self
                        .states
                        .get(key)
                        .and_then(|s| s.reachable)
                        == Some(false);
                    if !was_unreachable {
                        self.activity.record(
                            owner,
                            LogInput::info(
                                LogKind::Machine,
                                "unreachable",
                                format!("{target_name} is not reachable: {}", err.message),
                            )
                            .level(LogLevel::Warning)
                            .machine(target_id, &target_name)
                            .detail("error", LogDetailValue::String(err.message)),
                        );
                    }
                    if let Some(mut st) = self.states.get_mut(key) {
                        st.reachable = Some(false);
                    }
                    return;
                }
            }
        }

        let was_unreachable = self
            .states
            .get(key)
            .and_then(|s| s.reachable)
            == Some(false);
        if was_unreachable {
            self.activity.record(
                owner,
                LogInput::info(
                    LogKind::Machine,
                    "reachable",
                    format!("{target_name} is reachable again"),
                )
                .machine(target_id, &target_name),
            );
        }
        if let Some(mut st) = self.states.get_mut(key) {
            st.reachable = Some(true);
            st.cursor = cursor;
        }
        if let Some(seq) = cursor
            && let Err(err) = self.save_cursor(&owner.user_id, target_id, seq).await
        {
            self.activity.record(
                owner,
                LogInput::info(
                    LogKind::Machine,
                    "event-cursor-error",
                    format!("Could not save the activity log cursor for {target_name}: {err}"),
                )
                .level(LogLevel::Error)
                .machine(target_id, &target_name),
            );
        }
    }

    async fn session_name(&self, ctx: &TargetContext, key: &str, session_id: &str) -> String {
        if let Some(name) = self
            .states
            .get(key)
            .and_then(|s| s.session_names.get(session_id).cloned())
        {
            return name;
        }
        if let Ok(list) = self.sessions.list(ctx, None).await
            && let Some(mut st) = self.states.get_mut(key)
        {
            for s in list {
                st.session_names.insert(s.id, s.name);
            }
            if let Some(name) = st.session_names.get(session_id) {
                return name.clone();
            }
        }
        session_id.chars().take(8).collect()
    }

    async fn record_event(
        &self,
        owner: &Owner,
        ctx: &TargetContext,
        target_id: &str,
        target_name: &str,
        key: &str,
        event: MachineEvent,
    ) {
        let place = |d: DriverKind| match d {
            DriverKind::Terminal => "in a terminal",
            DriverKind::Chat => "in chat",
        };
        let driver_str = |d: DriverKind| match d {
            DriverKind::Terminal => "terminal",
            DriverKind::Chat => "chat",
        };
        let state_str = |s: ActivityState| match s {
            ActivityState::Working => "working",
            ActivityState::Waiting => "waiting",
            ActivityState::Idle => "idle",
            ActivityState::Finished => "finished",
            ActivityState::Error => "error",
            ActivityState::Unknown => "unknown",
        };

        let input = match event {
            MachineEvent::Activity { at, session, state, previous, blocked_kind, detail } => {
                let sname = self.session_name(ctx, key, &session).await;
                let desc = match state {
                    ActivityState::Working => "is working".to_owned(),
                    ActivityState::Waiting => "is waiting for you".to_owned(),
                    ActivityState::Idle => "is idle".to_owned(),
                    ActivityState::Finished => "finished its turn".to_owned(),
                    ActivityState::Error => match detail.as_deref() {
                        Some(d) if !d.is_empty() => format!("stopped with an error: {d}"),
                        _ => "stopped with an error".to_owned(),
                    },
                    ActivityState::Unknown => "is in a state Outpost cannot track".to_owned(),
                };
                let mut inp = LogInput::info(LogKind::Agent, "status", format!("{sname} {desc}"))
                    .time(at)
                    .level(if state == ActivityState::Error {
                        LogLevel::Error
                    } else {
                        LogLevel::Info
                    })
                    .machine(target_id, target_name)
                    .session(&session, &sname)
                    .detail("state", LogDetailValue::String(state_str(state).into()))
                    .detail(
                        "previous",
                        previous
                            .map(|p| LogDetailValue::String(state_str(p).into()))
                            .unwrap_or(LogDetailValue::Null),
                    )
                    .detail(
                        "detail",
                        detail.map(LogDetailValue::String).unwrap_or(LogDetailValue::Null),
                    );
                if let Some(kind) = blocked_kind {
                    let value = match kind {
                        outpost_protocol::activity::BlockedKind::Permission => "permission",
                        outpost_protocol::activity::BlockedKind::Question => "question",
                        outpost_protocol::activity::BlockedKind::Auth => "auth",
                    };
                    inp = inp.detail("blockedKind", LogDetailValue::String(value.into()));
                }
                inp
            }
            MachineEvent::Started { at, session, driver } => {
                let sname = self.session_name(ctx, key, &session).await;
                LogInput::info(
                    LogKind::Session,
                    "started",
                    format!("{sname} started {}", place(driver)),
                )
                .time(at)
                .machine(target_id, target_name)
                .session(&session, &sname)
                .detail("driver", LogDetailValue::String(driver_str(driver).into()))
            }
            MachineEvent::Conversation { at, session, driver, conversation, previous } => {
                let sname = self.session_name(ctx, key, &session).await;
                LogInput::info(
                    LogKind::Session,
                    "conversation",
                    format!("{sname} moved to conversation {conversation} {}", place(driver)),
                )
                .time(at)
                .machine(target_id, target_name)
                .session(&session, &sname)
                .detail("driver", LogDetailValue::String(driver_str(driver).into()))
                .detail("conversation", LogDetailValue::String(conversation))
                .detail(
                    "previous",
                    previous.map(LogDetailValue::String).unwrap_or(LogDetailValue::Null),
                )
            }
            MachineEvent::Exited { at, session, driver, code } => {
                let sname = self.session_name(ctx, key, &session).await;
                let suffix = match code {
                    Some(c) if c != 0 => format!(" (exit code {c})"),
                    _ => String::new(),
                };
                LogInput::info(
                    LogKind::Session,
                    "exited",
                    format!("{sname} stopped {}{suffix}", place(driver)),
                )
                .time(at)
                .level(if code.is_some_and(|c| c != 0) {
                    LogLevel::Warning
                } else {
                    LogLevel::Info
                })
                .machine(target_id, target_name)
                .session(&session, &sname)
                .detail("driver", LogDetailValue::String(driver_str(driver).into()))
                .detail(
                    "code",
                    code.map(|c| LogDetailValue::Number(c as f64))
                        .unwrap_or(LogDetailValue::Null),
                )
            }
        };
        self.activity.record(owner, input);
    }
}
