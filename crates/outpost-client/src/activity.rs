//! Account-wide activity, independent of terminal attachment and windowing.
//! Dropping the watch future closes the connection, including during backoff.
use crate::{
    auth::{text, valid_id},
    types::SessionRef,
};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use outpost_protocol::activity::{ActivityState, BlockedKind, SessionActivity};
use reqwest::StatusCode;
use serde::Deserialize;
use std::{collections::HashMap, time::Duration};

const MAX_EVENT: usize = 128 * 1024;
const INITIAL_RETRY: Duration = Duration::from_secs(2);
const MAX_RETRY: Duration = Duration::from_secs(30);

/// The same information is available from a pane, a catalogue, or a transition.
/// A transition carries no continuous progress, so a snapshot can enrich it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub state: ActivityState,
    pub blocked_kind: Option<BlockedKind>,
    pub progress: Option<u8>,
}

impl From<&SessionActivity> for Status {
    fn from(a: &SessionActivity) -> Self {
        Self {
            state: a.state,
            blocked_kind: a.blocked_kind,
            progress: a.progress,
        }
    }
}

impl Status {
    pub fn label(self) -> String {
        self.state.status_label(self.blocked_kind, self.progress)
    }

    pub fn needs_attention(self) -> bool {
        self.state.needs_attention()
    }
}

#[derive(Deserialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub target_id: String,
    pub target_name: String,
    pub session_id: String,
    pub session_name: String,
    #[serde(flatten)]
    pub status: Status,
    pub previous: Option<ActivityState>,
    pub detail: Option<String>,
    pub occurrence_id: Option<String>,
    pub time: String,
}

impl Change {
    pub fn session(&self, origin: &str, account_id: &str) -> SessionRef {
        SessionRef {
            server: origin.to_owned(),
            account_id: account_id.to_owned(),
            target_id: self.target_id.clone(),
            session_id: self.session_id.clone(),
        }
    }

    fn valid(&self) -> bool {
        valid_id(&self.target_id)
            && valid_id(&self.session_id)
            && text(&self.target_name, 512)
            && text(&self.session_name, 512)
            && self
                .detail
                .as_ref()
                .is_none_or(|v| v.chars().count() <= 4096)
            && self.occurrence_id.as_deref().is_none_or(valid_id)
            && self.time.len() <= 64
            && (self.status.blocked_kind.is_none() || self.status.state == ActivityState::Waiting)
            && self.status.progress.is_none_or(|p| p <= 100)
    }
}

#[derive(Debug)]
pub enum Feed {
    /// Fetch a fresh catalogue on reconnect. Snapshots must never generate alerts.
    Connected,
    Disconnected,
    Change {
        change: Change,
        timestamp_ms: i64,
        alert: bool,
    },
}

// The log bus can finish two writes out of order. Keep a small high-water
// mark per session across reconnects, scoped to this login.
#[derive(Default)]
struct Transitions(HashMap<(String, String), DateTime<Utc>>);

impl Transitions {
    fn accept(&mut self, change: Change, now: DateTime<Utc>) -> Option<Feed> {
        if !change.valid() {
            return None;
        }
        let at = change.time.parse::<DateTime<Utc>>().ok()?;
        let key = (change.target_id.clone(), change.session_id.clone());
        if self.0.get(&key).is_some_and(|previous| *previous >= at) {
            return None;
        }
        if self.0.len() >= 10_000 {
            self.0
                .retain(|_, t| now.signed_duration_since(*t).num_seconds() < 300);
            if self.0.len() >= 10_000 {
                self.0.clear();
            }
        }
        self.0.insert(key, at);
        let age = now.signed_duration_since(at).num_seconds();
        let alert = change.status.needs_attention() && (-60..300).contains(&age);
        Some(Feed::Change {
            change,
            timestamp_ms: at.timestamp_millis(),
            alert,
        })
    }
}

/// Split complete SSE records as bytes. UTF-8 codepoints and even the CRLF
/// pair can straddle arbitrary network chunks. Bound the whole event.
#[derive(Default)]
struct Decoder {
    line: Vec<u8>,
    data: Vec<u8>,
    activity: bool,
}

impl Decoder {
    fn push(&mut self, byte: u8) -> Result<Option<Change>, ()> {
        if byte != b'\n' {
            if self.line.len() + self.data.len() >= MAX_EVENT {
                return Err(());
            }
            self.line.push(byte);
            return Ok(None);
        }
        let line = self.line.strip_suffix(b"\r").unwrap_or(&self.line);
        let mut result = None;
        if line.is_empty() {
            if self.activity {
                result = serde_json::from_slice(&self.data).ok();
            }
            self.data.clear();
            self.activity = false;
        } else if let Some(name) = line.strip_prefix(b"event:") {
            self.activity = name.trim_ascii() == b"activity";
        } else if let Some(value) = line.strip_prefix(b"data:") {
            self.data.extend_from_slice(value);
            self.data.push(b'\n');
        }
        self.line.clear();
        Ok(result)
    }
}

/// One authenticated subscription per active account. Clients must disable
/// redirects, as in api::client. A closed consumer stops the request.
pub async fn watch<F, Fut>(client: &reqwest::Client, workspace: &crate::workspace::Workspace, mut emit: F)
where
    F: FnMut(Feed) -> Fut,
    Fut: Future<Output = bool>,
{
    if workspace.unavailable().is_some() {
        return;
    }
    let Ok(headers) = workspace.headers() else { return };
    let Ok(url) = crate::api::endpoint(&workspace.origin, "/api/desktop/events") else { return };
    let mut backoff = INITIAL_RETRY;
    let mut transitions = Transitions::default();
    loop {
        let request = client
            .get(&url)
            .header(reqwest::header::ACCEPT, "text/event-stream")
            .header("x-outpost-request", "1")
            .headers(headers.clone())
            .send();
        if let Ok(Ok(response)) = crate::runtime::timeout(Duration::from_secs(30), request).await {
            match response.status() {
                StatusCode::OK => {
                    if !emit(Feed::Connected).await {
                        return;
                    }
                    let mut stream = Box::pin(response.bytes_stream());
                    let mut decoder = Decoder::default();
                    // The server sends a heartbeat every 25 seconds.
                    'read: while let Ok(Some(Ok(data))) =
                        crate::runtime::timeout(Duration::from_secs(60), stream.next()).await
                    {
                        backoff = INITIAL_RETRY;
                        for &byte in &data {
                            let Ok(change) = decoder.push(byte) else {
                                break 'read;
                            };
                            if let Some(event) =
                                change.and_then(|c| transitions.accept(c, Utc::now()))
                                && !emit(event).await
                            {
                                return;
                            }
                        }
                    }
                }
                StatusCode::UNAUTHORIZED
                | StatusCode::FORBIDDEN
                | StatusCode::NOT_FOUND
                | StatusCode::METHOD_NOT_ALLOWED => return,
                _ => {}
            }
        }
        if !emit(Feed::Disconnected).await {
            return;
        }
        crate::runtime::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_RETRY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn change(state: &str) -> Change {
        serde_json::from_value(serde_json::json!({
            "targetId":"box","targetName":"主机","sessionId":"demo","sessionName":"改进中文输入",
            "state":state,"time":"2026-12-13T01:02:03.123456Z"
        }))
        .unwrap()
    }

    #[test]
    fn handles_utf8_across_chunks_multiline_comments_and_invalid_records() {
        let mut decoder = Decoder::default();
        let raw = ": heartbeat\n\nevent: activity\ndata: bad\n\nevent: activity\r\ndata: {\"targetId\":\"box\",\"targetName\":\"主机\",\r\ndata: \"sessionId\":\"a\",\"sessionName\":\"🍏\",\"time\":\"2026-12-13T01:02:03Z\",\"state\":\"waiting\",\"blockedKind\":\"permission\"}\r\n\r\n";
        let items: Vec<_> = raw
            .bytes()
            .filter_map(|b| decoder.push(b).unwrap())
            .collect();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].session_name, "🍏");
        assert_eq!(items[0].status.label(), "Needs approval");
        assert!((0..=MAX_EVENT).any(|_| decoder.push(b'x').is_err()));
    }

    #[test]
    fn only_fresh_in_order_attention_events_notify() {
        let now = change("working").time.parse::<DateTime<Utc>>().unwrap();
        let mut seen = Transitions::default();
        assert!(matches!(
            seen.accept(change("waiting"), now),
            Some(Feed::Change { alert: true, .. })
        ));
        assert!(seen.accept(change("waiting"), now).is_none());
        let mut old = change("error");
        old.time = "2026-12-13T01:02:03Z".into();
        assert!(seen.accept(old, now).is_none());
        for state in ["working", "idle", "unknown", "finished", "waiting", "error"] {
            let mut seen = Transitions::default();
            let Some(Feed::Change { alert, .. }) = seen.accept(change(state), now) else {
                panic!()
            };
            assert_eq!(alert, matches!(state, "waiting" | "finished" | "error"));
            let mut seen = Transitions::default();
            assert!(matches!(
                seen.accept(change(state), now + Duration::from_secs(300)),
                Some(Feed::Change { alert: false, .. })
            ));
        }
    }
}
