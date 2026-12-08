//! Native Activity Log orchestration: `ActivityBus` (SQLite + FTS5 + SSE),
//! `MachineEventLog` (monotonic integer `seq` cursors), and SSRF-pinned `Webhooks`.

pub mod machines;
pub mod webhooks;

pub use machines::MachineEventLog;
pub use webhooks::{is_internal_ip, Webhooks};
