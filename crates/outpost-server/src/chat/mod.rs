//! SQLite-backed Chat Hub, Streaming `ChannelFiles`, `ChatLink` pool, and `/api/chat` WebSocket server.

pub mod files;
pub mod hub;
pub mod links;
pub mod socket;
pub mod store;
pub mod transcript;

pub use hub::{is_chat_agent_tool, ChatHub, ChatTokens};
pub use socket::ChatServer;
