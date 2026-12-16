//! Shared Outpost client. No windows, credentials on disk, local shells or server lifecycle.
pub mod activity;
pub mod api;
pub mod auth;
pub mod catalogue;
pub mod chat;
pub mod creation;
pub mod error;
pub mod health;
pub mod panes;
pub mod runtime;
#[cfg(target_family = "wasm")]
pub mod browser;
pub mod profiles;
pub mod session;
pub mod types;
mod wire;
pub mod workspace;

use bytes::Bytes;
pub use error::ServiceError;
use outpost_protocol::{files::PreviewKind, terminal::Checkpoint};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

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
    pub fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
    }
    pub fn closing(&self) -> bool {
        self.closing.load(Ordering::SeqCst)
    }
    /// A new id, unique for the run: panes and trust prompts share the sequence.
    pub fn next_id(&self) -> u64 {
        self.ids.fetch_add(1, Ordering::SeqCst) + 1
    }
}
