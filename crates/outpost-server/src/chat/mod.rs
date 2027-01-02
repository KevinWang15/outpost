//! SQLite-backed Chat Hub, Streaming `ChannelFiles`, `ChatLink` pool, and `/api/chat` WebSocket server.

pub mod agent_tools;
pub mod files;
pub mod hub;
pub mod links;
pub mod socket;
pub mod store;
pub mod transcript;

pub use agent_tools::is_chat_agent_tool;
pub use hub::{ChatHub, ChatTokens};
pub use socket::ChatServer;
