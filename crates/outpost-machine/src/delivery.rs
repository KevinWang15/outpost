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
use outpost_protocol::terminal::{DeliveryWaitReason, PendingDelivery, MAX_PENDING_DELIVERIES};
use std::collections::{HashSet, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

pub const TYPING_PAUSE_MS: i64 = 3_000;
const START_LIMIT_MS: i64 = 60_000;
const ANSWER_LIMIT_MS: i64 = 10_000;
const IDLE_LIMIT_MS: i64 = 2_000;
const MAX_TRACKED_CHARS: usize = 4096;

#[derive(Clone, Debug, Default)]
pub struct TranscriptAnswer {
    pub ended: bool,
    pub reply: Option<String>,
}

/// Wire snapshot of waiting terminal deliveries and why they are paused (if at all).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeliveryStatus {
    pub waiting: u32,
    pub reason: Option<DeliveryWaitReason>,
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
    pub status_changed: Option<DeliveryStatus>,
}

/// Classified tokens from raw PTY terminal input bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputAction {
    /// Automatic terminal report/reply (focus in/out, DA/DSR/CPR, OSC/DCS/APC/PM/SOS).
    TerminalReport,
    /// Mouse report (SGR `\x1b[<...M/m`, X10 `\x1b[M...`, or URXVT `\x1b[...M`).
    Mouse { motion: bool },
    /// Non-typing navigation/control/shortcut key (arrows, SS3, alt-screen scroll, Esc, Ctrl+O, etc.).
    ControlKey,
    /// Printable character typed into the input line.
    Char { whitespace: bool },
    /// Delete one character (Backspace, DEL, Delete key, CSI 127 u).
    Backspace,
    /// Delete one word backward (Ctrl+W, Alt+Backspace, CSI 119;5u, CSI 127;3u).
    DeleteWord,
    /// Submit or clear the input line (`\r`, `\n`, Ctrl+C, Ctrl+U, Ctrl+D, unmodified CSI 13 u).
    ClearLine,
    /// Bracketed paste delimiters (`\x1b[200~` / `\x1b[201~`).
    PasteStart,
    PasteEnd,
}

fn parse_ascii_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.is_empty() {
        return None;
    }
    let mut val = 0u32;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        val = val.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(val)
}

fn classify_csi_u(params: &[u8]) -> InputAction {
    let mut parts = params.split(|&b| b == b';');
    let first = parts.next().unwrap_or_default();
    let code_bytes = first.split(|&b| b == b':').next().unwrap_or_default();
    let Some(codepoint) = parse_ascii_u32(code_bytes) else {
        return InputAction::ControlKey;
    };
    let mut mods = 1u32;
    let mut event_type = 1u32;
    if let Some(second) = parts.next() {
        let mut sub = second.split(|&b| b == b':');
        if let Some(m) = sub.next().and_then(parse_ascii_u32) {
            mods = m;
        }
        if let Some(ev) = sub.next().and_then(parse_ascii_u32) {
            event_type = ev;
        }
    }
    // Ignore Kitty key-release events.
    if event_type == 3 {
        return InputAction::ControlKey;
    }
    match (codepoint, mods) {
        (13, 1) => InputAction::ClearLine,
        (127 | 8, 1) => InputAction::Backspace,
        (127 | 8, 3) | (119, 5) => InputAction::DeleteWord,
        (99 | 117 | 100, 5) => InputAction::ClearLine,
        (cp, 1 | 2) if cp >= 0x20 && cp != 0x7f => match char::from_u32(cp) {
            Some(ch) => InputAction::Char { whitespace: ch.is_whitespace() },
            None => InputAction::ControlKey,
        },
        _ => InputAction::ControlKey,
    }
}

fn classify_modify_other_keys(params: &[u8]) -> Option<InputAction> {
    let mut parts = params.split(|&b| b == b';');
    if parts.next() != Some(b"27") {
        return None;
    }
    let mods = parse_ascii_u32(parts.next()?)?;
    let key = parse_ascii_u32(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(match (key, mods) {
        (13, 1) => InputAction::ClearLine,
        (127 | 8, 1) => InputAction::Backspace,
        (127 | 8, 3) | (119, 5) => InputAction::DeleteWord,
        (99 | 117 | 100, 5) => InputAction::ClearLine,
        _ => InputAction::ControlKey,
    })
}

fn parse_urxvt_mouse_btn(params: &[u8]) -> Option<u32> {
    let mut parts = params.split(|&b| b == b';');
    let btn = parse_ascii_u32(parts.next()?)?;
    let _x = parse_ascii_u32(parts.next()?)?;
    let _y = parse_ascii_u32(parts.next()?)?;
    if parts.next().is_some() {
        return None;
    }
    Some(btn)
}

/// Tokenize raw terminal input bytes into VT escape/control/typing actions.
pub fn parse_terminal_input(data: &[u8], mut emit: impl FnMut(InputAction)) {
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        if b == 0x1b {
            let Some(&next) = data.get(i + 1) else {
                emit(InputAction::ControlKey);
                i += 1;
                continue;
            };
            match next {
                // CSI: ESC [ <params/intermediates> <final 0x40..=0x7e>
                b'[' => {
                    let seq_start = i + 2;
                    let mut j = seq_start;
                    while j < data.len() && !(0x40..=0x7e).contains(&data[j]) {
                        j += 1;
                    }
                    let params = &data[seq_start..j];
                    let final_byte = data.get(j).copied();
                    i = (j + 1).min(data.len());

                    if params.is_empty() && final_byte == Some(b'M') {
                        // X10 legacy mouse: ESC [ M <btn+32> <x+32> <y+32>
                        let btn = data.get(i).copied().unwrap_or(32).saturating_sub(32);
                        i = (i + 3).min(data.len());
                        emit(InputAction::Mouse { motion: (btn & 32) != 0 });
                    } else if params.first() == Some(&b'<')
                        && matches!(final_byte, Some(b'M' | b'm'))
                    {
                        // SGR mouse: ESC [ < btn ; x ; y M/m
                        let btn = params[1..]
                            .split(|&c| c == b';')
                            .next()
                            .and_then(parse_ascii_u32)
                            .unwrap_or(0);
                        emit(InputAction::Mouse { motion: (btn & 32) != 0 });
                    } else if params.is_empty() && matches!(final_byte, Some(b'I' | b'O')) {
                        // Focus in/out report.
                        emit(InputAction::TerminalReport);
                    } else if params == b"200" && final_byte == Some(b'~') {
                        emit(InputAction::PasteStart);
                    } else if params == b"201" && final_byte == Some(b'~') {
                        emit(InputAction::PasteEnd);
                    } else if matches!(final_byte, Some(b'c' | b'R' | b'n'))
                        || matches!(params.first(), Some(b'?' | b'>'))
                    {
                        // DA1/DA2/DSR/CPR/DECRPM/Kitty-mode query replies.
                        emit(InputAction::TerminalReport);
                    } else if final_byte == Some(b'u') {
                        emit(classify_csi_u(params));
                    } else if final_byte == Some(b'~') {
                        if let Some(action) = classify_modify_other_keys(params) {
                            emit(action);
                        } else if params == b"3" {
                            // Forward Delete key.
                            emit(InputAction::Backspace);
                        } else {
                            emit(InputAction::ControlKey);
                        }
                    } else if final_byte == Some(b'M')
                        && let Some(btn) = parse_urxvt_mouse_btn(params)
                    {
                        emit(InputAction::Mouse { motion: (btn & 32) != 0 });
                    } else {
                        emit(InputAction::ControlKey);
                    }
                }
                // SS3: ESC O <final> (e.g. alt-screen scroll ESC O A/B, APP_CURSOR arrows/Home/End/F1-F4)
                b'O' => {
                    i = (i + 3).min(data.len());
                    emit(InputAction::ControlKey);
                }
                // String sequences: OSC (]), DCS (P), APC (_), PM (^), SOS (X), ended by BEL or ST.
                b']' | b'P' | b'_' | b'^' | b'X' => {
                    let mut j = i + 2;
                    while j < data.len() {
                        if data[j] == 0x07 {
                            j += 1;
                            break;
                        }
                        if data[j] == 0x1b && data.get(j + 1) == Some(&b'\\') {
                            j += 2;
                            break;
                        }
                        j += 1;
                    }
                    i = j;
                    emit(InputAction::TerminalReport);
                }
                // Alt+Backspace (delete previous word).
                0x7f | 0x08 => {
                    i += 2;
                    emit(InputAction::DeleteWord);
                }
                // Any other Alt+<key> shortcut.
                _ => {
                    i += 2;
                    emit(InputAction::ControlKey);
                }
            }
            continue;
        }

        match b {
            0x0d | 0x0a | 0x03 | 0x15 | 0x04 => {
                i += 1;
                emit(InputAction::ClearLine);
            }
            0x08 | 0x7f => {
                i += 1;
                emit(InputAction::Backspace);
            }
            0x17 => {
                i += 1;
                emit(InputAction::DeleteWord);
            }
            0x00..=0x1f => {
                i += 1;
                emit(InputAction::ControlKey);
            }
            _ => {
                // Validate only the next scalar. Validating the entire remaining
                // paste once per character makes large prompts quadratic.
                let width = match b {
                    0xc2..=0xdf => 2,
                    0xe0..=0xef => 3,
                    0xf0..=0xf4 => 4,
                    _ => 1,
                };
                let ch = data.get(i..i + width)
                    .and_then(|bytes| std::str::from_utf8(bytes).ok())
                    .and_then(|s| s.chars().next());
                i += ch.map_or(1, char::len_utf8);
                emit(InputAction::Char { whitespace: ch.is_some_and(char::is_whitespace) });
            }
        }
    }
}

/// Whether raw terminal input bytes contain real human interaction (as opposed to automatic
/// terminal notifications/replies such as focus in/out, query responses, or passive mouse hover).
pub fn is_user_input_bytes(data: &[u8]) -> bool {
    let mut saw_user = false;
    parse_terminal_input(data, |action| {
        if !matches!(
            action,
            InputAction::TerminalReport | InputAction::Mouse { motion: true }
        ) {
            saw_user = true;
        }
    });
    saw_user
}

/// Tracks whether the user has unsubmitted text in the terminal prompt box without storing text.
#[derive(Default, Debug)]
struct LineEditTracker {
    /// Tail of typed character classes (`true` = whitespace, `false` = word char).
    chars: VecDeque<bool>,
    /// Characters pushed beyond `MAX_TRACKED_CHARS` (for very large pastes).
    overflow: usize,
    /// Currently inside a bracketed paste sequence (`\x1b[200~`..`\x1b[201~`).
    in_paste: bool,
}

impl LineEditTracker {
    fn is_open(&self) -> bool {
        self.overflow > 0 || !self.chars.is_empty()
    }

    fn clear(&mut self) {
        self.chars.clear();
        self.overflow = 0;
        self.in_paste = false;
    }

    fn push(&mut self, whitespace: bool) {
        if self.chars.len() >= MAX_TRACKED_CHARS {
            self.chars.pop_front();
            self.overflow += 1;
        }
        self.chars.push_back(whitespace);
    }

    fn pop_char(&mut self) {
        if self.chars.pop_back().is_none() && self.overflow > 0 {
            self.overflow -= 1;
        }
    }

    fn pop_word(&mut self) {
        let mut popped = false;
        while self.chars.back() == Some(&true) {
            self.chars.pop_back();
            popped = true;
        }
        while self.chars.back() == Some(&false) {
            self.chars.pop_back();
            popped = true;
        }
        if !popped && self.overflow > 0 {
            self.overflow -= 1;
        }
    }
}

pub struct Deliveries {
    state: StateDir,
    session_id: String,
    items: Vec<StoredDelivery>,
    last_input_ms: i64,
    line: LineEditTracker,
    drafts: HashSet<u64>,
    last_activity: Option<ActivityState>,
    last_status: Option<DeliveryStatus>,
    pub(crate) input_ready: bool,
}

impl Deliveries {
    pub fn load(state: StateDir, session_id: String) -> MachineResult<Self> {
        // An unreadable queue must never be overwritten with an empty one.
        let items = MachineDb::open(&state)?.load_deliveries(&session_id)?;
        Ok(Self {
            state,
            session_id,
            items,
            last_input_ms: 0,
            line: LineEditTracker::default(),
            drafts: HashSet::new(),
            last_activity: None,
            last_status: None,
            input_ready: true,
        })
    }

    pub fn waiting_count(&self) -> u32 {
        self.items
            .iter()
            .filter(|i| i.state == TerminalDeliveryState::Waiting)
            .count() as u32
    }

    /// Current waiting count and why queued delivery is paused (if it is).
    pub fn status_snapshot(
        &self,
        now: i64,
        mode: DeliveryMode,
        activity: &SessionActivity,
    ) -> DeliveryStatus {
        let waiting = self.waiting_count();
        if waiting == 0 {
            return DeliveryStatus { waiting: 0, reason: None };
        }
        let in_flight = self
            .items
            .iter()
            .any(|i| i.state == TerminalDeliveryState::Typed);
        if !self.input_ready || in_flight || !matches!(activity.state, ActivityState::Idle | ActivityState::Finished) {
            return DeliveryStatus { waiting, reason: Some(DeliveryWaitReason::Busy) };
        }
        let forced = self
            .items
            .iter()
            .find(|i| i.state == TerminalDeliveryState::Waiting)
            .is_some_and(|i| i.forced);
        if mode == DeliveryMode::Manual && !forced {
            return DeliveryStatus { waiting, reason: Some(DeliveryWaitReason::Manual) };
        }
        if !forced && !self.drafts.is_empty() {
            return DeliveryStatus { waiting, reason: Some(DeliveryWaitReason::Draft) };
        }
        if (!forced && self.line.is_open()) || now - self.last_input_ms < TYPING_PAUSE_MS {
            return DeliveryStatus { waiting, reason: Some(DeliveryWaitReason::Typing) };
        }
        DeliveryStatus { waiting, reason: None }
    }

    /// Return the latest `DeliveryStatus` if it differs from the last broadcast status.
    pub fn take_status_change(
        &mut self,
        now: i64,
        mode: DeliveryMode,
        activity: &SessionActivity,
    ) -> Option<DeliveryStatus> {
        let current = self.status_snapshot(now, mode, activity);
        if self.last_status != Some(current) {
            self.last_status = Some(current);
            Some(current)
        } else {
            None
        }
    }

    fn save_items(&self) -> MachineResult<()> {
        MachineDb::open(&self.state)?.save_deliveries(&self.session_id, &self.items)
    }

    fn save_progress(&self) {
        if let Err(error) = self.save_items() {
            eprintln!("Could not persist terminal delivery progress: {error}");
        }
    }

    /// Synchronize line-edit state with turn lifecycle transitions.
    pub fn observe_activity(&mut self, state: ActivityState) {
        if state == ActivityState::Working && self.last_activity != Some(ActivityState::Working) {
            self.on_prompt_submitted();
        }
        self.last_activity = Some(state);
    }

    pub fn on_prompt_submitted(&mut self) {
        // The delivery cleared its line before the paste. Keystrokes since then
        // are the user's next draft, even if submission was reported late.
        if !self.items.iter().any(|d| d.state == TerminalDeliveryState::Typed) {
            self.line.clear();
        }
    }

    pub fn add(
        &mut self,
        key: &str,
        text: &str,
        file_ids: &[String],
    ) -> MachineResult<TerminalDelivery> {
        if let Some(existing) = self.items.iter().find(|i| i.key == key) {
            return Ok(existing.to_wire());
        }
        let mut parts = Vec::new();
        if !text.is_empty() {
            parts.push(text.replace("\r\n", "\n"));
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
        if let Err(error) = self.save_items() {
            self.items.pop();
            return Err(error);
        }
        Ok(wire)
    }

    pub fn remove(&mut self, key: &str) -> bool {
        if let Some(pos) = self
            .items
            .iter()
            .position(|i| i.key == key && i.state == TerminalDeliveryState::Waiting)
        {
            let removed = self.items.remove(pos);
            if self.save_items().is_err() {
                self.items.insert(pos, removed);
                return false;
            }
            return true;
        }
        false
    }

    /// Waiting deliveries ordered from most imminent (next to be delivered) to least.
    pub fn pending(&self) -> Vec<PendingDelivery> {
        self.items
            .iter()
            .filter(|i| i.state == TerminalDeliveryState::Waiting)
            .take(MAX_PENDING_DELIVERIES)
            .map(|i| PendingDelivery {
                key: i.key.clone(),
                text: i.text.clone(),
                forced: i.forced,
            })
            .collect()
    }

    /// Cancel one waiting delivery, keeping a failed receipt so the server retires it cleanly.
    pub fn cancel(&mut self, key: &str) -> MachineResult<bool> {
        let Some(pos) = self
            .items
            .iter()
            .position(|i| i.key == key && i.state == TerminalDeliveryState::Waiting)
        else {
            return Ok(false);
        };
        let prev_forced = self.items[pos].forced;
        self.items[pos].state = TerminalDeliveryState::Failed;
        self.items[pos].error = Some("Removed from the pending queue.".into());
        self.items[pos].forced = false;
        if let Err(error) = self.save_items() {
            self.items[pos].state = TerminalDeliveryState::Waiting;
            self.items[pos].error = None;
            self.items[pos].forced = prev_forced;
            return Err(error);
        }
        Ok(true)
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
        self.save_progress();
    }

    /// Track user typing so queued prompts never paste onto an unfinished command line.
    pub fn on_input(&mut self, data: &[u8], now: i64) {
        let answering_modal = self.last_activity == Some(ActivityState::Waiting);
        parse_terminal_input(data, |action| match action {
            InputAction::TerminalReport | InputAction::Mouse { .. } => {}
            InputAction::PasteStart => {
                self.line.in_paste = true;
                self.last_input_ms = now;
            }
            InputAction::PasteEnd => {
                self.line.in_paste = false;
                self.last_input_ms = now;
            }
            InputAction::ControlKey => {
                self.last_input_ms = now;
            }
            InputAction::Char { whitespace } => {
                self.last_input_ms = now;
                if !answering_modal {
                    self.line.push(whitespace);
                }
            }
            InputAction::Backspace => {
                self.last_input_ms = now;
                if !answering_modal {
                    self.line.pop_char();
                }
            }
            InputAction::DeleteWord => {
                self.last_input_ms = now;
                if !answering_modal {
                    self.line.pop_word();
                }
            }
            InputAction::ClearLine => {
                self.last_input_ms = now;
                if self.line.in_paste {
                    if !answering_modal {
                        self.line.push(true);
                    }
                } else {
                    self.line.clear();
                }
            }
        });
    }

    /// Track text pasted via the control `paste` / `image-paste` path (does not auto-submit on `\n`).
    pub fn on_paste(&mut self, data: &[u8], now: i64) {
        let prev = self.line.in_paste;
        self.line.in_paste = true;
        self.on_input(data, now);
        self.line.in_paste = prev;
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
        self.line.clear();
        self.last_input_ms = 0;
    }

    pub fn write_failed(&mut self, pasted: bool) {
        if pasted {
            // The delivery is still on the input line. Do not paste the next one over it.
            self.line.push(false);
        }
        if let Some(item) = self.items.iter_mut().find(|i| i.state == TerminalDeliveryState::Typed) {
            item.state = TerminalDeliveryState::Failed;
            item.error = Some("Could not submit the message to the terminal. Check the input line.".into());
            self.save_progress();
        }
    }

    pub fn exited(
        &mut self,
        answer_fn: impl Fn(Option<&TranscriptMark>, &str) -> TranscriptAnswer,
    ) {
        for item in &mut self.items {
            if item.state == TerminalDeliveryState::Waiting {
                item.state = TerminalDeliveryState::Failed;
                item.error = Some("The coding tool exited before accepting the message.".into());
                continue;
            }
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
        self.save_progress();
    }

    pub fn tick(
        &mut self,
        now: i64,
        mode: DeliveryMode,
        activity: &SessionActivity,
        mark_fn: impl FnOnce() -> Option<TranscriptMark>,
        answer_fn: impl Fn(Option<&TranscriptMark>, &str) -> TranscriptAnswer,
    ) -> DeliveryTickOutcome {
        self.observe_activity(activity.state);
        let mut outcome = DeliveryTickOutcome::default();

        if let Some(idx) = self
            .items
            .iter()
            .position(|i| i.state == TerminalDeliveryState::Typed)
        {
            let settled = self.progress_typed(idx, now, activity, answer_fn);
            if settled {
                self.save_progress();
            } else {
                outcome.status_changed = self.take_status_change(now, mode, activity);
                return outcome;
            }
        }

        if let Some(next_idx) = self
            .items
            .iter()
            .position(|i| i.state == TerminalDeliveryState::Waiting)
            && self.status_snapshot(now, mode, activity).reason.is_none()
        {
            let item = &mut self.items[next_idx];
            item.state = TerminalDeliveryState::Typed;
            item.typed_at = Some(now);
            item.mark = mark_fn();
            // Never type while the durable receipt still says waiting. Otherwise a
            // terminal restart would paste the same prompt again.
            if self.save_items().is_ok() {
                self.line.clear();
                outcome.text_to_type = Some(self.items[next_idx].text.clone());
            } else {
                let item = &mut self.items[next_idx];
                item.state = TerminalDeliveryState::Waiting;
                item.typed_at = None;
                item.mark = None;
            }
        }

        outcome.status_changed = self.take_status_change(now, mode, activity);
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
                // A fast turn can finish without an observable Working report.
                // Only a completed, matching transcript is proof it ran.
                let expired = now - item.typed_at.unwrap_or(now) >= START_LIMIT_MS;
                if expired || activity.state == ActivityState::Finished {
                    let answer = answer_fn(item.mark.as_ref(), &item.text);
                    if answer.ended {
                        item.state = TerminalDeliveryState::Done;
                        item.reply = answer.reply;
                        return true;
                    }
                }
                if expired {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::make_activity;

    fn idle_act() -> SessionActivity {
        make_activity(ActivityState::Idle, None, None, None, None, None)
    }

    fn working_act() -> SessionActivity {
        make_activity(ActivityState::Working, None, None, None, None, None)
    }

    fn finished_act() -> SessionActivity {
        make_activity(ActivityState::Finished, None, None, None, Some("c1".into()), None)
    }

    fn new_deliveries() -> (tempfile::TempDir, Deliveries) {
        let tmp = tempfile::tempdir().unwrap();
        let state = StateDir::from_path(tmp.path());
        let session = crate::db::StoredSession {
            id: "sess-1".into(),
            name: "delivery".into(),
            tool: outpost_protocol::harness::HarnessId::Claude,
            root_dir: tmp.path().to_string_lossy().into_owned(),
            created_at: crate::state::now_iso(),
            last_connected_at: None,
            storage: Default::default(),
            delivery: DeliveryMode::Auto,
            config: outpost_protocol::session::SessionConfig { revision: 1, launch: Default::default() },
            conversation: None,
            conversations: Vec::new(),
        };
        MachineDb::open(&state).unwrap().insert_session(&session, None).unwrap();
        let d = Deliveries::load(state, session.id).unwrap();
        (tmp, d)
    }

    #[test]
    fn delivery_receipts_survive_restart_and_do_not_repeat_a_paste() {
        let (_tmp, mut queue) = new_deliveries();
        queue.add("first", "first", &[]).unwrap();
        queue.add("next", "second", &[]).unwrap();
        let typed = queue.tick(10_000, DeliveryMode::Auto, &idle_act(), || None, |_, _| unreachable!());
        assert_eq!(typed.text_to_type.as_deref(), Some("first"));
        let mut queue = Deliveries::load(queue.state, queue.session_id).unwrap();
        assert_eq!(queue.add("first", "first", &[]).unwrap().state, TerminalDeliveryState::Typed);
        let waiting = queue.tick(10_500, DeliveryMode::Auto, &idle_act(), || None, |_, _| unreachable!());
        assert!(waiting.text_to_type.is_none());
        queue.exited(|_, _| TranscriptAnswer { ended: true, reply: Some("answer".into()) });
        let mut queue = Deliveries::load(queue.state, queue.session_id).unwrap();
        assert_eq!(queue.add("first", "first", &[]).unwrap().reply.as_deref(), Some("answer"));
        assert_eq!(queue.add("next", "second", &[]).unwrap().state, TerminalDeliveryState::Failed);
        assert_eq!(queue.waiting_count(), 0);
    }

    #[test]
    fn delivery_requires_a_durable_receipt_before_acknowledging_or_typing() {
        let (_tmp, mut queue) = new_deliveries();
        queue.add("waiting", "one", &[]).unwrap();
        // Simulate the session being deleted during a send (SQLite foreign key failure).
        MachineDb::open(&queue.state).unwrap().delete_session(&queue.session_id, &[]).unwrap();
        assert!(queue.add("new", "two", &[]).is_err());
        assert_eq!(queue.waiting_count(), 1);
        let outcome = queue.tick(10_000, DeliveryMode::Auto, &idle_act(), || None, |_, _| unreachable!());
        assert!(outcome.text_to_type.is_none());
        assert_eq!(queue.waiting_count(), 1);
    }

    #[test]
    fn delivery_accepts_a_fast_completed_turn_and_preserves_type_ahead() {
        let (_tmp, mut queue) = new_deliveries();
        queue.add("first", "hello\r\nthere", &[]).unwrap();
        assert!(queue.add("bad", "a\rb", &[]).is_err());
        queue.add("second", "again", &[]).unwrap();
        queue.tick(10_000, DeliveryMode::Auto, &idle_act(), || None, |_, _| unreachable!());
        let fast = queue.tick(10_500, DeliveryMode::Auto, &finished_act(), || None, |_, text| {
            assert_eq!(text, "hello\nthere");
            TranscriptAnswer { ended: true, reply: Some("world".into()) }
        });
        assert_eq!(fast.text_to_type.as_deref(), Some("again"));
        assert_eq!(queue.items[0].reply.as_deref(), Some("world"));
        queue.on_input(b"draft", 10_600);
        queue.on_prompt_submitted();
        queue.tick(11_000, DeliveryMode::Auto, &working_act(), || None, |_, _| unreachable!());
        assert!(queue.line.is_open());
    }

    #[test]
    fn delivery_does_not_append_to_an_unsubmitted_paste() {
        let (_tmp, mut queue) = new_deliveries();
        queue.add("first", "hello", &[]).unwrap();
        queue.add("second", "again", &[]).unwrap();
        queue.tick(10_000, DeliveryMode::Auto, &idle_act(), || None, |_, _| unreachable!());
        queue.write_failed(true);
        let outcome = queue.tick(20_000, DeliveryMode::Auto, &idle_act(), || None, |_, _| unreachable!());
        assert_eq!(queue.items[0].state, TerminalDeliveryState::Failed);
        assert!(outcome.text_to_type.is_none());
        assert_eq!(outcome.status_changed.unwrap().reason, Some(DeliveryWaitReason::Typing));
    }

    #[test]
    fn non_typing_vt_sequences_never_latch_line_open() {
        let (_tmp, mut d) = new_deliveries();
        let idle = idle_act();
        d.add("k1", "[Outpost: From @gpui]\nHello", &[]).unwrap();

        // SS3 alt-screen scroll / APP_CURSOR arrows / Home / End / F1
        d.on_input(b"\x1bOA\x1bOB\x1bOC\x1bOD\x1bOH\x1bOF\x1bOP", 10_000);
        // X10 legacy mouse click + scroll, SGR mouse click + scroll + motion
        d.on_input(b"\x1b[M\x20\x30\x35\x1b[<64;10;20M\x1b[<35;12;24M", 10_000);
        // OSC color reply, APC Kitty graphics reply, DA1/DSR/focus reports
        d.on_input(
            b"\x1b]11;rgb:0a0a/0a0a/0a0a\x1b\\\x1b_Gi=1;OK\x1b\\\x1b[?1;2c\x1b[10;20R\x1b[I\x1b[O",
            10_000,
        );
        // Standalone Escape & Ctrl+O
        d.on_input(b"\x1b\x0f", 10_000);

        // Within TYPING_PAUSE_MS after real key (SS3/Esc), paused briefly as Typing.
        let early = d.tick(11_000, DeliveryMode::Auto, &idle, || None, |_, _| TranscriptAnswer::default());
        assert!(early.text_to_type.is_none());
        assert_eq!(
            early.status_changed,
            Some(DeliveryStatus { waiting: 1, reason: Some(DeliveryWaitReason::Typing) })
        );

        // After TYPING_PAUSE_MS elapses, line is NOT open so it auto-delivers cleanly.
        let ready = d.tick(13_500, DeliveryMode::Auto, &idle, || None, |_, _| TranscriptAnswer::default());
        assert_eq!(ready.text_to_type.as_deref(), Some("[Outpost: From @gpui]\nHello"));
        assert_eq!(ready.status_changed, Some(DeliveryStatus { waiting: 0, reason: None }));
    }

    #[test]
    fn mouse_and_terminal_reports_do_not_even_trigger_typing_pause() {
        let (_tmp, mut d) = new_deliveries();
        let idle = idle_act();
        d.add("k1", "ping", &[]).unwrap();

        // SGR mouse wheel + X10 mouse + OSC reply right before tick at t=10_000.
        d.on_input(b"\x1b[<64;10;20M\x1b[M\x60\x25\x25\x1b]11;rgb:0/0/0\x07\x1b[I", 10_000);
        let out = d.tick(10_050, DeliveryMode::Auto, &idle, || None, |_, _| TranscriptAnswer::default());
        assert_eq!(out.text_to_type.as_deref(), Some("ping"));
    }

    #[test]
    fn typing_then_backspacing_or_ctrl_w_clears_line_including_utf8() {
        let (_tmp, mut d) = new_deliveries();
        let idle = idle_act();
        d.add("k1", "queued", &[]).unwrap();

        // Type UTF-8 text ("你好") then delete both characters with Backspace.
        d.on_input("你好".as_bytes(), 10_000);
        assert!(d.line.is_open());
        d.on_input(b"\x7f", 10_100);
        assert!(d.line.is_open());
        d.on_input(b"\x7f", 10_200);
        assert!(!d.line.is_open());

        // Type two words then erase both with Ctrl+W and Alt+Backspace.
        d.on_input(b"hello world", 10_300);
        assert!(d.line.is_open());
        d.on_input(b"\x17", 10_400);
        assert!(d.line.is_open());
        d.on_input(b"\x1b\x7f", 10_500);
        assert!(!d.line.is_open());

        let out = d.tick(14_000, DeliveryMode::Auto, &idle, || None, |_, _| TranscriptAnswer::default());
        assert_eq!(out.text_to_type.as_deref(), Some("queued"));
    }

    #[test]
    fn bracketed_paste_newlines_and_kitty_csi_u_are_handled_correctly() {
        let (_tmp, mut d) = new_deliveries();

        // Bracketed paste with internal newline must keep line open.
        d.on_input(b"\x1b[200~line one\nline two\x1b[201~", 10_000);
        assert!(d.line.is_open());

        // Shift+Enter (CSI 13;2u) must NOT submit; Kitty key release must NOT type.
        d.on_input(b"\x1b[13;2u\x1b[97;1:3u", 10_100);
        assert!(d.line.is_open());

        // Unmodified Kitty Enter (CSI 13u) clears line.
        d.on_input(b"\x1b[13u", 10_200);
        assert!(!d.line.is_open());

        // Control `on_paste` keeps multiline pasted text open until Enter.
        d.on_paste(b"first\nsecond\n", 10_300);
        assert!(d.line.is_open());
        d.on_input(b"\x1b[99;5u", 10_400); // Kitty Ctrl+C
        assert!(!d.line.is_open());
    }

    #[test]
    fn modal_waiting_input_and_working_transition_and_deliver_now_do_not_leak_line_open() {
        let (_tmp, mut d) = new_deliveries();
        let idle = idle_act();
        let working = working_act();
        let finished = finished_act();

        // Single-key approval ('y') while Waiting must not open the prompt line.
        d.observe_activity(ActivityState::Waiting);
        d.on_input(b"y", 10_000);
        assert!(!d.line.is_open());

        // Typing into idle prompt opens line, then entering Working clears it (prompt submitted).
        d.observe_activity(ActivityState::Idle);
        d.on_input(b"partial", 11_000);
        assert!(d.line.is_open());
        d.observe_activity(ActivityState::Working);
        assert!(!d.line.is_open());

        // Type-ahead typed AFTER Working starts is preserved once the turn finishes.
        d.on_input(b"next thought", 12_000);
        assert!(d.line.is_open());
        d.add("k1", "first queued", &[]).unwrap();
        d.add("k2", "second queued", &[]).unwrap();
        let paused = d.tick(16_000, DeliveryMode::Auto, &finished, || None, |_, _| TranscriptAnswer::default());
        assert!(paused.text_to_type.is_none());
        assert_eq!(
            paused.status_changed,
            Some(DeliveryStatus { waiting: 2, reason: Some(DeliveryWaitReason::Typing) })
        );

        // Clicking "Deliver now" clears `line` so the *next* queued message also auto-delivers.
        d.deliver_now();
        let forced = d.tick(16_100, DeliveryMode::Auto, &finished, || None, |_, _| TranscriptAnswer::default());
        assert_eq!(forced.text_to_type.as_deref(), Some("first queued"));
        assert_eq!(
            forced.status_changed,
            Some(DeliveryStatus { waiting: 1, reason: Some(DeliveryWaitReason::Busy) })
        );

        // First queued turn runs and finishes.
        let _ = d.tick(16_500, DeliveryMode::Auto, &working, || None, |_, _| TranscriptAnswer::default());
        let done = d.tick(
            20_000,
            DeliveryMode::Auto,
            &idle,
            || None,
            |_, _| TranscriptAnswer { ended: true, reply: Some("ok".into()) },
        );
        // Because `line` was cleared on `deliver_now`/submit, `k2` auto-delivers immediately!
        assert_eq!(done.text_to_type.as_deref(), Some("second queued"));
        assert_eq!(done.status_changed, Some(DeliveryStatus { waiting: 0, reason: None }));
    }

    #[test]
    fn wait_reasons_reflect_busy_manual_draft_and_typing() {
        let (_tmp, mut d) = new_deliveries();
        let idle = idle_act();
        let working = working_act();
        d.add("k1", "hello", &[]).unwrap();

        assert_eq!(
            d.status_snapshot(10_000, DeliveryMode::Auto, &working),
            DeliveryStatus { waiting: 1, reason: Some(DeliveryWaitReason::Busy) }
        );
        assert_eq!(
            d.status_snapshot(10_000, DeliveryMode::Manual, &idle),
            DeliveryStatus { waiting: 1, reason: Some(DeliveryWaitReason::Manual) }
        );
        d.set_draft(7, true);
        assert_eq!(
            d.status_snapshot(10_000, DeliveryMode::Auto, &idle),
            DeliveryStatus { waiting: 1, reason: Some(DeliveryWaitReason::Draft) }
        );
        d.set_draft(7, false);
        d.on_input(b"abc", 10_000);
        assert_eq!(
            d.status_snapshot(20_000, DeliveryMode::Auto, &idle),
            DeliveryStatus { waiting: 1, reason: Some(DeliveryWaitReason::Typing) }
        );
    }

    #[test]
    fn is_user_input_bytes_filters_reports_and_mouse_motion() {
        assert!(!is_user_input_bytes(b""));
        assert!(!is_user_input_bytes(b"\x1b[I"));
        assert!(!is_user_input_bytes(b"\x1b[O\x1b[I"));
        assert!(!is_user_input_bytes(b"\x1b[?1;2c"));
        assert!(!is_user_input_bytes(b"\x1b]11;rgb:0/0/0\x1b\\"));
        assert!(!is_user_input_bytes(b"\x1b[<35;10;20M")); // SGR mouse motion
        assert!(!is_user_input_bytes(b"\x1b[M\x40\x25\x25")); // X10 mouse motion (btn 32)
        assert!(is_user_input_bytes(b"\x1b[<0;10;20M")); // SGR mouse click
        assert!(is_user_input_bytes(b"\x1bOA")); // arrow / scroll
        assert!(is_user_input_bytes(b"a"));
    }

    #[test]
    fn pending_orders_most_imminent_first_and_cancel_marks_failed() {
        let (_tmp, mut d) = new_deliveries();
        let idle = idle_act();
        let working = working_act();

        d.add("k1", "first message", &[]).unwrap();
        d.add("k2", "second message", &[]).unwrap();
        d.add("k3", "third message", &[]).unwrap();
        d.deliver_now();

        assert_eq!(
            d.pending(),
            vec![
                PendingDelivery { key: "k1".into(), text: "first message".into(), forced: true },
                PendingDelivery { key: "k2".into(), text: "second message".into(), forced: false },
                PendingDelivery { key: "k3".into(), text: "third message".into(), forced: false },
            ]
        );

        // Cancel the middle item; order of remaining items is preserved.
        assert!(d.cancel("k2").unwrap());
        assert_eq!(
            d.pending(),
            vec![
                PendingDelivery { key: "k1".into(), text: "first message".into(), forced: true },
                PendingDelivery { key: "k3".into(), text: "third message".into(), forced: false },
            ]
        );
        // Server receipt polling sees an explicit Failed state rather than a missing receipt.
        let status = d.status(&["k2".into()]);
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].state, TerminalDeliveryState::Failed);
        assert_eq!(status[0].error.as_deref(), Some("Removed from the pending queue."));

        // Cancelling a non-waiting or unknown key returns Ok(false).
        assert!(!d.cancel("k2").unwrap());
        assert!(!d.cancel("missing").unwrap());

        // Start typing k1; once Typed, k1 leaves pending() and cannot be cancelled.
        let typed = d.tick(10_000, DeliveryMode::Auto, &idle, || None, |_, _| TranscriptAnswer::default());
        assert_eq!(typed.text_to_type.as_deref(), Some("first message"));
        assert!(!d.cancel("k1").unwrap());
        assert_eq!(
            d.pending(),
            vec![PendingDelivery { key: "k3".into(), text: "third message".into(), forced: false }]
        );

        // Cancel last remaining item while agent is working.
        assert!(d.cancel("k3").unwrap());
        assert!(d.pending().is_empty());
        assert_eq!(d.waiting_count(), 0);
        assert_eq!(
            d.status_snapshot(11_000, DeliveryMode::Auto, &working),
            DeliveryStatus { waiting: 0, reason: None }
        );

        // Reloading from SQLite preserves the cancelled receipts and empty pending queue.
        let reloaded = Deliveries::load(d.state.clone(), d.session_id.clone()).unwrap();
        assert!(reloaded.pending().is_empty());
        assert_eq!(reloaded.status(&["k2".into()])[0].state, TerminalDeliveryState::Failed);
    }
}
