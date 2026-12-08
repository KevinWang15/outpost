//! Message delivery queue for terminal sessions (`machine.sqlite:session_deliveries`),
//! typing waiting prompts into the coding tool once the agent is idle and nobody is typing.

use crate::db::{MachineDb, StoredDelivery, TranscriptMark};
use crate::error::{MachineError, MachineResult};
use crate::files::read_file;
use crate::state::StateDir;
use outpost_protocol::activity::{ActivityState, SessionActivity};
use outpost_protocol::files::{SessionFile, SessionFileSource};
use outpost_protocol::machine::{TerminalDelivery, TerminalDeliveryState};
use outpost_protocol::session::DeliveryMode;
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

pub const TYPING_PAUSE_MS: i64 = 3_000;
const START_LIMIT_MS: i64 = 60_000;
const ANSWER_LIMIT_MS: i64 = 10_000;
const IDLE_LIMIT_MS: i64 = 2_000;

#[derive(Clone, Debug, Default)]
pub struct TranscriptAnswer {
    pub ended: bool,
    pub reply: Option<String>,
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Actions returned by `Deliveries::tick()` for the terminal driver to perform.
#[derive(Debug, Default)]
pub struct DeliveryTickOutcome {
    pub text_to_type: Option<String>,
    pub waiting_changed: Option<u32>,
}

pub struct Deliveries {
    state: StateDir,
    session_id: String,
    items: Vec<StoredDelivery>,
    last_input_ms: i64,
    line_open: bool,
    drafts: HashSet<u64>,
    last_waiting: Option<u32>,
}

impl Deliveries {
    pub fn load(state: StateDir, session_id: String) -> Self {
        let items = MachineDb::open(&state)
            .ok()
            .and_then(|db| db.load_deliveries(&session_id).ok())
            .unwrap_or_default();
        Self {
            state,
            session_id,
            items,
            last_input_ms: 0,
            line_open: false,
            drafts: HashSet::new(),
            last_waiting: None,
        }
    }

    pub fn waiting_count(&self) -> u32 {
        self.items
            .iter()
            .filter(|i| i.state == TerminalDeliveryState::Waiting)
            .count() as u32
    }

    fn save(&mut self) -> Option<u32> {
        if let Ok(mut db) = MachineDb::open(&self.state) {
            let _ = db.save_deliveries(&self.session_id, &self.items);
        }
        let w = self.waiting_count();
        if self.last_waiting != Some(w) {
            self.last_waiting = Some(w);
            Some(w)
        } else {
            None
        }
    }

    pub fn add(
        &mut self,
        key: &str,
        text: &str,
        file_ids: &[String],
    ) -> MachineResult<(TerminalDelivery, Option<u32>)> {
        if let Some(existing) = self.items.iter().find(|i| i.key == key) {
            return Ok((existing.to_wire(), None));
        }
        let mut parts = Vec::new();
        if !text.is_empty() {
            parts.push(text.to_owned());
        }
        for fid in file_ids {
            let (_, path) = read_file(&self.state, &self.session_id, fid)?;
            parts.push(path.to_string_lossy().into_owned());
        }
        let prompt = parts.join("\n");
        let invalid_ctrl = prompt.chars().any(|c| {
            let code = c as u32;
            (code < 0x20 && c != '\n' && c != '\t') || (0x7f..=0x9f).contains(&code)
        });
        if prompt.trim().is_empty() || prompt.len() > 64 * 1024 || invalid_ctrl {
            return Err(MachineError::bad_request(
                "Enter a message of up to 64 KiB without terminal control characters.",
            ));
        }
        let item = StoredDelivery {
            key: key.to_owned(),
            text: prompt,
            state: TerminalDeliveryState::Waiting,
            reply: None,
            error: None,
            files: Vec::new(),
            forced: false,
            typed_at: None,
            mark: None,
            started: false,
            finished_at: None,
            idle: false,
        };
        let wire = item.to_wire();
        self.items.push(item);
        let changed = self.save();
        Ok((wire, changed))
    }

    pub fn remove(&mut self, key: &str) -> (bool, Option<u32>) {
        if let Some(pos) = self
            .items
            .iter()
            .position(|i| i.key == key && i.state == TerminalDeliveryState::Waiting)
        {
            self.items.remove(pos);
            return (true, self.save());
        }
        (false, None)
    }

    pub fn status(&self, keys: &[String]) -> Vec<TerminalDelivery> {
        let mut out = Vec::new();
        for key in keys {
            for item in self.items.iter().filter(|i| &i.key == key) {
                out.push(item.to_wire());
            }
        }
        out
    }

    pub fn record_published_file(&mut self, file: SessionFile, activity: &SessionActivity) {
        let Some(turn) = self
            .items
            .iter_mut()
            .find(|i| i.state == TerminalDeliveryState::Typed)
        else {
            return;
        };
        let Some(typed_at) = turn.typed_at else {
            return;
        };
        if file.source != SessionFileSource::Published {
            return;
        }
        let file_ms = file
            .created_at
            .parse::<jiff::Timestamp>()
            .map(|t| t.as_millisecond())
            .unwrap_or(0);
        if file_ms < typed_at {
            return;
        }
        if !matches!(activity.state, ActivityState::Working | ActivityState::Waiting) {
            return;
        }
        if turn.files.iter().any(|f| f.id == file.id) {
            return;
        }
        turn.started = true;
        turn.files.push(file);
        let _ = self.save();
    }

    /// Track user typing so queued prompts never paste onto an unfinished command line.
    pub fn on_input(&mut self, data: &[u8], now: i64) {
        self.last_input_ms = now;
        let mut i = 0;
        while i < data.len() {
            let b = data[i];
            if b == 0x1b {
                if data.get(i + 1) == Some(&b'[') {
                    i += 2;
                    while i < data.len() && !(0x40..=0x7e).contains(&data[i]) {
                        i += 1;
                    }
                    i = (i + 1).min(data.len());
                } else {
                    i = (i + 2).min(data.len());
                }
            } else if matches!(b, 0x0d | 0x0a | 0x03 | 0x15) {
                self.line_open = false;
                i += 1;
            } else if b >= 0x20 && b != 0x7f {
                self.line_open = true;
                i += 1;
            } else {
                i += 1;
            }
        }
    }

    pub fn set_draft(&mut self, viewer_id: u64, active: bool) {
        if active {
            self.drafts.insert(viewer_id);
        } else {
            self.drafts.remove(&viewer_id);
        }
    }

    pub fn deliver_now(&mut self) {
        if let Some(next) = self
            .items
            .iter_mut()
            .find(|i| i.state == TerminalDeliveryState::Waiting)
        {
            next.forced = true;
        }
        self.last_input_ms = 0;
    }

    pub fn exited(
        &mut self,
        answer_fn: impl Fn(Option<&TranscriptMark>, &str) -> TranscriptAnswer,
    ) -> Option<u32> {
        for item in &mut self.items {
            if item.state != TerminalDeliveryState::Typed {
                continue;
            }
            let ans = answer_fn(item.mark.as_ref(), &item.text);
            if ans.ended {
                item.state = TerminalDeliveryState::Done;
                item.error = None;
                item.reply = ans.reply;
            } else {
                item.state = TerminalDeliveryState::Failed;
                item.error = Some("The coding tool exited before replying.".into());
            }
        }
        self.save()
    }

    pub fn tick(
        &mut self,
        now: i64,
        mode: DeliveryMode,
        activity: &SessionActivity,
        mark_fn: impl FnOnce() -> Option<TranscriptMark>,
        answer_fn: impl Fn(Option<&TranscriptMark>, &str) -> TranscriptAnswer,
    ) -> DeliveryTickOutcome {
        let mut outcome = DeliveryTickOutcome::default();

        if let Some(idx) = self
            .items
            .iter()
            .position(|i| i.state == TerminalDeliveryState::Typed)
        {
            let settled = self.progress_typed(idx, now, activity, answer_fn);
            if settled {
                outcome.waiting_changed = self.save();
            } else {
                return outcome;
            }
        }

        let Some(next_idx) = self
            .items
            .iter()
            .position(|i| i.state == TerminalDeliveryState::Waiting)
        else {
            return outcome;
        };
        let forced = self.items[next_idx].forced;
        if mode == DeliveryMode::Manual && !forced {
            return outcome;
        }
        if !matches!(activity.state, ActivityState::Idle | ActivityState::Finished) {
            return outcome;
        }
        if !forced && (!self.drafts.is_empty() || self.line_open) {
            return outcome;
        }
        if now - self.last_input_ms < TYPING_PAUSE_MS {
            return outcome;
        }

        let mark = mark_fn();
        let text = {
            let item = &mut self.items[next_idx];
            item.state = TerminalDeliveryState::Typed;
            item.typed_at = Some(now);
            item.mark = mark;
            item.text.clone()
        };
        outcome.waiting_changed = self.save();
        outcome.text_to_type = Some(text);
        outcome
    }

    fn progress_typed(
        &mut self,
        idx: usize,
        now: i64,
        activity: &SessionActivity,
        answer_fn: impl Fn(Option<&TranscriptMark>, &str) -> TranscriptAnswer,
    ) -> bool {
        let item = &mut self.items[idx];
        if item.finished_at.is_none() {
            if matches!(activity.state, ActivityState::Working | ActivityState::Waiting) {
                item.started = true;
                return false;
            }
            if !item.started {
                if now - item.typed_at.unwrap_or(now) > START_LIMIT_MS {
                    item.state = TerminalDeliveryState::Failed;
                    item.error = Some("The coding tool did not start working on the message.".into());
                    return true;
                }
                return false;
            }
            if activity.state == ActivityState::Error {
                item.state = TerminalDeliveryState::Failed;
                item.error = Some(
                    activity
                        .detail
                        .clone()
                        .unwrap_or_else(|| "The turn failed.".into()),
                );
                return true;
            }
            item.finished_at = Some(now);
            item.idle = activity.state == ActivityState::Idle;
        }

        let ans = answer_fn(item.mark.as_ref(), &item.text);
        if ans.ended {
            item.state = TerminalDeliveryState::Done;
            item.error = None;
            item.reply = ans.reply;
            return true;
        }
        let finished_at = item.finished_at.unwrap_or(now);
        if item.idle && now - finished_at >= IDLE_LIMIT_MS {
            item.state = TerminalDeliveryState::Failed;
            item.error = Some("The turn was interrupted.".into());
            return true;
        }
        if now - finished_at >= ANSWER_LIMIT_MS {
            item.state = TerminalDeliveryState::Failed;
            item.error = Some(
                "The turn finished, but the coding tool's transcript does not record a reply."
                    .into(),
            );
            return true;
        }
        false
    }
}
