//! One attached session per phone. No GPUI types or platform APIs. The ordered
//! channel and its pane registry have the same lifetime, so an abandoned
//! connection cannot write into the next session.
#[cfg(target_family = "wasm")]
use crate::web::{Sample, Tasks as Handle};
use crate::{Viewer, account::Account};
use outpost_client::{
    Outbox, ServiceError, ServiceEvent,
    error::Result,
    panes::{Panes, StartPolicy},
    types::{BoxFuture, PaneHost, SessionRef},
};
use outpost_protocol::{files::SessionFile, terminal::Checkpoint};
use serde_json::{Value, json};
use std::sync::Arc;
#[cfg(not(target_family = "wasm"))]
use tokio::runtime::Handle;
use web_time::{Duration, Instant};

pub const UNCONFIRMED: &str = "Delivery unconfirmed. Check the terminal before resending.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Connecting,
    Online,
    Reconnecting(u64),
    Closed(String),
    Stopped,
    UpdateRequired,
}

impl Status {
    fn from_connection(state: &Value) -> Self {
        match state["kind"].as_str() {
            Some("connected") => Self::Online,
            Some("reconnecting") => Self::Reconnecting(state["attempt"].as_u64().unwrap_or(1)),
            Some("closed") if state["reason"] == "ended" => Self::Stopped,
            Some("closed") if state["reason"] == "outdated" => Self::UpdateRequired,
            Some("closed") => Self::Closed(state["message"].as_str().unwrap_or_default().into()),
            _ => Self::Connecting,
        }
    }
}

#[derive(Default)]
pub struct Screen {
    pub viewer: Viewer,
    restoring: Option<Viewer>,
    history: Option<u32>,
    earlier_rows: u32,
    pub loading_history: bool,
    pub ready: bool,
}

impl Screen {
    pub fn set_history(&mut self, lines: u32) {
        self.history = Some(lines);
        self.viewer.set_history(lines as usize);
        if let Some(restoring) = &mut self.restoring {
            restoring.set_history(lines as usize);
        }
    }
    fn restore(&mut self, part: &Checkpoint) -> std::result::Result<(), String> {
        if let Checkpoint::Begin { earlier_rows, .. } = part {
            self.earlier_rows = earlier_rows.unwrap_or_default();
            self.restoring = Some(Viewer::default());
        }
        let staging = self.restoring.as_mut().ok_or("Missing checkpoint header")?;
        if staging
            .checkpoint_with_history(part, self.history.map(|lines| lines as usize))
            .map_err(|e| e.to_string())?
        {
            self.viewer = self.restoring.take().expect("completed checkpoint");
            self.loading_history = false;
            self.ready = true;
        }
        Ok(())
    }

    /// Grow geometrically as the reader scrolls back. Find needs the entire
    /// retained window, even when the first match is thousands of rows away.
    fn request_history(&mut self, all: bool) -> Option<u32> {
        if self.earlier_rows == 0 || self.loading_history || self.restoring.is_some() {
            return None;
        }
        let current = self.viewer.history_size() as u32;
        let limit = self.history?;
        if current == 0 || current >= limit {
            return None;
        }
        self.loading_history = true;
        Some(if all {
            limit
        } else {
            current.saturating_mul(4).min(limit)
        })
    }
}

pub enum Transfer {
    Upload(String),
    Save(SessionFile, String),
    Paste(&'static str, Vec<u8>),
}

type GridSize = (u16, u16);

#[derive(Default)]
struct Reflow {
    requested: Option<GridSize>,
    pending: Option<(GridSize, Instant)>,
}

impl Reflow {
    const SETTLE: Duration = Duration::from_millis(120);

    fn measure(&mut self, size: GridSize, now: Instant) -> Option<GridSize> {
        if let Some(requested) = self.requested {
            let fits = |(cols, rows): GridSize| {
                size.0 == cols && crate::viewport::fits_locally(rows, size.1)
            };
            // Keep the original baseline through changes of keyboard, candidate
            // strip and draft height. Small changes can add up to a real resize.
            if fits(requested) {
                self.pending = None;
                return None;
            }
            // A candidate can settle even if a fractional row flickers in
            // and out. Use the latest measurement when the timer expires.
            if let Some((candidate, since)) = self.pending
                && fits(candidate)
            {
                if now.duration_since(since) < Self::SETTLE {
                    return None;
                }
            } else {
                self.pending = Some((size, now));
                return None;
            }
        }
        // The first measurement unblocks the session's initial checkpoint.
        self.pending = None;
        self.requested = Some(size);
        Some(size)
    }
}

pub struct Live {
    panes: Arc<Panes>,
    #[cfg(target_family = "wasm")]
    sample: Option<Sample>,
    outbox: Outbox,
    runtime: Handle,
    pane: Option<u64>,
    reflow: Reflow,
    focused: bool,
    drafting: bool,
    pub status: Status,
    pub message: Option<String>,
    pub submitting: bool,
    pub activity: Option<outpost_client::activity::Status>,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.outbox.close();
        self.panes.close_all();
    }
}

impl Live {
    pub async fn open(
        account: Arc<Account>,
        session: SessionRef,
        start: StartPolicy,
    ) -> Result<(Self, async_channel::Receiver<ServiceEvent>)> {
        #[cfg(target_family = "wasm")]
        if account.is_sample() {
            let (mut live, rx) = Self::new(account, Handle::current());
            let sample = Sample(live.outbox.clone());
            sample.open();
            live.sample = Some(sample);
            return Ok((live, rx));
        }
        let launch = account.launch(session).await?;
        let (live, rx) = Self::new(account, Handle::current());
        live.panes.attach(launch, start, None, None).await?;
        Ok((live, rx))
    }

    pub(crate) fn new(
        account: Arc<Account>,
        runtime: Handle,
    ) -> (Self, async_channel::Receiver<ServiceEvent>) {
        let (tx, rx) = async_channel::unbounded();
        let outbox = Outbox::new(tx);
        let panes = Panes::new(outbox.clone(), account);
        (
            Self {
                panes,
                #[cfg(target_family = "wasm")]
                sample: None,
                outbox,
                runtime,
                pane: None,
                reflow: Reflow::default(),
                focused: false,
                drafting: false,
                status: Status::Connecting,
                message: None,
                submitting: false,
                activity: None,
            },
            rx,
        )
    }

    pub(crate) fn has_pane(&self) -> bool {
        self.pane.is_some()
    }

    pub fn reconnect(&mut self, start: StartPolicy) {
        let Some(pane) = self.pane else { return };
        if self.submitting
            || (start == StartPolicy::StartIfStopped && self.status != Status::Stopped)
        {
            return;
        }
        if self.message.as_deref() != Some(UNCONFIRMED) {
            self.message = None;
        }
        self.status = Status::Connecting;
        #[cfg(target_family = "wasm")]
        if let Some(sample) = &self.sample {
            return sample.reconnect(pane);
        }
        self.panes.reconnect(pane, start);
    }

    fn dispatch(&self, command: Value) -> BoxFuture<Result<()>> {
        #[cfg(target_family = "wasm")]
        if let Some(sample) = &self.sample {
            return sample.handle(command);
        }
        self.panes.handle(command)
    }

    fn command(&self, mut command: Value) {
        let Some(pane) = self.pane else { return };
        command["pane"] = json!(pane);
        let op = command["op"].clone();
        let work = self.dispatch(command);
        let events = self.outbox.clone();
        self.runtime.spawn(async move {
            if let Err(error) = work.await {
                events.emit("commandFailed", json!({"op": op, "message":error.message}));
            }
        });
    }

    /// Advertise our own measured size before taking focus. The shared grid
    /// may currently belong to a desktop, so never derive this from its echo.
    /// Return the delay until the next measurement, if one is needed.
    pub fn layout(&mut self, columns: f32, rows: f32) -> Option<Duration> {
        let pane = self.pane?;
        let Some(size) = outpost_terminal_view::grid_size(columns, rows) else {
            self.reflow.pending = None;
            return None;
        };
        let now = Instant::now();
        if let Some((cols, rows)) = self.reflow.measure(size, now) {
            #[cfg(target_family = "wasm")]
            if self.sample.is_some() {
                self.outbox
                    .send(ServiceEvent::Geometry { pane, cols, rows });
            }
            self.runtime
                .spawn(self.panes.handle_resize(pane, cols, rows));
        }
        // Focus applies our last advertised grid. After a rotation while
        // backgrounded, wait for the new size before reclaiming the terminal.
        if let Some((_, since)) = self.reflow.pending {
            return Some((since + Reflow::SETTLE).saturating_duration_since(now));
        }
        if !self.focused {
            self.focused = true;
            self.command(json!({"op":"focus", "active":true}));
        }
        None
    }

    pub fn blur(&mut self) {
        self.reflow.pending = None;
        if std::mem::take(&mut self.focused) {
            self.command(json!({"op":"focus", "active":false}));
        }
    }

    pub fn resume(&self) {
        self.command(json!({"op":"resume"}));
    }

    pub fn set_history(&self, lines: u32) {
        self.panes
            .set_scrollback(outpost_client::types::Scrollback::Lines(lines));
    }

    pub fn load_history(&self, screen: &mut Screen, all: bool) {
        if self.status == Status::Online
            && let Some(lines) = screen.request_history(all)
        {
            self.command(json!({"op": "history", "lines": lines}));
        }
    }
    pub fn files(&self) {
        self.command(json!({"op":"files"}));
    }
    pub fn preview(&self, file: &SessionFile) {
        self.command(json!({"op":"preview","file":file}));
    }
    pub fn delete_files(&self, files: &[SessionFile]) {
        if let [file] = files {
            self.command(json!({"op":"deleteFile","file":file}));
        } else if !files.is_empty() {
            self.command(json!({"op":"deleteFiles","files":files}));
        }
    }
    pub fn cancel_upload(&self) {
        self.command(json!({"op":"cancelUpload"}));
    }
    pub fn deliver(&self) {
        self.command(json!({"op":"deliver"}));
    }
    /// Draft presence belongs to the pane. It retains the latest value across
    /// socket changes, including a draft cleared while reconnecting.
    pub fn draft(&mut self, active: bool) {
        if self.pane.is_some() && self.drafting != active {
            self.drafting = active;
            self.command(json!({"op":"draft","active":active}));
        }
    }
    pub fn transfer(&self, op: Transfer) -> Result<BoxFuture<Result<()>>> {
        let pane = self
            .pane
            .filter(|_| self.can_send())
            .ok_or_else(|| ServiceError::new("Reconnect before transferring files."))?;
        Ok(match op {
            Transfer::Upload(path) => self
                .panes
                .handle(json!({"op":"upload","files":[path],"pane":pane})),
            Transfer::Save(file, path) => self
                .panes
                .handle(json!({"op":"saveFile","file":file,"path":path,"pane":pane})),
            Transfer::Paste(mime, bytes) => {
                self.panes
                    .handle_image(pane, bytes.into(), mime.to_owned(), None)
            }
        })
    }

    pub fn clear_screen(&self) {
        if self.can_send() {
            self.command(json!({"op":"clear"}));
        }
    }

    pub fn observe(&self) {
        self.command(json!({"op":"observe"}));
    }

    pub fn image(&self, id: &str) {
        self.command(json!({"op":"inlineImage", "id": id}));
    }

    pub fn can_send(&self) -> bool {
        self.pane.is_some() && self.status == Status::Online && !self.submitting
    }

    pub fn key(&self, bytes: Vec<u8>) {
        if self.can_send()
            && let Some(pane) = self.pane
        {
            #[cfg(target_family = "wasm")]
            if let Some(sample) = &self.sample {
                return sample.input(pane, bytes.into());
            }
            self.runtime
                .spawn(self.panes.handle_input(pane, bytes.into()));
        }
    }

    pub fn submit(&mut self, text: &str, bracketed: bool) {
        if !self.can_send() || text.trim().is_empty() {
            return;
        }
        self.submitting = true;
        self.message = None;
        self.command(json!({"op":"submit", "text": text, "bracketed": bracketed}));
    }

    /// Return confirmed text only. The editor may have changed since submission.
    pub fn apply(&mut self, screen: &mut Screen, event: ServiceEvent) -> Option<String> {
        let ack = match event {
            ServiceEvent::Output { data, .. } => {
                screen.viewer.output(&data);
                None
            }
            ServiceEvent::Checkpoint { part, .. } => {
                if let Err(message) = screen.restore(&part) {
                    self.status = Status::Closed(message);
                    self.panes.close_all();
                    self.outbox.close();
                    self.pane = None;
                }
                None
            }
            ServiceEvent::Geometry { cols, rows, .. } => {
                screen.viewer.geometry(cols, rows);
                None
            }
            ServiceEvent::Clear { .. } => {
                screen.viewer.clear();
                screen.earlier_rows = 0;
                None
            }
            ServiceEvent::Barrier { seq, .. } => Some(seq),
            ServiceEvent::Json(v) => {
                match v["event"].as_str() {
                    Some("opened") => self.pane = v["pane"].as_u64(),
                    Some("connection") => {
                        self.status = Status::from_connection(&v["state"]);
                        if self.status != Status::Online {
                            screen.restoring = None;
                            screen.loading_history = false;
                            if self.submitting {
                                self.submitting = false;
                                self.message = Some(UNCONFIRMED.into());
                            }
                        }
                    }
                    Some("activity") => {
                        self.activity = serde_json::from_value(v["activity"].clone()).ok()
                    }
                    Some("submitted") => {
                        self.submitting = false;
                        self.message = None;
                        return v["text"].as_str().map(str::to_owned);
                    }
                    Some("commandFailed" | "error") => {
                        if v["op"] == "submit" {
                            self.submitting = false;
                        }
                        self.message = v["message"].as_str().map(str::to_owned);
                    }
                    _ => {}
                }
                v["seq"].as_u64()
            }
            _ => None,
        };
        // A barrier follows the bytes it covers. Never acknowledge a partial
        // swap or output still waiting on the app's event queue.
        if let (Some(pane), Some(seq)) = (self.pane, ack) {
            self.runtime.spawn(self.panes.handle_ack(pane, seq));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::Example;

    #[test]
    fn keyboard_animation_sends_only_the_settled_grid() {
        let mut reflow = Reflow::default();
        let start = Instant::now();
        let mut measure = |ms, size| reflow.measure(size, start + Duration::from_millis(ms));
        assert_eq!(measure(0, (60, 52)), Some((60, 52)));
        for (ms, rows) in [(50, 48), (110, 37), (180, 31), (200, 27), (300, 27)] {
            assert_eq!(measure(ms, (60, rows)), None);
        }
        assert_eq!(measure(320, (60, 27)), Some((60, 27)));
        for (ms, rows) in [(400, 24), (600, 25), (800, 28), (1000, 30)] {
            assert_eq!(measure(ms, (60, rows)), None);
        }
        // Returning to the tolerance band also cancels a pending resize.
        assert_eq!(measure(1100, (60, 36)), None);
        assert_eq!(measure(1200, (60, 28)), None);
        assert_eq!(measure(1300, (60, 36)), None);
        assert_eq!(measure(1400, (60, 52)), None);
        assert_eq!(measure(1520, (60, 52)), Some((60, 52)));
        assert!(reflow.pending.is_none());
    }

    #[test]
    fn row_jitter_does_not_keep_a_new_keyboard_size_pending_forever() {
        let mut reflow = Reflow::default();
        let start = Instant::now();
        let mut measure = |ms, rows| reflow.measure((60, rows), start + Duration::from_millis(ms));
        assert_eq!(measure(0, 52), Some((60, 52)));
        for (ms, rows) in [(10, 27), (50, 28), (90, 27)] {
            assert_eq!(measure(ms, rows), None);
        }
        assert_eq!(measure(130, 28), Some((60, 28)));
        assert_eq!(measure(250, 27), None);
        assert!(reflow.pending.is_none());
    }

    #[test]
    fn small_steps_can_add_up_and_width_changes_always_matter() {
        let mut reflow = Reflow::default();
        let mut now = Instant::now();
        let mut settle = |size| {
            let result = reflow.measure(size, now);
            now += Reflow::SETTLE;
            result.or_else(|| reflow.measure(size, now))
        };
        assert_eq!(settle((60, 24)), Some((60, 24)));
        for rows in (21..24).rev() {
            assert_eq!(settle((60, rows)), None);
        }
        assert_eq!(settle((60, 20)), Some((60, 20)));
        assert_eq!(settle((59, 20)), Some((59, 20)));
        assert_eq!(settle((110, 4)), Some((110, 4)));
        assert_eq!(settle((110, 3)), Some((110, 3)));
    }

    #[test]
    fn terminal_recovery_distinguishes_retries_from_stopped_sessions() {
        let retry = json!({"kind": "reconnecting", "attempt": 3});
        assert_eq!(Status::from_connection(&retry), Status::Reconnecting(3));
        let ended = json!({"kind": "closed", "reason": "ended"});
        assert_eq!(Status::from_connection(&ended), Status::Stopped);
        for reason in ["expired", "unavailable", "error"] {
            let state = json!({"kind": "closed", "reason": reason, "message": "Machine offline"});
            assert_eq!(
                Status::from_connection(&state),
                Status::Closed("Machine offline".into())
            );
        }
    }

    #[test]
    fn protocol_rejection_requires_a_server_update_instead_of_a_reload() {
        let rejected = json!({"kind":"closed", "reason":"outdated",
            "message":"Outpost was updated. Reload this terminal to reconnect."});
        assert_eq!(Status::from_connection(&rejected), Status::UpdateRequired);
    }

    #[test]
    fn loading_older_rows_preserves_the_view_and_find_reaches_the_full_history() {
        use crate::{inspection::Inspection, viewport::Viewport};
        use outpost_vt::headless::HeadlessTerm;

        let mut term = HeadlessTerm::new(60, 24, None);
        term.feed_raw("最早的消息\r\n".as_bytes());
        term.feed_raw(&b"line\r\n".repeat(3000));
        let mut screen = Screen::default();
        screen.set_history(10_000);
        for part in term.capture_window(None, 500) {
            screen.restore(&part).unwrap();
        }
        assert_eq!(screen.viewer.history_size(), 500);
        let mut viewport = Viewport::default();
        viewport.pan(0., -460.);
        viewport.position(&mut screen.viewer, 60., 24.);
        assert!(viewport.near_history_start(&screen.viewer));
        let rows = screen.request_history(false).unwrap();
        assert_eq!(rows, 2000);
        assert_eq!(screen.request_history(false), None);
        for part in term.capture_window(None, rows) {
            assert_eq!(screen.viewer.history_size(), 500);
            screen.restore(&part).unwrap();
        }
        viewport.position(&mut screen.viewer, 60., 24.);
        assert_eq!(screen.viewer.term().grid().display_offset(), 460);
        assert!(!viewport.near_history_start(&screen.viewer));
        let mut search = Inspection::default();
        search.find(&screen.viewer, "最早的消息", true);
        assert!(search.current().is_none());
        let rows = screen.request_history(true).unwrap();
        assert_eq!(rows, 10_000);
        for part in term.capture_window(None, rows) {
            screen.restore(&part).unwrap();
        }
        search.find(&screen.viewer, "最早的消息", true);
        assert_eq!(search.count(), "1/1");
        assert_eq!(screen.request_history(true), None);
    }

    #[test]
    fn alternate_screen_returns_to_the_windowed_normal_grid() {
        let mut term = outpost_vt::headless::HeadlessTerm::new(60, 24, None);
        term.feed_raw(&b"line\r\n".repeat(1500));
        term.feed_raw(b"\x1b[?1049hfullscreen");
        let mut screen = Screen::default();
        screen.set_history(10_000);
        for part in term.capture_window(None, 500) {
            screen.restore(&part).unwrap();
        }
        assert_eq!(screen.request_history(true), None);
        screen.viewer.output(b"\x1b[?1049l");
        assert_eq!(screen.viewer.history_size(), 500);
        assert_eq!(screen.request_history(false), Some(2000));
    }

    #[test]
    fn interrupted_restore_never_replaces_the_last_complete_frame() {
        let mut screen = Screen::default();
        for part in Example::Desktop.checkpoint() {
            screen.restore(&part).unwrap();
        }
        for part in &Example::Compact.checkpoint()[..2] {
            screen.restore(part).unwrap();
            assert_eq!(screen.viewer.columns(), 180);
        }
        for part in Example::Compact.checkpoint() {
            screen.restore(&part).unwrap();
        }
        assert_eq!(screen.viewer.columns(), 42);
        screen.viewer.output(b"new prompt");
        screen.viewer.geometry(120, 32);
        assert_eq!(screen.viewer.columns(), 120);
        assert_eq!(screen.viewer.rows(), 32);
    }
}
