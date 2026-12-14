//! Session turn activity state machine (OSC 7501 + resting activity + seen completions),
//! persisted atomically in `machine.sqlite:session_activity` & `seen_completions`.

use crate::db::MachineDb;
use crate::state::{now_iso, sha256_hex, StateDir};
use outpost_protocol::activity::{ActivityObservation, ActivityState, BlockedKind, SessionActivity};
use outpost_vt::osc7501::{ProgramStatusReport, ProgramStatusState};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Minimum interval between SQLite writes when only `updated_at` advances without a state change.
const ACTIVITY_PERSIST_INTERVAL: Duration = Duration::from_secs(15);

fn latest_ts(a: Option<&str>, b: Option<&str>) -> Option<String> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if x >= y { x } else { y }.to_owned()),
        (Some(x), None) => Some(x.to_owned()),
        (None, Some(y)) => Some(y.to_owned()),
        (None, None) => None,
    }
}

pub fn make_activity(
    state: ActivityState,
    blocked_kind: Option<BlockedKind>,
    progress: Option<u8>,
    updated_at: Option<String>,
    completion_id: Option<String>,
    detail: Option<String>,
) -> SessionActivity {
    SessionActivity {
        state,
        blocked_kind: if state == ActivityState::Waiting { blocked_kind } else { None },
        progress: if matches!(state, ActivityState::Working | ActivityState::Waiting) {
            progress
        } else {
            None
        },
        updated_at,
        completion_id: if state == ActivityState::Finished { completion_id } else { None },
        detail: detail.map(|d| d.chars().take(4096).collect()),
        observation: ActivityObservation::Current,
        observed_at: Some(now_iso()),
    }
}

pub fn same_activity(a: &SessionActivity, b: &SessionActivity) -> bool {
    a.state == b.state
        && a.blocked_kind == b.blocked_kind
        && a.progress == b.progress
        && a.completion_id == b.completion_id
        && a.detail == b.detail
}

/// Activity and its transition are one SQLite transaction, even on a crash.
pub fn save_activity(state: &StateDir, session_id: &str, act: &SessionActivity, seen: &[String]) {
    if let Ok(mut db) = MachineDb::open(state) {
        let _ = db.save_activity(session_id, act, seen);
    }
}

/// Activity shown for a session when no driver is running: unread `finished` or `error`, else `idle`
/// while preserving the persisted `updated_at` timestamp of the session's last real activity.
pub fn resting_activity(state: &StateDir, session_id: &str) -> SessionActivity {
    let mut last_updated_at = None;
    if let Ok(db) = MachineDb::open(state)
        && let Ok(Some((last, seen))) = db.read_activity(session_id)
    {
        if last.state == ActivityState::Finished
            && let Some(ref cid) = last.completion_id
            && !seen.iter().any(|s| s == cid)
        {
            return last;
        }
        if last.state == ActivityState::Error {
            return last;
        }
        last_updated_at = last.updated_at;
    }
    make_activity(ActivityState::Idle, None, None, last_updated_at, None, None)
}

/// Acknowledge a completion while no driver is running.
pub fn acknowledge_resting(state: &StateDir, session_id: &str, completion_id: &str) {
    if let Ok(db) = MachineDb::open(state)
        && let Ok(Some((last, mut seen))) = db.read_activity(session_id)
        && !seen.iter().any(|s| s == completion_id)
    {
        seen.push(completion_id.to_owned());
        save_activity(state, session_id, &last, &seen);
    }
}

/// Keys or clicks the user initiated, as opposed to automatic terminal reports
/// (focus in/out `\x1b[I`/`\x1b[O`, query replies, or passive mouse hover motion).
pub fn is_user_input(data: &[u8]) -> bool {
    crate::delivery::is_user_input_bytes(data)
}

struct RootProgramState {
    state: ProgramStatusState,
    kind: Option<BlockedKind>,
    progress: Option<u8>,
    detail: Option<String>,
    at: String,
}

struct CompletionRecord {
    id: String,
    at: String,
    detail: Option<String>,
}

/// Live terminal session activity tracker driven by OSC 7501 reports and user input.
pub struct TerminalActivity {
    state: StateDir,
    session_id: String,
    conversation: String,
    instance: String,
    root: Option<RootProgramState>,
    done_seq: u64,
    completion: Option<CompletionRecord>,
    seen: Vec<String>,
    running: bool,
    last_activity_at: Option<String>,
    last_persisted_instant: Option<Instant>,
    last_persisted_ts: Option<String>,
    last_persisted_state: Option<ActivityState>,
    current: SessionActivity,
}

impl TerminalActivity {
    pub fn new(state: StateDir, session_id: String, conversation: String) -> Self {
        let existing = MachineDb::open(&state)
            .ok()
            .and_then(|db| db.read_activity(&session_id).ok().flatten());
        let (last_activity_at, last_persisted_state, seen) = match existing {
            Some((act, seen)) => (act.updated_at, Some(act.state), seen),
            None => (None, None, Vec::new()),
        };
        Self {
            state,
            session_id,
            conversation,
            instance: Uuid::new_v4().to_string(),
            root: None,
            done_seq: 0,
            completion: None,
            seen,
            running: true,
            last_persisted_instant: None,
            last_persisted_ts: last_activity_at.clone(),
            last_persisted_state,
            current: make_activity(
                ActivityState::Idle,
                None,
                None,
                last_activity_at.clone(),
                None,
                None,
            ),
            last_activity_at,
        }
    }

    pub fn current(&self) -> &SessionActivity {
        &self.current
    }

    pub fn conversation(&self) -> &str {
        &self.conversation
    }

    pub fn set_conversation(&mut self, conv: String) {
        self.conversation = conv;
    }

    fn next_completion_id(&self, seq: u64) -> String {
        sha256_hex(format!("{}:{}:{}:{seq}", self.session_id, self.conversation, self.instance).as_bytes())
    }

    /// Apply one OSC 7501 report. Returns `Some(new_activity)` if the derived state changed.
    pub fn report_status(&mut self, report: &ProgramStatusReport) -> Option<SessionActivity> {
        // Sub-task reports (with `id`) never override the session's root turn state.
        if report.id.is_some() {
            return None;
        }
        if report.state == ProgramStatusState::Clear {
            self.root = None;
            self.completion = None;
            return self.publish();
        }

        let at = now_iso();
        self.last_activity_at = Some(at.clone());
        let detail = report.format_detail();
        if report.state == ProgramStatusState::Done {
            if self.root.as_ref().is_none_or(|r| r.state != ProgramStatusState::Done)
                || self.completion.is_none()
            {
                self.done_seq += 1;
                let id = self.next_completion_id(self.done_seq);
                self.completion = Some(CompletionRecord { id, at: at.clone(), detail: detail.clone() });
            } else if let Some(ref mut c) = self.completion {
                c.at = at.clone();
                c.detail = detail.clone();
            }
        } else if report.state != ProgramStatusState::Idle {
            // Latch an unacknowledged `done` across a subsequent `idle` report.
            self.completion = None;
        }

        let kind = match report.kind.as_deref() {
            Some("permission") => Some(BlockedKind::Permission),
            Some("question") => Some(BlockedKind::Question),
            Some("auth") => Some(BlockedKind::Auth),
            _ => None,
        };
        self.root = Some(RootProgramState {
            state: report.state,
            kind,
            progress: report.progress,
            detail,
            at,
        });
        self.publish()
    }

    pub fn on_user_input(&mut self) -> Option<SessionActivity> {
        self.last_activity_at = Some(now_iso());
        if self.current.state == ActivityState::Finished
            && let Some(cid) = self.current.completion_id.clone()
        {
            self.seen.push(cid);
            if self.seen.len() > 64 {
                let drain = self.seen.len() - 64;
                self.seen.drain(..drain);
            }
        }
        self.publish()
    }

    pub fn acknowledge(&mut self, completion_id: &str) -> (bool, Option<SessionActivity>) {
        if self.current.completion_id.as_deref() != Some(completion_id) {
            return (false, None);
        }
        self.seen.push(completion_id.to_owned());
        if self.seen.len() > 64 {
            let drain = self.seen.len() - 64;
            self.seen.drain(..drain);
        }
        (true, self.publish())
    }

    pub fn exited(&mut self) -> Option<SessionActivity> {
        self.running = false;
        let published = self.publish();
        if self.current.updated_at != self.last_persisted_ts
            || (self.last_persisted_state == Some(ActivityState::Error)
                && self.current.state != ActivityState::Error)
        {
            save_activity(&self.state, &self.session_id, &self.current, &self.seen);
            self.last_persisted_instant = Some(Instant::now());
            self.last_persisted_ts = self.current.updated_at.clone();
            self.last_persisted_state = Some(self.current.state);
        }
        published
    }

    fn derive(&self) -> SessionActivity {
        let Some(ref root) = self.root else {
            return make_activity(
                ActivityState::Idle,
                None,
                None,
                self.last_activity_at.clone(),
                None,
                None,
            );
        };
        let mapped = match root.state {
            ProgramStatusState::Idle | ProgramStatusState::Clear => ActivityState::Idle,
            ProgramStatusState::Working => ActivityState::Working,
            ProgramStatusState::Done => ActivityState::Finished,
            ProgramStatusState::Blocked => ActivityState::Waiting,
            ProgramStatusState::Error => ActivityState::Error,
        };
        let latest = latest_ts(Some(&root.at), self.last_activity_at.as_deref());
        if !self.running && matches!(mapped, ActivityState::Working | ActivityState::Waiting) {
            return make_activity(ActivityState::Idle, None, None, latest, None, None);
        }
        if matches!(mapped, ActivityState::Finished | ActivityState::Idle) {
            if let Some(ref c) = self.completion
                && !self.seen.iter().any(|s| s == &c.id)
            {
                return make_activity(
                    ActivityState::Finished,
                    None,
                    None,
                    Some(c.at.clone()),
                    Some(c.id.clone()),
                    c.detail.clone(),
                );
            }
            return make_activity(
                ActivityState::Idle,
                None,
                None,
                latest,
                None,
                if mapped == ActivityState::Idle { root.detail.clone() } else { None },
            );
        }
        make_activity(
            mapped,
            root.kind,
            root.progress,
            latest,
            None,
            root.detail.clone(),
        )
    }

    fn publish(&mut self) -> Option<SessionActivity> {
        let next = self.derive();
        if same_activity(&next, &self.current) {
            if next.updated_at != self.current.updated_at {
                self.current.updated_at = next.updated_at.clone();
                if self
                    .last_persisted_instant
                    .is_none_or(|t| t.elapsed() >= ACTIVITY_PERSIST_INTERVAL)
                {
                    save_activity(&self.state, &self.session_id, &self.current, &self.seen);
                    self.last_persisted_instant = Some(Instant::now());
                    self.last_persisted_ts = self.current.updated_at.clone();
                    self.last_persisted_state = Some(self.current.state);
                    return Some(self.current.clone());
                }
            }
            return None;
        }
        self.current = next.clone();
        save_activity(&self.state, &self.session_id, &next, &self.seen);
        self.last_persisted_instant = Some(Instant::now());
        self.last_persisted_ts = next.updated_at.clone();
        self.last_persisted_state = Some(next.state);
        Some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{StoredSession};
    use outpost_protocol::harness::HarnessId;
    use outpost_protocol::session::{DeliveryMode, LaunchSettings, SessionConfig};
    use std::collections::BTreeMap;

    #[test]
    fn osc_7501_activity_latches_finished_across_idle_and_acknowledges() {
        let tmp = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(tmp.path().join(".outpost"));
        let sid = Uuid::new_v4().to_string();
        let mut db = MachineDb::open(&state).unwrap();
        db.insert_session(
            &StoredSession {
                id: sid.clone(),
                name: "s".into(),
                tool: HarnessId::Claude,
                root_dir: "/tmp".into(),
                created_at: now_iso(),
                last_connected_at: None,
                storage: BTreeMap::new(),
                delivery: DeliveryMode::Auto,
                config: SessionConfig { revision: 1, launch: LaunchSettings::default() },
                conversation: None,
                conversations: vec![],
            },
            None,
        )
        .unwrap();

        let mut act = TerminalActivity::new(state.clone(), sid.clone(), "conv-1".into());
        let working = act
            .report_status(&ProgramStatusReport {
                state: ProgramStatusState::Working,
                id: None,
                app: Some("claude".into()),
                kind: None,
                progress: Some(50),
                title: None,
                msg: None,
            })
            .unwrap();
        assert_eq!(working.state, ActivityState::Working);
        assert_eq!(working.progress, Some(50));

        let done = act
            .report_status(&ProgramStatusReport {
                state: ProgramStatusState::Done,
                id: None,
                app: None,
                kind: None,
                progress: None,
                title: Some("Ready".into()),
                msg: None,
            })
            .unwrap();
        assert_eq!(done.state, ActivityState::Finished);
        let cid = done.completion_id.clone().unwrap();

        // Subsequent idle latches finished until acknowledged.
        assert!(act
            .report_status(&ProgramStatusReport {
                state: ProgramStatusState::Idle,
                id: None,
                app: None,
                kind: None,
                progress: None,
                title: None,
                msg: None,
            })
            .is_none());
        assert_eq!(act.current().state, ActivityState::Finished);

        // Resting activity while unacknowledged stays Finished.
        assert_eq!(resting_activity(&state, &sid).state, ActivityState::Finished);

        // User input acknowledges completion, returns to Idle, and preserves updated_at even at rest.
        let after = act.on_user_input().unwrap();
        assert_eq!(after.state, ActivityState::Idle);
        assert!(after.updated_at.is_some());
        let resting = resting_activity(&state, &sid);
        assert_eq!(resting.state, ActivityState::Idle);
        assert_eq!(resting.updated_at, after.updated_at);
        assert!(!act.acknowledge(&cid).0);

        // Reopening a fresh TerminalActivity restores persisted last_activity_at instead of clearing it.
        let reopened = TerminalActivity::new(state.clone(), sid.clone(), "conv-1".into());
        assert_eq!(reopened.current().updated_at, after.updated_at);
    }

    #[test]
    fn error_state_recovers_on_working_and_does_not_resurrect_after_clean_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(tmp.path().join(".outpost"));
        let sid = Uuid::new_v4().to_string();
        let mut db = MachineDb::open(&state).unwrap();
        db.insert_session(
            &StoredSession {
                id: sid.clone(),
                name: "s".into(),
                tool: HarnessId::Opencode,
                root_dir: "/tmp".into(),
                created_at: now_iso(),
                last_connected_at: None,
                storage: BTreeMap::new(),
                delivery: DeliveryMode::Auto,
                config: SessionConfig { revision: 1, launch: LaunchSettings::default() },
                conversation: None,
                conversations: vec![],
            },
            None,
        )
        .unwrap();

        let mut act = TerminalActivity::new(state.clone(), sid.clone(), "ses_1".into());
        let err = act
            .report_status(&ProgramStatusReport {
                state: ProgramStatusState::Error,
                id: None,
                app: Some("opencode".into()),
                kind: None,
                progress: None,
                title: None,
                msg: Some("boom".into()),
            })
            .unwrap();
        assert_eq!(err.state, ActivityState::Error);
        assert_eq!(resting_activity(&state, &sid).state, ActivityState::Error);

        // Live recovery back to Working clears Error immediately.
        let resumed = act
            .report_status(&ProgramStatusReport {
                state: ProgramStatusState::Working,
                id: None,
                app: Some("opencode".into()),
                kind: None,
                progress: None,
                title: None,
                msg: None,
            })
            .unwrap();
        assert_eq!(resumed.state, ActivityState::Working);

        // If a session exits in Error, then restarts cleanly and exits without reporting an error,
        // resting_activity must not resurrect the stale Error from the earlier run.
        let _ = act.report_status(&ProgramStatusReport {
            state: ProgramStatusState::Error,
            id: None,
            app: Some("opencode".into()),
            kind: None,
            progress: None,
            title: None,
            msg: None,
        });
        let _ = act.exited();
        assert_eq!(resting_activity(&state, &sid).state, ActivityState::Error);

        let mut restarted = TerminalActivity::new(state.clone(), sid.clone(), "ses_1".into());
        assert_eq!(restarted.current().state, ActivityState::Idle);
        let _ = restarted.exited();
        assert_eq!(resting_activity(&state, &sid).state, ActivityState::Idle);
    }
}
