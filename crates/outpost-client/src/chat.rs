//! One account-scoped Chat connection. Commands are never replayed on reconnect.
use crate::{
    ServiceError,
    error::Result,
    runtime::{self, AbortHandle},
    wire::{Message, WireEvent, run_wire},
    workspace::Workspace,
};
use outpost_protocol::chat::{
    CHAT_PROTOCOL_VERSION, ChatClientMessage, ChatServerMessage, JOURNAL_MAX_BYTES,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::mpsc;

pub struct Chat {
    outgoing: mpsc::UnboundedSender<Message>,
    buffered: Arc<AtomicUsize>,
    pub events: async_channel::Receiver<Result<ChatServerMessage>>,
    task: AbortHandle,
}
impl Drop for Chat {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Chat {
    /// Call on the client's executor. Credentials stay in the upgrade headers.
    pub fn connect(workspace: &Workspace) -> Result<Self> {
        let mut url = url::Url::parse(&workspace.origin)
            .map_err(|_| ServiceError::new("Invalid server address."))?;
        url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" })
            .map_err(|_| ServiceError::new("Invalid server address."))?;
        url.set_path("/api/chat");
        url.set_query(Some(&format!("protocol={CHAT_PROTOCOL_VERSION}")));
        let (outgoing, frames) = mpsc::unbounded_channel();
        let (tx, events) = async_channel::bounded(256);
        let buffered = Arc::new(AtomicUsize::new(0));
        let task = runtime::spawn_abortable(run_wire(
            url.into(),
            workspace.origin.clone(),
            Some(workspace.headers()?),
            2 * JOURNAL_MAX_BYTES,
            move |event| {
                let result = match event {
                    WireEvent::Opened => return,
                    WireEvent::Text(text) => serde_json::from_str(&text).map_err(|_| {
                        ServiceError::new("Invalid chat event. Check the server version.")
                    }),
                    #[cfg(not(target_family = "wasm"))]
                    WireEvent::Rejected(_, reason) => Err(ServiceError::new(reason)),
                    _ => Err(ServiceError::new("Chat disconnected.")),
                };
                // A partial transcript cannot be trusted, resync on a new connection.
                if tx.try_send(result).is_err() {
                    tx.close();
                }
            },
            frames,
            buffered.clone(),
        ));
        Ok(Self {
            outgoing,
            buffered,
            events,
            task,
        })
    }
    pub fn send(&self, message: ChatClientMessage) -> Result<()> {
        let text = serde_json::to_string(&message)
            .map_err(|_| ServiceError::new("Invalid chat request."))?;
        let n = text.len();
        if self.buffered.load(Ordering::Relaxed) + n > 1024 * 1024 {
            return Err(ServiceError::new("Chat is busy. Try again."));
        }
        self.buffered.fetch_add(n, Ordering::SeqCst);
        if self.outgoing.send(Message::text(text)).is_err() {
            self.buffered.fetch_sub(n, Ordering::SeqCst);
            return Err(ServiceError::new("Chat disconnected."));
        }
        Ok(())
    }
}

/// The Chat protocol uses 32 hex digits for client request and idempotency keys.
pub fn key() -> String {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).expect("system randomness");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
