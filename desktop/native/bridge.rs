use crate::service::ServiceHandle;
use anyhow::Result;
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
/// How the workspace reaches the session service: commands in, events out.
#[derive(Clone)]
pub struct Bridge {
    send: async_channel::Sender<Value>,
}
impl Bridge {
    /// Start the session service for this profile, in this process.
    pub fn start(local_server_starting: bool) -> Result<(Self, async_channel::Receiver<Value>, ServiceHandle)> {
        let (send, events, service) =
            crate::service::start_with_local_server(data_dir(), local_server_starting)?;
        Ok((Self { send }, events, service))
    }
    #[cfg(feature = "ui-tests")]
    pub fn recording() -> (Self, async_channel::Receiver<Value>) {
        let (send, commands) = async_channel::unbounded();
        (Self { send }, commands)
    }
    pub fn call(&self, value: Value) {
        let _ = self.send.try_send(value);
    }
}
