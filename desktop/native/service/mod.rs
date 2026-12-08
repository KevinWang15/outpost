//! Outpost Desktop's session service, in the app's own process. It signs in to
//! Outpost servers, keeps their trust, logins, recent sessions and preferences,
//! validates session/proxy/provider forms locally via `outpost-protocol`, and
//! connects Outpost session panes to their terminals.
//!
//! Hot-path and binary traffic (terminal input/output, checkpoints, barriers,
//! resizes, pasted images, inline images, and file previews) flows over typed
//! Rust [`ServiceCommand`] / [`ServiceEvent`] enums carrying zero-copy
//! [`bytes::Bytes`] — zero JSON or base64 overhead on the internal bridge.
pub mod accounts;
pub mod error;
pub mod panes;
pub mod store;
pub mod types;

use bytes::Bytes;
pub use error::ServiceError;
use outpost_protocol::{files::PreviewKind, terminal::Checkpoint};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};
use tokio_util::task::TaskTracker;

/// Typed commands from the GPUI Workspace to the background session service.
#[derive(Clone, Debug)]
pub enum ServiceCommand {
    /// Raw terminal input bytes (typed keys or pasted text) — zero JSON/base64.
    Input { pane: u64, data: Bytes },
    /// Acknowledge a rendering barrier sequence number.
    Ack { pane: u64, seq: u64 },
    /// Resize a remote terminal pane.
    Resize { pane: u64, cols: u16, rows: u16 },
    /// Paste a clipboard image (raw image bytes) — zero JSON/base64.
    Image {
        pane: u64,
        data: Bytes,
        mime: String,
        mode: Option<String>,
    },
    /// Low-frequency control/account/form commands (`{op, ...}`).
    Json(Value),
}

impl From<Value> for ServiceCommand {
    fn from(value: Value) -> Self {
        Self::Json(value)
    }
}

/// Typed events from the background session service to the GPUI Workspace.
#[derive(Clone, Debug)]
pub enum ServiceEvent {
    /// Live PTY output bytes — zero JSON/base64.
    Output { pane: u64, data: Bytes },
    /// Checkpoint v1 restore part applied natively via `outpost-vt`.
    Checkpoint { pane: u64, part: Checkpoint },
    /// Terminal geometry update.
    Geometry { pane: u64, cols: u16, rows: u16 },
    /// Clear screen request from server.
    Clear { pane: u64 },
    /// Rendering barrier awaiting `ServiceCommand::Ack`.
    Barrier { pane: u64, seq: u64 },
    /// Inline terminal image payload — zero base64.
    InlineImage {
        pane: u64,
        id: String,
        mime: String,
        data: Bytes,
    },
    /// Session file preview payload — zero base64.
    Preview {
        pane: u64,
        id: String,
        kind: PreviewKind,
        mime: String,
        data: Bytes,
    },
    /// Low-frequency control/account/form/status events (`{event, ...}`).
    Json(Value),
}

impl ServiceEvent {
    /// The remote pane ID this event belongs to, if any.
    pub fn pane_id(&self) -> Option<u64> {
        match self {
            Self::Output { pane, .. }
            | Self::Checkpoint { pane, .. }
            | Self::Geometry { pane, .. }
            | Self::Clear { pane }
            | Self::Barrier { pane, .. }
            | Self::InlineImage { pane, .. }
            | Self::Preview { pane, .. } => Some(*pane),
            Self::Json(v) => v["pane"].as_u64(),
        }
    }

    pub fn as_json(&self) -> Option<&Value> {
        match self {
            Self::Json(v) => Some(v),
            _ => None,
        }
    }
}

impl From<Value> for ServiceEvent {
    fn from(value: Value) -> Self {
        Self::Json(value)
    }
}

/// Where the service's events go, and what every part of it shares: unique ids
/// for panes and prompts, and whether the app is quitting.
#[derive(Clone)]
pub struct Outbox {
    events: async_channel::Sender<ServiceEvent>,
    closing: Arc<AtomicBool>,
    ids: Arc<AtomicU64>,
}

impl Outbox {
    pub fn new(events: async_channel::Sender<ServiceEvent>) -> Self {
        Self {
            events,
            closing: Arc::new(AtomicBool::new(false)),
            ids: Arc::new(AtomicU64::new(0)),
        }
    }
    /// Send a typed [`ServiceEvent`] to the app. Nothing is sent once it is quitting.
    pub fn send(&self, event: ServiceEvent) {
        if self.closing() {
            return;
        }
        let _ = self.events.try_send(event);
    }
    /// Send `{event, ...payload}` to the app. Nothing is sent once it is quitting.
    pub fn emit(&self, event: &str, payload: Value) {
        if self.closing() {
            return;
        }
        let mut message = match payload {
            Value::Object(map) => Value::Object(map),
            _ => json!({}),
        };
        message["event"] = json!(event);
        let _ = self.events.try_send(ServiceEvent::Json(message));
    }
    pub fn closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }
    /// A new id, unique for the run: panes and trust prompts share the sequence.
    pub fn next_id(&self) -> u64 {
        self.ids.fetch_add(1, Ordering::SeqCst) + 1
    }
}

/// JSON commands a pane handles itself, in the order they arrive.
const PANE_OPS: &[&str] = &[
    "ack", "input", "resize", "focus", "observe", "resume", "reconnect", "close", "draft", "submit",
    "clear", "deliver", "image", "files", "preview", "inlineImage", "saveFile", "deleteFile",
    "deleteFiles", "upload", "cancelUpload",
];

/// The window title of a failed action the person started. Failures without one
/// go to the status bar.
fn action_title(op: &str, command: &Value) -> Option<&'static str> {
    Some(match op {
        "link" => "Could not open the link",
        "login" => "Could not sign in",
        "logout" => "Could not sign out",
        "forget" => "Could not clear recent sessions",
        "choose" | "openSession" => "Could not open the session",
        "prefs" => "Could not save settings",
        "targets" => "Could not load machines",
        "options" => "Could not check the machine",
        "create" if command["form"]["fork"].is_object() => "Could not fork the session",
        "create" => "Could not create the session",
        "editSession" => "Could not load the session settings",
        "saveSession" => "Could not save the session",
        "restartSession" => "Could not restart the session",
        "stopSession" => "Could not stop the coding tool",
        "sessionSource" => "Could not show the settings source",
        "readSessionSource" => "Could not read the settings",
        "proxies" => "Could not load the proxies",
        "saveProxy" if command.get("id").is_some_and(|id| !id.is_null()) => "Could not save the proxy",
        "saveProxy" => "Could not add the proxy",
        "removeProxy" => "Could not remove the proxy",
        "testProxy" => "Could not reach the network through the proxy",
        "providers" => "Could not load the providers",
        "saveProvider" if command.get("id").is_some_and(|id| !id.is_null()) => "Could not save the provider",
        "saveProvider" => "Could not add the provider",
        "removeProvider" => "Could not remove the provider",
        "submit" | "deliver" => "Could not send the message",
        "image" => "Could not paste the image",
        "files" => "Could not list the session files",
        "saveFile" => "Could not save the file",
        "upload" if command["files"].as_array().is_some_and(|f| f.len() > 1) => "Could not upload the files",
        "upload" => "Could not upload the file",
        "deleteFile" => "Could not delete the file",
        "deleteFiles" => "Could not remove the session files",
        "reconnect" => "Could not reconnect",
        _ => return None,
    })
}

/// What an error event says about the command that failed: its window, pane or
/// reopen slot, its op and the title of the window that shows it.
fn context_of(command: &Value, op: &str) -> Value {
    let mut context = json!({ "op": op });
    for key in ["window", "pane"] {
        if let Some(value) = command.get(key).filter(|v| !v.is_null()) {
            context[key] = value.clone();
        }
    }
    if op == "reopen" {
        context["slot"] = command["slot"].clone();
    }
    if let Some(title) = action_title(op, command) {
        context["title"] = json!(title);
    }
    context
}

struct Service {
    outbox: Outbox,
    accounts: Arc<accounts::Accounts>,
    panes: Arc<panes::Panes>,
    tasks: TaskTracker,
}

impl Service {
    fn dispatch(&self, command: ServiceCommand) {
        let (context, work) = match command {
            ServiceCommand::Input { pane, data } => {
                (json!({ "op": "input", "pane": pane }), self.panes.handle_input(pane, data))
            }
            ServiceCommand::Ack { pane, seq } => {
                (json!({ "op": "ack", "pane": pane }), self.panes.handle_ack(pane, seq))
            }
            ServiceCommand::Resize { pane, cols, rows } => (
                json!({ "op": "resize", "pane": pane }),
                self.panes.handle_resize(pane, cols, rows),
            ),
            ServiceCommand::Image { pane, data, mime, mode } => (
                json!({ "op": "image", "pane": pane, "title": "Could not paste the image" }),
                self.panes.handle_image(pane, data, mime, mode),
            ),
            ServiceCommand::Json(command) => {
                let Some(op) = command["op"].as_str().map(str::to_owned) else {
                    self.outbox.emit("error", json!({ "message": "Unknown command." }));
                    return;
                };
                let context = context_of(&command, &op);
                let work = if PANE_OPS.contains(&op.as_str()) {
                    if op == "close"
                        && let Some(pane) = command["pane"].as_u64()
                    {
                        self.accounts.forget_pane(pane);
                    }
                    self.panes.handle(command)
                } else {
                    Box::pin(self.accounts.clone().handle(command))
                };
                (context, work)
            }
        };
        let outbox = self.outbox.clone();
        self.tasks.spawn(async move {
            if let Err(error) = work.await {
                report(&outbox, context, error);
            }
        });
    }
}

fn report(outbox: &Outbox, mut context: Value, error: ServiceError) {
    if outbox.closing() {
        eprintln!("{error}");
        return;
    }
    context["message"] = json!(error.message);
    if let Some(field) = error.field {
        context["field"] = json!(field);
    }
    if let Some(code) = error.code {
        context["code"] = json!(code);
    }
    outbox.emit("error", context);
}

/// The running service: dropping its commands ends it, after its disk writes.
pub struct ServiceHandle {
    commands: async_channel::Sender<ServiceCommand>,
    thread: Option<thread::JoinHandle<()>>,
}

impl ServiceHandle {
    /// Stop taking commands, finish what they started on disk, and end.
    pub fn shutdown(&mut self) -> anyhow::Result<()> {
        self.commands.close();
        if let Some(thread) = self.thread.take() {
            thread
                .join()
                .map_err(|_| anyhow::anyhow!("The Outpost session service stopped unexpectedly."))?;
        }
        Ok(())
    }
}

/// Start the service for the profile in `dir`, optionally marking the bundled
/// local server as starting before the first snapshot and refresh run.
pub fn start_with_local_server(
    dir: PathBuf,
    local_server_starting: bool,
) -> anyhow::Result<(
    async_channel::Sender<ServiceCommand>,
    async_channel::Receiver<ServiceEvent>,
    ServiceHandle,
)> {
    // HTTPS and WSS share one crypto provider; the dependencies enable more than one.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (commands, requests) = async_channel::unbounded::<ServiceCommand>();
    let (events, received) = async_channel::unbounded::<ServiceEvent>();
    let outbox = Outbox::new(events);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("outpost-service")
        .enable_all()
        .build()?;
    let thread = thread::Builder::new()
        .name("outpost-service".into())
        .spawn(move || {
            runtime.block_on(run(dir, outbox, requests, local_server_starting));
            // Disk writes have finished; anything else still running ends with the runtime.
            runtime.shutdown_timeout(Duration::from_secs(1));
        })?;
    let handle = ServiceHandle { commands: commands.clone(), thread: Some(thread) };
    Ok((commands, received, handle))
}

async fn run(
    dir: PathBuf,
    outbox: Outbox,
    requests: async_channel::Receiver<ServiceCommand>,
    local_server_starting: bool,
) {
    let accounts = match accounts::Accounts::start_with_local_server(
        outbox.clone(),
        dir,
        local_server_starting,
    )
    .await
    {
        Ok(accounts) => accounts,
        Err(error) => {
            report(&outbox, json!({}), error);
            return;
        }
    };
    let panes = panes::Panes::new(outbox.clone(), accounts.clone());
    accounts.attach_panes(panes.clone());
    let service = Service { outbox: outbox.clone(), accounts, panes, tasks: TaskTracker::new() };
    service.accounts.clone().begin();
    let discovery = service.accounts.clone();
    tokio::spawn(async move { discovery.watch_local_server(accounts::LOCAL_SERVER_ORIGIN).await });
    while let Ok(command) = requests.recv().await {
        service.dispatch(command);
    }
    // Quitting: stop prompts, lookups and panes, then let every command already
    // dispatched finish its local writes, such as a login being saved.
    outbox.closing.store(true, Ordering::SeqCst);
    service.accounts.shutdown().await;
    service.panes.close_all();
    service.tasks.close();
    let _ = tokio::time::timeout(Duration::from_secs(10), service.tasks.wait()).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_name_their_command_and_the_window_title() {
        let upload = json!({"op":"upload","pane":3,"files":["a","b"]});
        assert_eq!(
            context_of(&upload, "upload"),
            json!({"op":"upload","pane":3,"title":"Could not upload the files"})
        );
        let reopen = json!({"op":"reopen","window":1,"slot":4,"session":"x"});
        assert_eq!(context_of(&reopen, "reopen"), json!({"op":"reopen","window":1,"slot":4}));
        let fork = json!({"op":"create","window":1,"form":{"fork":{"pane":2,"branch":""}}});
        assert_eq!(context_of(&fork, "create")["title"], "Could not fork the session");
    }
}
