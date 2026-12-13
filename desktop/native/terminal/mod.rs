mod inline_image;
pub use inline_image::OpenInlineImage;
mod input;
mod kitty_image;
mod render;
mod scrollbar;
mod search;

pub use outpost_protocol::osc::OpenSessionRequest as PaneOpenSession;
use outpost_protocol::terminal::Checkpoint;
use outpost_vt::{
    CheckpointApplier, dropped_paths,
    osc7501::{self, Osc7501Event, Osc7501Scanner, ProgramStatusReport, ProgramStatusState},
    osc7770::{Osc7770Event, Osc7770Scanner},
};
pub use search::{SearchOptions, SearchStatus};

use crate::{
    bridge::Bridge,
    colors,
    pty::{Local, Output},
    ssh_bridge::{SshBridgeActions, SshBridgePane},
};
use alacritty_terminal::{
    event::{Event as AnsiEvent, EventListener, WindowSize},
    grid::{Dimensions, Scroll},
    index::{Column, Line, Point as CellPoint, Side},
    selection::{Selection, SelectionType},
    term::{Config, Term, TermMode, cell::Flags},
    vte::ansi::{Processor, Rgb},
};
use anyhow::Result;
use bytes::Bytes;
use gpui::*;
use render::terminal_font;
use scrollbar::ScrollbarState;
use search::SearchState;
use serde_json::json;
use std::{
    cell::RefCell,
    path::Path,
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

pub(crate) const DEFAULT_HISTORY: usize = 10_000;
// Alacritty indexes lines with i32 and adds the viewport height when reflowing.
pub(crate) const MAX_HISTORY: usize = i32::MAX as usize - 200;
const PANE_RIGHT_MARGIN: f32 = 5.0;
pub(crate) const BELL_AUTO_HIDE: Duration = Duration::from_secs(2);

static USAGE_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_usage_seq() -> u64 {
    USAGE_SEQ.fetch_add(1, Ordering::Relaxed)
}

pub const FAMILY: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else if cfg!(windows) {
    "Consolas"
} else {
    "DejaVu Sans Mono"
};

#[derive(Clone, Copy, Debug)]
struct SizeHint {
    cols: u16,
    rows: u16,
}

impl Dimensions for SizeHint {
    fn total_lines(&self) -> usize {
        self.rows as usize
    }
    fn screen_lines(&self) -> usize {
        self.rows as usize
    }
    fn columns(&self) -> usize {
        self.cols as usize
    }
}

#[derive(Clone, Default)]
struct Events(Rc<RefCell<Vec<AnsiEvent>>>);

impl EventListener for Events {
    fn send_event(&self, e: AnsiEvent) {
        self.0.borrow_mut().push(e)
    }
}

enum Transport {
    Local {
        profile: LocalProfile,
        process: LocalProcess,
    },
    Remote(Bridge, u64),
}

enum LocalProcess {
    WaitingForLayout(Vec<u8>),
    Running(Local),
    Failed,
}

struct LocalProfile {
    shell: String,
    args: Vec<String>,
    home: std::path::PathBuf,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    #[default]
    Connected,
    Reconnecting,
    Closed,
}

pub struct Pane {
    term: Term<Events>,
    parser: Processor,
    events: Events,
    transport: Transport,
    pub focus: FocusHandle,
    pub title: String,
    local_title: LocalTitleState,
    pub mark: Option<&'static crate::agent_mark::AgentMark>,
    pub connection: ConnectionState,
    pub status: String,
    pub font_size: f32,
    scrollback: usize,
    pub bell: bool,
    bell_background: bool,
    bell_generation: u64,
    pub bell_serial: u64,
    pub last_used: u64,
    pub activity: String,
    pub activity_blocked_kind: Option<String>,
    pub activity_progress: Option<u8>,
    pub activity_detail: Option<String>,
    pub activity_completion_id: Option<String>,
    pub waiting: u64,
    pub waiting_reason: Option<String>,
    pub pending_prompts: u32,
    pub draft: String,
    pub sending: bool,
    pub restoring: bool,
    pub sound: bool,
    pub image_paste_quality: crate::prefs::ImagePasteQuality,
    pub preparing_image: Option<Task<()>>,
    pub server: Option<String>,
    /// Dropped files on their way to this session's machine.
    pub upload: Option<UploadProgress>,
    pub session_key: Option<String>,
    pub files: serde_json::Value,
    pub file_previews: crate::workspace::files::FilePreviews,
    focus_subs: Vec<Subscription>,
    pub active: bool,
    bounds: Bounds<Pixels>,
    cell: Size<Pixels>,
    desired: Option<(u16, u16)>,
    pub(crate) grid_visible: bool,
    dragging: bool,
    selection_changed: bool,
    mouse_reported_button: Option<MouseButton>,
    last_mouse_motion: Option<(u8, usize, usize, u8)>,
    scroll_remainder: f32,
    pending_copy: Option<String>,
    marked: String,
    search: SearchState,
    scrollbar: ScrollbarState,
    osc_scanner: Osc7770Scanner,
    osc7501_scanner: Osc7501Scanner,
    checkpoint: CheckpointApplier,
    inline_images: inline_image::InlineImages,
    kitty_images: kitty_image::Images,
    /// A plain press on an inline image: releasing it there opens the viewer.
    image_press: Option<CellPoint>,
    /// A Ctrl or Cmd press on a link: releasing it on the same link opens it.
    link_press: Option<String>,
    ssh_bridge: SshBridgePane,
    ssh_paste_timeout: Option<Task<()>>,
    os_job_refresh: Option<Task<()>>,
    last_open_session: Option<(String, Instant)>,
}

const MAX_LOCAL_JOB_DEPTH: usize = 16;

/// Layered title model for local terminal panes:
/// 1. Explicit dynamic `OSC 0`/`OSC 2` title (while non-empty)
/// 2. Active shell job context pushed by Outpost's SSH hooks (works across WSL2/POSIX/PowerShell/cmd)
/// 3. Live OS foreground process fallback (for unbridged `ssh` and other foreground commands)
/// 4. Shell/profile `default_title`
struct LocalTitleState {
    default_title: String,
    osc_title: Option<String>,
    job_stack: Vec<String>,
    os_job_title: Option<String>,
}

impl LocalTitleState {
    fn new(default_title: String) -> Self {
        let default_title = if default_title.trim().is_empty() {
            "Terminal".to_owned()
        } else {
            default_title
        };
        Self {
            default_title,
            osc_title: None,
            job_stack: Vec::new(),
            os_job_title: None,
        }
    }

    fn effective(&self) -> &str {
        if let Some(t) = self.osc_title.as_deref() {
            return t;
        }
        if let Some(t) = self.job_stack.last().map(String::as_str) {
            return t;
        }
        if let Some(t) = self.os_job_title.as_deref() {
            return t;
        }
        &self.default_title
    }

    fn needs_os_job_refresh(&self) -> bool {
        self.osc_title.is_none() && self.job_stack.is_empty() && self.os_job_title.is_some()
    }

    fn set_osc_title(&mut self, raw: Option<&str>) {
        let cleaned = raw.and_then(normalize_osc_title);
        self.osc_title = cleaned;
        if self.osc_title.is_some() {
            self.os_job_title = None;
        }
    }

    fn apply_job_event(&mut self, job: Option<String>) {
        match job.and_then(|j| normalize_osc_title(&j)) {
            Some(label) => {
                if self.job_stack.len() >= MAX_LOCAL_JOB_DEPTH {
                    self.job_stack.remove(0);
                }
                self.job_stack.push(label);
                self.osc_title = None;
                self.os_job_title = None;
            }
            None => {
                self.job_stack.pop();
                self.osc_title = None;
            }
        }
    }

    fn set_os_job_title(&mut self, job: Option<String>) {
        self.os_job_title = job.and_then(|j| normalize_osc_title(&j));
    }
}

impl EventEmitter<PaneOpenSession> for Pane {}
impl EventEmitter<inline_image::OpenInlineImage> for Pane {}
pub struct PasteError(pub String);
/// Files dropped on an Outpost session: the workspace asks whether to paste their paths
/// or upload them first. `position` is where they were dropped, in the window.
pub struct PaneDropped {
    pub paths: Vec<std::path::PathBuf>,
    pub position: Point<Pixels>,
}
impl EventEmitter<PaneDropped> for Pane {}

/// Files dropped on an Outpost session, being uploaded to its machine.
#[derive(Clone, Debug, PartialEq)]
pub struct UploadProgress {
    /// The file being sent, which of how many.
    pub name: String,
    pub index: usize,
    pub count: usize,
    /// Bytes of the whole batch.
    pub sent: u64,
    pub total: u64,
}
impl EventEmitter<PasteError> for Pane {}
pub struct PaneNotice {
    pub message: String,
    pub sticky: bool,
}

impl PaneNotice {
    pub fn transient(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            sticky: false,
        }
    }
    pub fn sticky(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            sticky: true,
        }
    }
}

impl EventEmitter<PaneNotice> for Pane {}
pub struct PaneMenu {
    pub position: Point<Pixels>,
}
impl EventEmitter<PaneMenu> for Pane {}
pub struct PaneChanged;
impl EventEmitter<PaneChanged> for Pane {}

impl Pane {
    pub fn local(
        shell: &str,
        args: &[String],
        home: &Path,
        font_size: f32,
        w: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let title = Path::new(shell)
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Terminal")
            .to_owned();
        let transport = Transport::Local {
            profile: LocalProfile {
                shell: shell.into(),
                args: args.to_vec(),
                home: home.into(),
            },
            process: LocalProcess::WaitingForLayout(Vec::new()),
        };
        cx.new(|cx| Self::new(transport, title, font_size, w, cx))
    }

    /// What reopening this pane after a restart starts: its local shell, in the same
    /// profile, or the Outpost session it shows. None for a session it cannot name.
    pub(crate) fn reopen_record(&self) -> Option<serde_json::Value> {
        match &self.transport {
            Transport::Local { profile, .. } => Some(serde_json::json!({
                "local": { "shell": profile.shell, "args": profile.args },
            })),
            Transport::Remote(..) => self
                .session_key
                .as_ref()
                .map(|key| serde_json::json!({ "session": key, "title": self.title })),
        }
    }

    pub(crate) fn restarted_local(&self, w: &mut Window, cx: &mut App) -> Result<Entity<Self>> {
        let Transport::Local { profile, .. } = &self.transport else {
            anyhow::bail!("The local shell profile is unavailable.");
        };
        let pane = Self::local(
            &profile.shell,
            &profile.args,
            &profile.home,
            self.font_size,
            w,
            cx,
        );
        pane.update(cx, |next, _| {
            next.sound = self.sound;
            next.image_paste_quality = self.image_paste_quality;
            next.set_scrollback(self.scrollback);
        });
        Ok(pane)
    }

    pub fn remote(
        b: Bridge,
        id: u64,
        title: String,
        server: String,
        fs: f32,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut pane = Self::new(Transport::Remote(b, id), title, fs, w, cx);
        pane.server = Some(server);
        pane.connection = ConnectionState::Connecting;
        pane.restoring = true;
        pane.status = "Connecting…".into();
        pane
    }

    fn new(
        transport: Transport,
        title: String,
        font_size: f32,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let events = Events::default();
        let config = Config {
            scrolling_history: DEFAULT_HISTORY,
            ..Default::default()
        };
        let focus = cx.focus_handle();
        let local_title = LocalTitleState::new(title.clone());
        let title = if title.trim().is_empty() {
            local_title.default_title.clone()
        } else {
            title
        };
        Self {
            term: Term::new(config, &SizeHint { cols: 2, rows: 2 }, events.clone()),
            parser: Default::default(),
            events,
            transport,
            focus,
            title,
            local_title,
            mark: None,
            connection: ConnectionState::Connected,
            status: String::new(),
            font_size,
            scrollback: DEFAULT_HISTORY,
            bell: false,
            bell_background: false,
            bell_generation: 0,
            bell_serial: 0,
            last_used: next_usage_seq(),
            activity: String::new(),
            activity_blocked_kind: None,
            activity_progress: None,
            activity_detail: None,
            activity_completion_id: None,
            waiting: 0,
            waiting_reason: None,
            pending_prompts: 0,
            draft: String::new(),
            sending: false,
            restoring: false,
            sound: true,
            image_paste_quality: Default::default(),
            preparing_image: None,
            server: None,
            upload: None,
            session_key: None,
            files: serde_json::Value::Null,
            file_previews: Default::default(),
            focus_subs: Vec::new(),
            active: false,
            bounds: Bounds::default(),
            cell: size(px(8.), px(17.)),
            desired: None,
            grid_visible: false,
            dragging: false,
            selection_changed: false,
            mouse_reported_button: None,
            last_mouse_motion: None,
            scroll_remainder: 0.0,
            pending_copy: None,
            marked: String::new(),
            search: SearchState::default(),
            scrollbar: ScrollbarState::default(),
            osc_scanner: Osc7770Scanner::new(crate::ssh_bridge::is_enabled()),
            osc7501_scanner: Osc7501Scanner::default(),
            checkpoint: CheckpointApplier::default(),
            inline_images: Default::default(),
            kitty_images: Default::default(),
            image_press: None,
            link_press: None,
            ssh_bridge: SshBridgePane::default(),
            ssh_paste_timeout: None,
            os_job_refresh: None,
            last_open_session: None,
        }
    }

    pub fn bind_focus(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.sync_focus(w, cx);
        self.focus_subs = vec![
            cx.on_focus(&self.focus, w, |s, w, cx| {
                s.sync_focus(w, cx);
                cx.emit(PaneChanged)
            }),
            cx.on_blur(&self.focus, w, |s, w, cx| s.sync_focus(w, cx)),
            cx.observe_window_activation(w, |s, w, cx| s.sync_focus(w, cx)),
        ];
    }

    pub fn command(&self, op: &str, mut args: serde_json::Value) {
        if let Transport::Remote(b, id) = &self.transport {
            args["op"] = op.into();
            args["pane"] = (*id).into();
            b.call(args)
        }
    }

    pub fn ack(&self, seq: u64) {
        if let Transport::Remote(b, id) = &self.transport {
            b.ack(*id, seq);
        }
    }

    pub fn send_resize(&self, cols: u16, rows: u16) {
        if let Transport::Remote(b, id) = &self.transport {
            b.resize(*id, cols, rows);
        }
    }

    pub fn send_image(&self, data: Vec<u8>, mime: String, as_path: bool) {
        if let Transport::Remote(b, id) = &self.transport {
            b.image(
                *id,
                data,
                mime,
                Some(if as_path { "path".into() } else { "attachment".into() }),
            );
        }
    }

    pub fn reconnect(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.transport, Transport::Remote(..)) {
            return;
        }
        // Reset transient pane state to match a freshly opened remote pane,
        // and resync measured size + focus before the service mints a fresh launch.
        self.preparing_image = None;
        self.connection = ConnectionState::Connecting;
        self.restoring = true;
        self.status = "Connecting…".into();
        self.sending = false;
        self.waiting = 0;
        self.waiting_reason = None;
        self.activity.clear();
        self.activity_blocked_kind = None;
        self.activity_progress = None;
        self.activity_detail = None;
        self.files = serde_json::Value::Null;
        self.file_previews = Default::default();
        self.pending_copy = None;
        self.dragging = false;
        self.selection_changed = false;
        self.mouse_reported_button = None;
        self.last_mouse_motion = None;
        self.scroll_remainder = 0.0;
        self.marked.clear();
        self.events.0.borrow_mut().clear();
        self.osc_scanner.reset();
        if let Some((cols, rows)) = self.desired {
            self.send_resize(cols, rows);
        }
        self.command("focus", json!({"active": self.active}));
        self.command("reconnect", json!({}));
        cx.emit(PaneChanged);
        cx.notify();
    }

    pub fn can_paste_image(&self) -> bool {
        self.server.is_some() || self.ssh_bridge.is_active()
    }

    pub(super) fn acknowledge_local_finished(&mut self, cx: &mut Context<Self>) {
        if self.server.is_none() && self.activity == "finished" {
            self.activity = "idle".into();
            self.activity_detail = None;
            cx.emit(PaneChanged);
        }
    }

    pub(super) fn clear_local_activity(&mut self, cx: &mut Context<Self>) {
        if !self.activity.is_empty()
            || self.activity_blocked_kind.is_some()
            || self.activity_progress.is_some()
            || self.activity_detail.is_some()
        {
            self.activity.clear();
            self.activity_blocked_kind = None;
            self.activity_progress = None;
            self.activity_detail = None;
            cx.emit(PaneChanged);
        }
    }

    fn apply_local_program_status(
        &mut self,
        report: ProgramStatusReport,
        cx: &mut Context<Self>,
    ) {
        // Sub-task reports never override the pane's root turn state.
        if report.id.is_some() {
            return;
        }
        if report.state == ProgramStatusState::Clear {
            self.clear_local_activity(cx);
            return;
        }
        // Latch an unacknowledged `finished` state across a subsequent `idle` report,
        // matching `machine/activity.ts`.
        if report.state == ProgramStatusState::Idle && self.activity == "finished" {
            return;
        }
        let next_activity = match report.state {
            ProgramStatusState::Idle => "idle",
            ProgramStatusState::Working => "working",
            ProgramStatusState::Done => "finished",
            ProgramStatusState::Blocked => "waiting",
            ProgramStatusState::Error => "error",
            ProgramStatusState::Clear => "",
        };
        let next_blocked = if report.state == ProgramStatusState::Blocked {
            report.kind.clone()
        } else {
            None
        };
        let next_progress = if matches!(
            report.state,
            ProgramStatusState::Working | ProgramStatusState::Blocked
        ) {
            report.progress
        } else {
            None
        };
        let next_detail = report.format_detail();
        if self.activity != next_activity
            || self.activity_blocked_kind != next_blocked
            || self.activity_progress != next_progress
            || self.activity_detail != next_detail
        {
            self.activity = next_activity.into();
            self.activity_blocked_kind = next_blocked;
            self.activity_progress = next_progress;
            self.activity_detail = next_detail;
            cx.emit(PaneChanged);
        }
    }

    fn schedule_ssh_paste_timeout(
        &mut self,
        token: u64,
        duration: Duration,
        cx: &mut Context<Self>,
    ) {
        // Storing the Task cancels any earlier handshake or chunk timer automatically.
        self.ssh_paste_timeout = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(duration).await;
            let _ = this.update(cx, |pane, cx| {
                if let Some((cancel_frame, message)) = pane.ssh_bridge.on_timeout(token) {
                    pane.ssh_paste_timeout = None;
                    if let Some(frame) = cancel_frame {
                        pane.write(frame, cx);
                    }
                    cx.emit(PasteError(message));
                }
            });
        }));
    }

    fn apply_ssh_bridge_actions(&mut self, actions: SshBridgeActions, cx: &mut Context<Self>) {
        for frame in actions.send_frames {
            self.write(frame, cx);
        }
        if let Some((token, duration)) = actions.schedule_timeout {
            self.schedule_ssh_paste_timeout(token, duration, cx);
        } else if !self.ssh_bridge.has_transfer() {
            self.ssh_paste_timeout = None;
        }
        if actions.clear_activity {
            self.clear_local_activity(cx);
        }
        if let Some(notice) = actions.notice {
            cx.emit(PaneNotice::transient(notice));
        }
        if let Some(error) = actions.error {
            cx.emit(PasteError(error));
        }
    }

    pub(super) fn start_ssh_image_paste(
        &mut self,
        mime: &str,
        bytes: Vec<u8>,
        as_path: bool,
        cx: &mut Context<Self>,
    ) {
        match self.ssh_bridge.begin_paste(mime, bytes, as_path) {
            Ok((token, begin_frame)) => {
                cx.emit(PaneNotice::sticky("Uploading image…"));
                self.write(begin_frame, cx);
                self.schedule_ssh_paste_timeout(token, Duration::from_secs(3), cx);
            }
            Err(error) => cx.emit(PasteError(error)),
        }
    }

    pub fn feed(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        let local = matches!(self.transport, Transport::Local { .. });
        let (filtered_7770, osc7770_events) = self.osc_scanner.scan(bytes);
        let after_7770 = filtered_7770.as_deref().unwrap_or(bytes);
        let (filtered_7501, osc7501_events) = if local {
            self.osc7501_scanner.scan(after_7770)
        } else {
            (None, Vec::new())
        };
        let feed_bytes = filtered_7501.as_deref().unwrap_or(after_7770);
        for segment in self.inline_images.scanner.scan(feed_bytes) {
            match segment {
                inline_image::Segment::Bytes(bytes) => self.parser.advance(&mut self.term, &bytes),
                inline_image::Segment::Place(placement) if !local => {
                    // A synchronized update holds its output back until it ends.
                    // Apply the buffered cursor movement before positioning an image.
                    if self.parser.sync_bytes_count() > 0 {
                        self.parser.stop_sync(&mut self.term);
                    }
                    self.place_image(&placement);
                }
                inline_image::Segment::Place(_) => {}
                inline_image::Segment::Remove(remove) if !local => {
                    if self.parser.sync_bytes_count() > 0 {
                        self.parser.stop_sync(&mut self.term);
                    }
                    self.remove_images(&remove);
                }
                inline_image::Segment::Remove(_) => {}
                inline_image::Segment::Kitty(frame) => self.kitty_image(&frame, cx),
            }
        }
        if self.search.active {
            self.search.dirty = true;
        }
        for event in osc7770_events {
            match event {
                Osc7770Event::OpenSession(req) if !self.restoring => {
                    let now = Instant::now();
                    let duplicate = self.last_open_session.as_ref().is_some_and(|(id, at)| {
                        *id == req.session_id && now.duration_since(*at) < Duration::from_secs(2)
                    });
                    if !duplicate {
                        self.last_open_session = Some((req.session_id.clone(), now));
                        cx.emit(req);
                    }
                }
                Osc7770Event::SshBridge(msg) if local => {
                    let actions = self.ssh_bridge.handle_remote(msg);
                    self.apply_ssh_bridge_actions(actions, cx);
                }
                Osc7770Event::LocalJob(job) if local => {
                    self.local_title.apply_job_event(job);
                    self.sync_local_title(true, cx);
                }
                _ => {}
            }
        }
        for event in osc7501_events {
            match event {
                Osc7501Event::Query { bel } => {
                    self.write(osc7501::format_query_reply(bel), cx);
                }
                Osc7501Event::Report(report) => {
                    self.apply_local_program_status(report, cx);
                }
            }
        }
        let events = std::mem::take(&mut *self.events.0.borrow_mut());
        for e in events {
            match e {
                AnsiEvent::Title(s) if local => {
                    self.local_title.set_osc_title(Some(&s));
                    self.sync_local_title(self.local_title.osc_title.is_none(), cx);
                }
                AnsiEvent::ResetTitle if local => {
                    self.local_title.set_osc_title(None);
                    self.sync_local_title(true, cx);
                }
                AnsiEvent::PtyWrite(data) if local => self.write(data.into_bytes(), cx),
                AnsiEvent::ClipboardStore(_, text)
                    if !self.restoring && text.len() <= 1024 * 1024 =>
                {
                    if self.active {
                        self.pending_copy = None;
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        cx.emit(PaneNotice::transient("Copied to clipboard"));
                    } else if !text.is_empty() {
                        // Background panes never overwrite the system clipboard unprompted;
                        // keep the text available for an explicit Copy action.
                        self.pending_copy = Some(text);
                    }
                }
                AnsiEvent::ColorRequest(i, reply) if local && i < 269 => {
                    let v = self.term.colors()[i]
                        .map(|c| u32::from_be_bytes([0, c.r, c.g, c.b]))
                        .unwrap_or_else(|| colors::indexed(i));
                    self.write(
                        reply(Rgb {
                            r: (v >> 16) as u8,
                            g: (v >> 8) as u8,
                            b: v as u8,
                        })
                        .into_bytes(),
                        cx,
                    )
                }
                AnsiEvent::TextAreaSizeRequest(reply) if local => self.write(
                    reply(WindowSize {
                        num_cols: self.term.columns() as u16,
                        num_lines: self.term.screen_lines() as u16,
                        cell_width: f32::from(self.cell.width) as u16,
                        cell_height: f32::from(self.cell.height) as u16,
                    })
                    .into_bytes(),
                    cx,
                ),
                AnsiEvent::Bell if !self.restoring => {
                    self.bell = true;
                    self.bell_background = !self.active;
                    self.bell_serial = self.bell_serial.wrapping_add(1);
                    if self.active && self.sound {
                        crate::sound::play_system_bell();
                    }
                    if self.active {
                        self.schedule_bell_auto_hide(cx);
                    }
                    cx.emit(PaneChanged);
                }
                _ => {}
            }
        }
        cx.notify()
    }

    pub fn geometry(&mut self, cols: u16, rows: u16) {
        self.term.resize(SizeHint {
            cols: cols.clamp(2, 400),
            rows: rows.clamp(2, 200),
        });
        if self.search.active {
            self.search.dirty = true;
        }
    }

    pub fn set_scrollback(&mut self, lines: usize) {
        if self.scrollback == lines {
            return;
        }
        if lines < self.term.history_size() {
            self.term.selection = None;
        }
        self.scrollback = lines;
        self.term.set_options(Config {
            scrolling_history: lines,
            ..Config::default()
        });
        if self.search.active {
            self.search.dirty = true;
        }
    }

    pub fn apply_checkpoint(&mut self, part: &Checkpoint, cx: &mut Context<Self>) {
        if let Checkpoint::Begin { cols, rows, .. } = part {
            self.reset(*cols, *rows);
        }
        let config = Config {
            scrolling_history: self.scrollback,
            ..Default::default()
        };
        let events = self.events.clone();
        if self
            .checkpoint
            .apply(part, &mut self.term, &mut self.parser, config, || events)
            .is_ok()
        {
            if self.checkpoint.seen_inline_images() {
                self.inline_images.seen = true;
            }
            // Discard VT query/title/bell side effects synthesized during historical restore.
            self.events.0.borrow_mut().clear();
            if self.search.active {
                self.search.dirty = true;
            }
            cx.notify();
        }
    }

    pub fn reset(&mut self, cols: u16, rows: u16) {
        self.grid_visible = false;
        self.pending_copy = None;
        self.dragging = false;
        self.selection_changed = false;
        self.mouse_reported_button = None;
        self.last_mouse_motion = None;
        self.scroll_remainder = 0.0;
        self.marked.clear();
        self.events.0.borrow_mut().clear();
        self.scrollbar = ScrollbarState::default();
        self.osc_scanner.reset();
        self.osc7501_scanner.reset();
        self.checkpoint.reset();
        self.inline_images.scanner.reset();
        self.inline_images.seen = false;
        self.inline_images.generation = self.inline_images.generation.wrapping_add(1);
        self.kitty_images.clear();
        self.inline_images
            .images
            .retain(|_, image| matches!(image, inline_image::Loaded::Ready { .. }));
        self.ssh_bridge.clear();
        self.ssh_paste_timeout = None;
        self.term = Term::new(
            Config {
                scrolling_history: self.scrollback,
                ..Default::default()
            },
            &SizeHint { cols, rows },
            self.events.clone(),
        );
        self.parser = Default::default();
        if self.search.active {
            self.search.matches.clear();
            self.search.current = None;
            self.search.truncated = false;
            self.search.dirty = true;
        }
    }

    pub fn clear_screen(&mut self, remote: bool, cx: &mut Context<Self>) {
        if remote && matches!(self.transport, Transport::Remote(..)) {
            self.command("clear", json!({}));
            return;
        }
        // Preserve the current input line, including its attributes and cursor column.
        let saved = self.term.grid().cursor.clone();
        let line = self.term.grid()[saved.point.line].clone();
        self.feed(b"\x1b[2J\x1b[3J\x1b[H", cx);
        self.term.grid_mut()[Line(0)] = line;
        self.term.grid_mut().cursor.point.column = saved.point.column;
        self.term.selection = None;
        if self.search.active {
            self.search.dirty = true;
        }
    }

    pub fn touch_used(&mut self) {
        self.last_used = next_usage_seq();
    }

    pub fn clear_bell(&mut self, cx: &mut Context<Self>) {
        self.bell_generation = self.bell_generation.wrapping_add(1);
        self.bell_background = false;
        if self.bell {
            self.bell = false;
            cx.emit(PaneChanged);
            cx.notify();
        }
    }

    fn schedule_bell_auto_hide(&mut self, cx: &mut Context<Self>) {
        self.bell_generation = self.bell_generation.wrapping_add(1);
        let generation = self.bell_generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(BELL_AUTO_HIDE).await;
            let _ = this.update(cx, |pane, cx| {
                if pane.bell && pane.bell_generation == generation && pane.active {
                    pane.bell = false;
                    pane.bell_background = false;
                    cx.emit(PaneChanged);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub fn focus_terminal(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(w, cx);
        // A newly inserted pane can receive focus before its subscription is installed.
        self.sync_focus(w, cx);
    }

    fn sync_focus(&mut self, w: &Window, cx: &mut Context<Self>) {
        let active = w.is_window_active() && self.focus.is_focused(w);
        if active == self.active {
            return;
        }
        self.active = active;
        if active {
            self.touch_used();
            if self.bell {
                self.schedule_bell_auto_hide(cx);
            }
            self.acknowledge_local_finished(cx);
            cx.emit(PaneChanged);
        } else if self.bell && !self.bell_background {
            // The bell fired while this pane was already active; leaving it dismisses the flash.
            self.clear_bell(cx);
        } else {
            // Cancel any pending auto-hide so flicking past a background alert keeps it unread.
            self.bell_generation = self.bell_generation.wrapping_add(1);
        }
        self.command("focus", json!({"active":active}));
        if matches!(self.transport, Transport::Local { .. })
            && self.term.mode().contains(TermMode::FOCUS_IN_OUT)
        {
            self.write(
                if active {
                    b"\x1b[I".to_vec()
                } else {
                    b"\x1b[O".to_vec()
                },
                cx,
            );
        }
        cx.notify()
    }

    pub fn write(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if bytes.is_empty() {
            return;
        }
        match &mut self.transport {
            Transport::Local { process, .. } => {
                let result = match process {
                    LocalProcess::WaitingForLayout(input)
                        if input.len() + bytes.len() <= 1024 * 1024 =>
                    {
                        input.extend(bytes);
                        Ok(())
                    }
                    LocalProcess::WaitingForLayout(_) => {
                        Err(anyhow::anyhow!("Shell input queue unavailable"))
                    }
                    LocalProcess::Running(pty) => pty.send(bytes),
                    LocalProcess::Failed => return,
                };
                if let Err(e) = result {
                    self.status = e.to_string();
                    cx.emit(PaneChanged)
                }
            }
            Transport::Remote(b, id) => b.input(*id, bytes),
        }
    }

    fn user_write(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        let was_scrolled = self.term.grid().display_offset() > 0;
        self.term.scroll_display(Scroll::Bottom);
        if was_scrolled {
            self.note_scroll_activity(cx);
        }
        self.term.selection = None;
        self.acknowledge_local_finished(cx);
        self.write(bytes, cx);
        cx.notify()
    }

    /// Files dropped on a local terminal type their paths, as in other terminals, quoted
    /// as its shell reads them. On an Outpost session the workspace asks first whether to
    /// paste the paths on this computer or to upload the files and paste theirs.
    pub fn drop_paths(
        &mut self,
        paths: &[std::path::PathBuf],
        position: Point<Pixels>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() {
            return;
        }
        self.focus_terminal(w, cx);
        match &self.transport {
            Transport::Local { profile, .. } => {
                let style = dropped_paths::PathStyle::for_shell(&profile.shell);
                self.paste(dropped_paths::dropped_text(style, paths), cx);
            }
            Transport::Remote(..) => cx.emit(PaneDropped {
                paths: paths.to_vec(),
                position,
            }),
        }
    }

    /// Paste dropped files' paths on this computer, as this computer writes them.
    pub fn paste_local_paths(&mut self, paths: &[std::path::PathBuf], cx: &mut Context<Self>) {
        let style = dropped_paths::PathStyle::native();
        self.paste(dropped_paths::dropped_text(style, paths), cx);
    }

    pub fn paste(&mut self, text: String, cx: &mut Context<Self>) {
        if text.is_empty() {
            return;
        }
        let text = text
            .replace('\x1b', "")
            .replace("\r\n", "\r")
            .replace('\n', "\r");
        let input = if self.term.mode().contains(TermMode::BRACKETED_PASTE) {
            format!("\x1b[200~{text}\x1b[201~")
        } else {
            text
        };
        let bytes = input.into_bytes();
        if bytes.len() > 1024 * 1024 {
            cx.emit(PasteError(
                "Clipboard text is larger than 1 MiB. Paste a smaller section.".into(),
            ));
            return;
        }
        self.user_write(bytes, cx);
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        let mut sel = Selection::new(
            SelectionType::Simple,
            CellPoint::new(Line(-(self.term.history_size() as i32)), Column(0)),
            Side::Left,
        );
        sel.update(
            CellPoint::new(
                Line(self.term.screen_lines() as i32 - 1),
                Column(self.term.columns() - 1),
            ),
            Side::Right,
        );
        self.term.selection = Some(sel);
        cx.notify()
    }

    pub fn has_selection(&self) -> bool {
        self.term
            .selection
            .as_ref()
            .and_then(|s| s.to_range(&self.term))
            .is_some()
    }

    pub fn can_copy(&self) -> bool {
        self.has_selection() || self.pending_copy.is_some()
    }

    pub fn copy(&mut self, cx: &mut App) -> bool {
        let text = self
            .term
            .selection_to_string()
            .filter(|t| !t.is_empty())
            .or_else(|| self.pending_copy.take().filter(|t| !t.is_empty()));
        let Some(text) = text else {
            return false;
        };
        self.pending_copy = None;
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        true
    }

    pub fn selected_string(&self) -> Option<String> {
        self.term.selection_to_string().filter(|s| !s.is_empty())
    }

    pub(crate) fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }

    #[cfg(feature = "ui-tests")]
    pub fn screen_text(&self) -> String {
        (0..self.term.screen_lines() as i32)
            .map(|y| {
                (0..self.term.columns())
                    .map(|x| self.term.grid()[Line(y)][Column(x)].c)
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub(super) fn layout(&mut self, b: Bounds<Pixels>, cx: &mut Context<Self>) {
        self.bounds = b;
        let ts = cx.text_system();
        let id = ts.resolve_font(&terminal_font(Flags::empty()));
        let cw = ts
            .advance(id, px(self.font_size), 'M')
            .map(|a| a.width)
            .unwrap_or(px(self.font_size * 0.61));
        self.cell = size(cw, px((self.font_size * 1.24).ceil()));
        let usable_w = (b.size.width - px(PANE_RIGHT_MARGIN)).max(px(0.));
        let cols = (usable_w / cw).floor();
        let rows = (b.size.height / self.cell.height).floor();
        if !cols.is_finite() || !rows.is_finite() || cols < 2. || rows < 2. {
            return;
        }
        let dims = (cols.min(400.) as u16, rows.min(200.) as u16);
        if self.desired == Some(dims) {
            return;
        }
        self.desired = Some(dims);
        if let Transport::Local { profile, process } = &mut self.transport {
            match process {
                LocalProcess::WaitingForLayout(input) => {
                    match Local::open(&profile.shell, &profile.args, &profile.home, dims.0, dims.1)
                    {
                        Ok((pty, output)) => {
                            if !input.is_empty()
                                && let Err(error) = pty.send(std::mem::take(input))
                            {
                                self.status = error.to_string();
                                cx.emit(PaneChanged);
                            }
                            *process = LocalProcess::Running(pty);
                            Self::read_shell(output, cx);
                        }
                        Err(error) => {
                            *process = LocalProcess::Failed;
                            self.status = error.to_string();
                            cx.emit(PaneChanged);
                            cx.notify();
                            return;
                        }
                    }
                }
                LocalProcess::Running(pty) => {
                    let _ = pty.resize(dims.0, dims.1);
                }
                LocalProcess::Failed => return,
            }
            self.geometry(dims.0, dims.1);
            self.grid_visible = true;
        } else {
            self.send_resize(dims.0, dims.1);
        }
    }

    fn read_shell(stream: async_channel::Receiver<Output>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            while let Ok(output) = stream.recv().await {
                if this
                    .update(cx, |s, cx| match output {
                        Output::Bytes(bytes) => s.feed(&bytes, cx),
                        Output::Closed(reason) => {
                            s.ssh_bridge.clear();
                            s.ssh_paste_timeout = None;
                            s.os_job_refresh = None;
                            s.local_title.job_stack.clear();
                            s.local_title.os_job_title = None;
                            s.clear_local_activity(cx);
                            s.status = reason;
                            cx.emit(PaneChanged);
                            cx.notify()
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    /// Apply a placement as the machine did. iTerm2 images advance the cursor;
    /// Kitty previews preserve it.
    fn place_image(&mut self, placement: &inline_image::Placement) {
        inline_image::place_image_on_term(&mut self.term, placement);
        self.inline_images.seen = true;
    }

    fn remove_images(&mut self, remove: &inline_image::Remove) {
        if !self.inline_images.seen {
            return;
        }
        inline_image::remove_images_from_term(&mut self.term, remove);
    }

    fn kitty_image(&mut self, frame: &[u8], cx: &mut Context<Self>) {
        if self.parser.sync_bytes_count() > 0 {
            self.parser.stop_sync(&mut self.term);
        }
        let cursor = self.term.grid().cursor.point;
        let position = kitty_image::Position {
            col: cursor.column.0,
            row: cursor.line.0.max(0) as usize,
            alternate: self.term.mode().contains(TermMode::ALT_SCREEN),
        };
        let Some(work) = self.kitty_images.feed(frame, position) else {
            return;
        };
        let decoded = cx.background_spawn(async move {
            kitty_image::load(work.encoded)
                .unwrap_or(inline_image::Loaded::Failed { permanent: true })
        });
        cx.spawn(async move |pane, cx| {
            let loaded = decoded.await;
            let _ = pane.update(cx, |pane, cx| {
                pane.kitty_images.decoded(work.id, work.revision, loaded);
                cx.notify();
            });
        })
        .detach();
    }

    /// Retry inline images that failed transiently or were interrupted by a disconnect.
    pub fn retry_inline_images(&mut self, cx: &mut Context<Self>) {
        self.inline_images.generation = self.inline_images.generation.wrapping_add(1);
        let before = self.inline_images.images.len();
        self.inline_images.images.retain(|_, image| {
            matches!(
                image,
                inline_image::Loaded::Ready { .. } | inline_image::Loaded::Failed { permanent: true }
            )
        });
        if self.inline_images.seen || self.inline_images.images.len() != before {
            cx.notify();
        }
    }

    /// A session's inline image bytes arrived (zero base64).
    pub fn inline_image_loaded(
        &mut self,
        id: String,
        mime: String,
        data: Bytes,
        cx: &mut Context<Self>,
    ) {
        let Some(&inline_image::Loaded::Loading { generation, .. }) =
            self.inline_images.images.get(&id)
        else {
            return;
        };
        if generation != self.inline_images.generation {
            return;
        }
        let work = cx.background_spawn(async move { inline_image::load(&mime, data.to_vec()) });
        cx.spawn(async move |pane, cx| {
            let result = work.await;
            let _ = pane.update(cx, |p, cx| {
                if !matches!(
                    p.inline_images.images.get(&id),
                    Some(inline_image::Loaded::Loading {
                        generation: current,
                        ..
                    }) if *current == generation && p.inline_images.generation == generation
                ) {
                    return;
                }
                let loaded = result.unwrap_or(inline_image::Loaded::Failed { permanent: true });
                p.inline_images.images.insert(id, loaded);
                cx.notify();
            });
        })
        .detach();
    }

    /// A session's inline image could not be read.
    pub fn inline_image_failed(&mut self, id: String, retryable: bool, cx: &mut Context<Self>) {
        let Some(&inline_image::Loaded::Loading {
            generation,
            attempts,
        }) = self.inline_images.images.get(&id)
        else {
            return;
        };
        if generation != self.inline_images.generation {
            return;
        }
        if retryable && attempts < inline_image::MAX_AUTO_RETRIES {
            let next = attempts + 1;
            self.inline_images.images.insert(
                id.clone(),
                inline_image::Loaded::Retry {
                    attempts: next,
                    waiting: true,
                },
            );
            let delay = inline_image::retry_delay(next);
            cx.spawn(async move |pane, cx| {
                cx.background_executor().timer(delay).await;
                let _ = pane.update(cx, |p, cx| {
                    if p.inline_images.generation != generation {
                        return;
                    }
                    if matches!(
                        p.inline_images.images.get(&id),
                        Some(inline_image::Loaded::Retry {
                            attempts,
                            waiting: true
                        }) if *attempts == next
                    ) {
                        p.inline_images.images.insert(
                            id,
                            inline_image::Loaded::Retry {
                                attempts: next,
                                waiting: false,
                            },
                        );
                        cx.notify();
                    }
                });
            })
            .detach();
        } else {
            self.inline_images.images.insert(
                id,
                inline_image::Loaded::Failed {
                    permanent: !retryable,
                },
            );
        }
        cx.notify();
    }

    /// The link on a screen cell, and the cursor, for tests of image placement.
    #[cfg(feature = "ui-tests")]
    pub(crate) fn cell_link(&self, line: i32, col: usize) -> Option<String> {
        self.term.grid()[Line(line)][Column(col)]
            .hyperlink()
            .map(|link| link.uri().to_owned())
    }
    #[cfg(feature = "ui-tests")]
    pub(crate) fn cursor_cell(&self) -> (i32, usize) {
        let point = self.term.grid().cursor.point;
        (point.line.0, point.column.0)
    }
    #[cfg(feature = "ui-tests")]
    pub(crate) fn inline_image_ready(&self, id: &str) -> bool {
        matches!(
            self.inline_images.images.get(id),
            Some(inline_image::Loaded::Ready { .. })
        )
    }

    /// The loaded inline image under a cell, as the viewer opens it.
    fn inline_image_at(&self, point: CellPoint) -> Option<inline_image::OpenInlineImage> {
        if !self.inline_images.seen {
            return None;
        }
        let tile = inline_image::image_tile_at(&self.term, point.line, point.column.0)?;
        match self.inline_images.images.get(&tile.id)? {
            inline_image::Loaded::Ready {
                original,
                width,
                height,
                ..
            } => Some(inline_image::OpenInlineImage {
                id: tile.id,
                image: original.clone(),
                size: (*width as u32, *height as u32),
            }),
            _ => None,
        }
    }
}

impl Drop for Pane {
    fn drop(&mut self) {
        self.command("close", json!({}))
    }
}

impl Pane {
    fn query_foreground_job(&self) -> Option<String> {
        let Transport::Local {
            process: LocalProcess::Running(pty),
            ..
        } = &self.transport
        else {
            return None;
        };
        pty.foreground_job_title()
    }

    fn sync_local_title(&mut self, query_os_if_needed: bool, cx: &mut Context<Self>) {
        if query_os_if_needed
            && self.local_title.osc_title.is_none()
            && self.local_title.job_stack.is_empty()
        {
            let os_job = self.query_foreground_job();
            self.local_title.set_os_job_title(os_job);
        }
        let next = self.local_title.effective().to_owned();
        if self.title != next {
            self.title = next;
            cx.emit(PaneChanged);
        }
        if self.local_title.needs_os_job_refresh() {
            if self.os_job_refresh.is_none() {
                self.os_job_refresh = Some(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_secs(1))
                            .await;
                        let keep_going = this
                            .update(cx, |s, cx| {
                                if !s.local_title.needs_os_job_refresh() {
                                    s.os_job_refresh = None;
                                    return false;
                                }
                                let os_job = s.query_foreground_job();
                                s.local_title.set_os_job_title(os_job);
                                let next = s.local_title.effective().to_owned();
                                if s.title != next {
                                    s.title = next;
                                    cx.emit(PaneChanged);
                                    cx.notify();
                                }
                                if !s.local_title.needs_os_job_refresh() {
                                    s.os_job_refresh = None;
                                    return false;
                                }
                                true
                            })
                            .unwrap_or(false);
                        if !keep_going {
                            break;
                        }
                    }
                }));
            }
        } else {
            self.os_job_refresh = None;
        }
    }

    /// Where the terminal grid was last laid out, in the window.
    pub(crate) fn grid_bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }
}

#[cfg(feature = "ui-tests")]
impl Pane {
    #[cfg(unix)]
    pub(crate) fn measured_size(&self) -> Option<(u16, u16)> {
        self.desired
    }
    pub(crate) fn bounds_for_test(&self) -> Bounds<Pixels> {
        self.bounds
    }
    pub(crate) fn cell_for_test(&self) -> Size<Pixels> {
        self.cell
    }
    pub(crate) fn display_offset_for_test(&self) -> usize {
        self.term.grid().display_offset()
    }
    pub(crate) fn history_size_for_test(&self) -> usize {
        self.term.history_size()
    }
    pub(crate) fn scrollbar_hovered_for_test(&self) -> bool {
        self.scrollbar.hovered
    }
    pub fn key_for_test(&mut self, key: &'static str, w: &mut Window, cx: &mut Context<Self>) {
        self.key(
            &KeyDownEvent {
                keystroke: Keystroke::parse(key).unwrap(),
                is_held: false,
                prefer_character_input: false,
            },
            w,
            cx,
        )
    }
}

fn normalize_osc_title(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(test)]
pub(super) mod tests {
    use super::{Events, LocalTitleState, SizeHint};
    use alacritty_terminal::{
        event::Event as AnsiEvent,
        term::{Config, Term},
        vte::ansi::Processor,
    };
    use outpost_vt::osc7770::{Osc7770Event, Osc7770Scanner};

    pub(super) fn term_with(bytes: &[u8], cols: u16, rows: u16) -> Term<Events> {
        let mut term = Term::new(Config::default(), &SizeHint { cols, rows }, Events::default());
        let mut parser: Processor = Default::default();
        parser.advance(&mut term, bytes);
        term
    }

    #[test]
    fn empty_osc_title_and_reset_title_restore_ssh_job_or_default_title() {
        fn feed(
            scanner: &mut Osc7770Scanner,
            parser: &mut Processor,
            term: &mut Term<Events>,
            events: &Events,
            state: &mut LocalTitleState,
            os_job: Option<&str>,
            bytes: &[u8],
        ) {
            let (filtered, osc7770_events) = scanner.scan(bytes);
            let feed_bytes = filtered.as_deref().unwrap_or(bytes);
            parser.advance(term, feed_bytes);
            for ev in osc7770_events {
                if let Osc7770Event::LocalJob(job) = ev {
                    state.apply_job_event(job);
                    if state.osc_title.is_none() && state.job_stack.is_empty() {
                        state.set_os_job_title(os_job.map(str::to_owned));
                    }
                }
            }
            for ev in std::mem::take(&mut *events.0.borrow_mut()) {
                match ev {
                    AnsiEvent::Title(s) => {
                        state.set_osc_title(Some(&s));
                        if state.osc_title.is_none() && state.job_stack.is_empty() {
                            state.set_os_job_title(os_job.map(str::to_owned));
                        }
                    }
                    AnsiEvent::ResetTitle => {
                        state.set_osc_title(None);
                        if state.job_stack.is_empty() {
                            state.set_os_job_title(os_job.map(str::to_owned));
                        }
                    }
                    _ => {}
                }
            }
        }

        let events = Events::default();
        let mut term = Term::new(Config::default(), &SizeHint { cols: 80, rows: 24 }, events.clone());
        let mut parser: Processor = Default::default();
        let mut scanner = Osc7770Scanner::default();
        let mut state = LocalTitleState::new("pwsh".into());

        // 1. Local shell starts and emits its title; SSH hook starts `ssh root@10.9.185.84`.
        feed(&mut scanner, &mut parser, &mut term, &events, &mut state, None, b"\x1b]0;C:\\Users\\ke-wang\x07");
        assert_eq!(state.effective(), "C:\\Users\\ke-wang");

        feed(&mut scanner, &mut parser, &mut term, &events, &mut state, None, b"\x1b]7770;outpost;job;ssh root@10.9.185.84\x07");
        assert_eq!(state.effective(), "ssh root@10.9.185.84");

        // 2. Remote shell sets its title, then codex overrides it, then codex clears it with empty OSC 0.
        feed(&mut scanner, &mut parser, &mut term, &events, &mut state, None, b"\x1b]0;root@devbox: ~\x07");
        assert_eq!(state.effective(), "root@devbox: ~");

        feed(&mut scanner, &mut parser, &mut term, &events, &mut state, None, b"\x1b]0;codex\x07");
        assert_eq!(state.effective(), "codex");

        feed(&mut scanner, &mut parser, &mut term, &events, &mut state, None, b"\x1b]0;\x07");
        assert_eq!(state.effective(), "ssh root@10.9.185.84");

        // Whitespace-only OSC 2 also keeps the SSH job fallback.
        feed(&mut scanner, &mut parser, &mut term, &events, &mut state, None, b"\x1b]2;   \t \x07");
        assert_eq!(state.effective(), "ssh root@10.9.185.84");

        // 3. Exiting SSH pops job context and clears stale remote title back to default.
        feed(&mut scanner, &mut parser, &mut term, &events, &mut state, None, b"\x1b]7770;outpost;job;\x07");
        assert_eq!(state.effective(), "pwsh");

        // 4. Unbridged SSH (no job_stack): empty OSC 0 falls back to OS foreground job inspection.
        feed(&mut scanner, &mut parser, &mut term, &events, &mut state, Some("ssh root@10.9.185.84"), b"\x1b]0;codex\x07");
        assert_eq!(state.effective(), "codex");
        feed(&mut scanner, &mut parser, &mut term, &events, &mut state, Some("ssh root@10.9.185.84"), b"\x1b]0;\x07");
        assert_eq!(state.effective(), "ssh root@10.9.185.84");
        assert!(state.needs_os_job_refresh());

        // 5. Title stack push (from initial unset title) -> set -> pop emits ResetTitle -> default.
        let events2 = Events::default();
        let mut term2 = Term::new(Config::default(), &SizeHint { cols: 80, rows: 24 }, events2.clone());
        let mut parser2: Processor = Default::default();
        let mut scanner2 = Osc7770Scanner::default();
        let mut state2 = LocalTitleState::new("pwsh".into());
        feed(&mut scanner2, &mut parser2, &mut term2, &events2, &mut state2, None, b"\x1b[22;0t\x1b]0;codex\x07");
        assert_eq!(state2.effective(), "codex");
        feed(&mut scanner2, &mut parser2, &mut term2, &events2, &mut state2, None, b"\x1b[23;0t");
        assert_eq!(state2.effective(), "pwsh");
    }
}
