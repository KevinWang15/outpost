//! What the service's parts hand each other: which session a pane shows, the
//! launch a server grants for it, and what panes need from the server accounts.
use super::ServiceError;
use serde::{Deserialize, Serialize};
use std::{future::Future, pin::Pin};

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// The coding tools a session can run (`harnessIds` in shared/harnesses.ts).
pub const HARNESS_IDS: &[&str] = &["claude", "codex", "kimi", "deepseek", "antigravity", "pi", "omp", "nex"];

pub fn is_harness_id(value: &str) -> bool {
    HARNESS_IDS.contains(&value)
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
    pub login_id: String,
    pub token: String,
    pub title: String,
}

/// How many lines of history a terminal keeps (`Scrollback`): a number or "unlimited".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Scrollback {
    Lines(u32),
    #[serde(with = "unlimited")]
    Unlimited,
}

mod unlimited {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    pub fn serialize<S: Serializer>(s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str("unlimited")
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<(), D::Error> {
        match String::deserialize(d)?.as_str() {
            "unlimited" => Ok(()),
            other => Err(D::Error::custom(format!("not a scrollback: {other}"))),
        }
    }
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
}

/// What panes need from the server accounts.
pub trait PaneHost: Send + Sync + 'static {
    /// Whether a signed-in account still owns the session.
    fn owns_session(&self, session: &SessionRef) -> bool;
    /// A fresh launch for the session: a reconnect asks the server again.
    fn launch(&self, session: SessionRef) -> BoxFuture<Result<DesktopLaunch, ServiceError>>;
    fn scrollback(&self) -> Scrollback;
    /// The coding tool last seen for a session key, before its catalogue entry arrives.
    fn known_tool(&self, session_key: &str) -> Option<String>;
    fn remember_session(&self, entry: RecentEntry);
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
