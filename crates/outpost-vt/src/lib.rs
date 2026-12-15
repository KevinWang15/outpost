//! Shared VT emulator wrapper, OSC/Kitty scanners, inline images, and Checkpoint v1 capture/restore.

pub use alacritty_terminal;

pub mod checkpoint;
pub mod colors;
pub mod dropped_paths;
pub mod headless;
pub mod inline_image;
pub mod kitty_image;
pub mod osc7501;
pub mod osc7770;
#[cfg(feature = "pty")]
pub mod pty;
pub mod sequences;

pub use checkpoint::{capture_checkpoint, restore_checkpoint, CheckpointApplier, CheckpointError};
pub use headless::{scrollback_to_lines, HeadlessFeedOutput, HeadlessTerm, DEFAULT_HISTORY, MAX_HISTORY};
