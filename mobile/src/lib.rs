//! Phone interaction models. The terminal engine and drawing live in
//! outpost-terminal-view. Only the optional UI needs a window system.
#[cfg(feature = "client")]
pub mod account;
#[cfg(feature = "client")]
pub mod activity;
pub mod inspection;
#[cfg(feature = "client")]
pub mod live;
#[cfg(feature = "client")]
pub mod notifications;
pub mod replay;
#[cfg(any(feature = "ui-tests", all(feature = "client", target_family = "wasm")))]
mod sample;
pub mod viewport;
#[cfg(all(feature = "client", target_family = "wasm"))]
mod web;

pub use outpost_terminal_view::stream::Viewer;

#[cfg(feature = "ui")]
pub mod ui;
