//! Phone interaction models. The terminal engine and drawing live in
//! outpost-terminal-view. Only the optional UI needs a window system.
#[cfg(feature = "client")]
pub mod account;
#[cfg(feature = "client")]
pub mod activity;
pub mod inspection;
#[cfg(feature = "client")]
pub mod live;
pub mod replay;
pub mod viewport;

pub use outpost_terminal_view::stream::Viewer;

#[cfg(feature = "ui")]
pub mod ui;
