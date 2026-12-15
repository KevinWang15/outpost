//! What the service's parts hand each other: which session a pane shows, the
//! launch a server grants for it, and what panes need from the server accounts.
use super::ServiceError;
pub use outpost_protocol::harness::HarnessId;
pub use outpost_protocol::terminal::Scrollback;
use serde::{Deserialize, Serialize};
use std::{future::Future, pin::Pin};

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

pub const HARNESS_COUNT: usize = HarnessId::ALL.len();

pub fn is_harness_id(value: &str) -> bool {
    HarnessId::from_str_id(value).is_some()
}

/// An Outpost session on a server account (`DesktopSessionReference`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRef {
    pub server: String,
    pub account_id: String,
    pub target_id: String,
    pub session_id: String,
}

impl SessionRef {
    /// Its stable routing key, independent of the login:
    /// `["server","account","target","session"]` as JSON.
    pub fn key(&self) -> String {
        serde_json::to_string(&[&self.server, &self.account_id, &self.target_id, &self.session_id])
            .expect("strings serialize")
    }
}

/// A server's grant to attach one session's terminal (`DesktopLaunch`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DesktopLaunch {
    #[serde(flatten)]
    pub session: SessionRef,
    /// Supplied only after checking the launch against the selected workspace.
    #[serde(skip)]
    pub(crate) gateway: Option<crate::workspace::GatewayRoute>,
    pub login_id: String,
    pub token: String,
    pub title: String,
    #[serde(default)]
    pub pending_prompts: u32,
}

/// A session a pane connected to, for Recent sessions.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentEntry {
    #[serde(flatten)]
    pub session: SessionRef,
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub machine: Option<String>,
    pub tool: String,
    pub last_connected_at: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_at: Option<f64>,
}

/// What panes need from the server accounts.
pub trait PaneHost: Send + Sync + 'static {
    /// Whether a signed-in account still owns the session.
    fn owns_session(&self, session: &SessionRef) -> bool;
    /// A fresh launch for the session: a reconnect asks the server again.
    fn launch(&self, session: SessionRef) -> BoxFuture<Result<DesktopLaunch, ServiceError>>;
    fn scrollback(&self) -> Scrollback;
    /// Can the viewer atomically replace a live screen and request older rows?
    fn windowed_history(&self) -> bool {
        false
    }
    /// The coding tool last seen for a session key, before its catalogue entry arrives.
    fn known_tool(&self, session_key: &str) -> Option<String>;
    fn remember_session(&self, entry: RecentEntry);
    fn note_activity(&self, session_key: &str, at_ms: f64);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_key_is_its_server_account_machine_and_session() {
        let session = SessionRef {
            server: "https://a".into(),
            account_id: "b".into(),
            target_id: "c".into(),
            session_id: "d".into(),
        };
        assert_eq!(session.key(), r#"["https://a","b","c","d"]"#);
        let launch: DesktopLaunch = serde_json::from_str(
            r#"{"server":"https://a","accountId":"b","targetId":"c","sessionId":"d","loginId":"l","token":"t","title":"x"}"#,
        )
        .unwrap();
        assert_eq!(launch.session, session);
        assert_eq!(serde_json::to_value(Scrollback::Unlimited).unwrap(), "unlimited");
        assert_eq!(serde_json::from_str::<Scrollback>("10000").unwrap(), Scrollback::Lines(10000));
    }
}
