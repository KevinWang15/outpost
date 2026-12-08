use crate::service::{ServiceCommand, ServiceEvent, ServiceHandle};
use anyhow::Result;
use bytes::Bytes;
use serde_json::Value;
use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("OUTPOST_DESKTOP_DATA_DIR") {
        return p.into();
    }
    directories::BaseDirs::new()
        .expect("user data directory")
        .config_dir()
        .join("Outpost")
}

#[cfg(feature = "ui-tests")]
pub struct RecordedCommands {
    rx: async_channel::Receiver<ServiceCommand>,
}

#[cfg(feature = "ui-tests")]
impl RecordedCommands {
    /// Receive the next recorded command as a JSON view for UI test assertions.
    /// Typed binary commands are projected onto their legacy op shape strictly inside `ui-tests`.
    pub fn try_recv(&self) -> std::result::Result<Value, async_channel::TryRecvError> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        use serde_json::json;
        self.rx.try_recv().map(|cmd| match cmd {
            ServiceCommand::Input { pane, data } => json!({
                "op": "input",
                "pane": pane,
                "data": STANDARD.encode(&data),
            }),
            ServiceCommand::Ack { pane, seq } => json!({
                "op": "ack",
                "pane": pane,
                "seq": seq,
            }),
            ServiceCommand::Resize { pane, cols, rows } => json!({
                "op": "resize",
                "pane": pane,
                "cols": cols,
                "rows": rows,
            }),
            ServiceCommand::Image { pane, data, mime, mode } => json!({
                "op": "image",
                "pane": pane,
                "mime": mime,
                "data": STANDARD.encode(&data),
                "mode": mode,
            }),
            ServiceCommand::Json(value) => value,
        })
    }
}

/// How the workspace reaches the session service: typed commands in, typed events out.
#[derive(Clone)]
pub struct Bridge {
    send: async_channel::Sender<ServiceCommand>,
}

impl Bridge {
    /// Start the session service for this profile, in this process.
    pub fn start(
        local_server_starting: bool,
    ) -> Result<(Self, async_channel::Receiver<ServiceEvent>, ServiceHandle)> {
        let (send, events, service) =
            crate::service::start_with_local_server(data_dir(), local_server_starting)?;
        Ok((Self { send }, events, service))
    }

    #[cfg(feature = "ui-tests")]
    pub fn recording() -> (Self, RecordedCommands) {
        let (send, rx) = async_channel::unbounded();
        (Self { send }, RecordedCommands { rx })
    }

    pub fn send(&self, command: ServiceCommand) {
        let _ = self.send.try_send(command);
    }

    pub fn call(&self, value: Value) {
        self.send(ServiceCommand::Json(value));
    }

    pub fn input(&self, pane: u64, data: impl Into<Bytes>) {
        self.send(ServiceCommand::Input {
            pane,
            data: data.into(),
        });
    }

    pub fn ack(&self, pane: u64, seq: u64) {
        self.send(ServiceCommand::Ack { pane, seq });
    }

    pub fn resize(&self, pane: u64, cols: u16, rows: u16) {
        self.send(ServiceCommand::Resize { pane, cols, rows });
    }

    pub fn image(&self, pane: u64, data: impl Into<Bytes>, mime: String, mode: Option<String>) {
        self.send(ServiceCommand::Image {
            pane,
            data: data.into(),
            mime,
            mode,
        });
    }
}
