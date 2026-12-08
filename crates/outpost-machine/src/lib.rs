//! Outpost machine service (`outpost-terminal` / `outpost`) — single-binary Rust runtime.

pub mod activity;
pub mod boot_start;
pub mod clipboard;
pub mod db;
pub mod delivery;
pub mod drivers;
pub mod error;
pub mod files;
pub mod harnesses;
pub mod inline_images;
pub mod installation;
pub mod ipc;
pub mod launch;
pub mod node;
pub mod outbound;
pub mod processes;
pub mod providers;
pub mod proxies;
pub mod proxy_tunnel;
pub mod search;
pub mod session_view;
pub mod sessions;
pub mod ssh_bridge;
pub mod state;
pub mod terminal;
pub mod wsl_keepalive;
