//! One attached session per phone. No GPUI types or platform APIs. The ordered
//! channel and its pane registry have the same lifetime, so an abandoned
//! connection cannot write into the next session.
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
use tokio::runtime::Handle;

pub const UNCONFIRMED: &str = "Delivery unconfirmed. Check the terminal before resending.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Connecting,
    Online,
    Reconnecting,
    Closed,
    Stopped,
    UpdateRequired,
}

impl Status {
    fn from_connection(state: &Value) -> Self {
        match state["kind"].as_str() {
            Some("connected") => Self::Online,
            Some("reconnecting") => Self::Reconnecting,
            Some("closed") if state["reason"] == "ended" => Self::Stopped,
            Some("closed") if state["reason"] == "outdated" => Self::UpdateRequired,
            Some("closed") => Self::Closed,
            _ => Self::Connecting,
        }
    }
}

#[derive(Default)]
pub struct Screen {
    pub viewer: Viewer,
    restoring: Option<Viewer>,
    history: Option<u32>,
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
        if matches!(part, Checkpoint::Begin { .. }) {
            self.restoring = Some(Viewer::default());
        }
        let staging = self.restoring.as_mut().ok_or("Missing checkpoint header")?;
        if staging
            .checkpoint_with_history(part, self.history.map(|lines| lines as usize))
            .map_err(|e| e.to_string())?
        {
            self.viewer = self.restoring.take().expect("completed checkpoint");
            self.ready = true;
        }
        Ok(())
    }
}

pub enum Transfer {
    Upload(String),
    Save(SessionFile, String),
    Paste(&'static str, Vec<u8>),
}

pub struct Live {
    panes: Arc<Panes>,
    outbox: Outbox,
    runtime: Handle,
    pane: Option<u64>,
    active_size: Option<(u16, u16)>,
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
        let launch = account.launch(session).await?;
        let (tx, rx) = async_channel::unbounded();
        let outbox = Outbox::new(tx);
        let panes = Panes::new(outbox.clone(), account);
        panes.attach(launch, start, None, None).await?;
        Ok((
            Self {
                panes,
                outbox,
                runtime: Handle::current(),
                pane: None,
                active_size: None,
                status: Status::Connecting,
                message: None,
                submitting: false,
                activity: None,
            },
            rx,
        ))
    }

    pub fn reconnect(&mut self, start: StartPolicy) {
        let Some(pane) = self.pane else { return };
        if self.submitting
            || (start == StartPolicy::StartIfStopped && self.status != Status::Stopped)
        {
            return;
        }
        self.message = None;
        self.status = Status::Connecting;
        self.panes.reconnect(pane, start);
    }

    fn command(&self, mut command: Value) {
        let Some(pane) = self.pane else { return };
        command["pane"] = json!(pane);
        let op = command["op"].clone();
        let work = self.panes.handle(command);
        let events = self.outbox.clone();
        self.runtime.spawn(async move {
            if let Err(error) = work.await {
                events.emit("commandFailed", json!({"op": op, "message":error.message}));
            }
        });
    }

    /// Advertise our own measured size before taking focus. The shared grid
    /// may currently belong to a desktop, so never derive this from its echo.
    pub fn layout(&mut self, columns: f32, rows: f32) {
        let Some(pane) = self.pane else { return };
        let Some((cols, rows)) = outpost_terminal_view::grid_size(columns, rows) else {
            return;
        };
        if self.active_size == Some((cols, rows)) {
            return;
        }
        self.runtime
            .spawn(self.panes.handle_resize(pane, cols, rows));
        if self.active_size.replace((cols, rows)).is_none() {
            self.command(json!({"op":"focus", "active":true}));
        }
    }

    pub fn blur(&mut self) {
        if self.active_size.take().is_some() {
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
    pub fn draft(&self, active: bool) {
        self.command(json!({"op":"draft","active":active}));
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
                    self.status = Status::Closed;
                    self.message = Some(message);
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
                            if self.submitting {
                                self.submitting = false;
                                self.message = Some(UNCONFIRMED.into());
                            }
                        }
                        if self.status == Status::Closed && self.message.is_none() {
                            self.message = v["state"]["message"].as_str().map(str::to_owned);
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
    fn protocol_rejection_requires_a_server_update_instead_of_a_reload() {
        let rejected = json!({"kind":"closed", "reason":"outdated",
            "message":"Outpost was updated. Reload this terminal to reconnect."});
        assert_eq!(Status::from_connection(&rejected), Status::UpdateRequired);
        for reason in ["expired", "unavailable", "error", "ended"] {
            let state = json!({"kind": "closed", "reason": reason});
            assert_ne!(Status::from_connection(&state), Status::UpdateRequired);
        }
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
