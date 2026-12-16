//! One WebSocket attempt. The calling protocol owns retries and acknowledgements.
#[cfg(target_family = "wasm")]
use crate::ServiceError;
use bytes::Bytes;
#[cfg(not(target_family = "wasm"))]
use outpost_protocol::terminal::CloseReason;
#[cfg(target_family = "wasm")]
use outpost_protocol::terminal::MAX_INPUT_QUEUE_BYTES as MAX_INPUT_QUEUE;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
#[cfg(not(target_family = "wasm"))]
use std::time::Duration;
use tokio::sync::mpsc;

#[cfg(not(target_family = "wasm"))]
mod native;
#[cfg(not(target_family = "wasm"))]
pub(crate) use native::{Message, run_wire};
#[cfg(target_family = "wasm")]
mod browser;
#[cfg(target_family = "wasm")]
pub(crate) use browser::{Message, run_wire};

/// What a WebSocket attempt reports to the client.
#[derive(Debug)]
pub enum WireEvent {
    Opened,
    Text(String),
    Binary(Bytes),
    #[cfg(not(target_family = "wasm"))]
    Rejected(CloseReason, &'static str),
    /// The close code (1006 when the connection failed) and reason.
    Closed(u16, String),
}
