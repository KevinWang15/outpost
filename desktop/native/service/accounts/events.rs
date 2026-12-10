//! Live account-wide agent activity SSE streams (`/api/desktop/events`) so Desktop can
//! surface "agent needs you" alerts even for sessions that are not currently open in a tab.
use super::{
    Accounts,
    auth::{text, valid_id},
    logins::SavedLogin,
};
use crate::service::types::SessionRef;
use futures_util::StreamExt;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

const MAX_SSE_BUFFER: usize = 128 * 1024;
const INITIAL_RETRY: Duration = Duration::from_secs(2);
const MAX_RETRY: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireActivityEvent {
    target_id: String,
    target_name: String,
    session_id: String,
    session_name: String,
    state: String,
    #[serde(default)]
    previous: Option<String>,
    #[serde(default)]
    detail: Option<String>,
}

impl WireActivityEvent {
    fn valid(&self) -> bool {
        valid_id(&self.target_id)
            && text(&self.target_name, 512)
            && valid_id(&self.session_id)
            && text(&self.session_name, 512)
            && !self.state.is_empty()
            && self.state.len() <= 32
    }
}

impl Accounts {
    /// Ensure one live `/api/desktop/events` stream runs per currently signed-in server,
    /// cancelling streams whose login was revoked or replaced.
    pub(super) fn sync_event_streams(&self) {
        let Ok(this) = self.this() else {
            return;
        };
        let logins = self.logins.list();
        let mut to_spawn: Vec<(SavedLogin, CancellationToken)> = Vec::new();
        {
            let mut state = self.state();
            if !state.background {
                return;
            }
            let connected: Vec<SavedLogin> = logins
                .into_iter()
                .filter(|login| {
                    state
                        .connections
                        .get(&login.origin)
                        .is_some_and(|conn| conn.is_connected(login))
                })
                .collect();
            state.event_streams.retain(|origin, (token, cancel)| {
                let keep = connected
                    .iter()
                    .any(|login| login.origin == *origin && login.token == *token);
                if !keep {
                    cancel.cancel();
                }
                keep
            });
            for login in connected {
                if !state.event_streams.contains_key(&login.origin) {
                    let cancel = self.lifetime.child_token();
                    state
                        .event_streams
                        .insert(login.origin.clone(), (login.token.clone(), cancel.clone()));
                    to_spawn.push((login, cancel));
                }
            }
        }
        for (login, cancel) in to_spawn {
            let accounts = this.clone();
            tokio::spawn(async move {
                accounts.watch_events(login, cancel).await;
            });
        }
    }

    async fn watch_events(self: Arc<Self>, login: SavedLogin, cancel: CancellationToken) {
        let url = format!("{}/api/desktop/events", login.origin);
        let mut backoff = INITIAL_RETRY;
        loop {
            if cancel.is_cancelled() || self.outbox.closing() || !self.valid(&login) {
                return;
            }
            let request = self
                .client
                .get(&url)
                .header(reqwest::header::ACCEPT, "text/event-stream")
                .header(reqwest::header::AUTHORIZATION, format!("Bearer {}", login.token))
                .send();
            let response = match cancel.run_until_cancelled(request).await {
                None => return,
                Some(Ok(resp)) => resp,
                Some(Err(_)) => {
                    if cancel.run_until_cancelled(tokio::time::sleep(backoff)).await.is_none() {
                        return;
                    }
                    backoff = (backoff * 2).min(MAX_RETRY);
                    continue;
                }
            };
            match response.status() {
                StatusCode::OK => {
                    backoff = INITIAL_RETRY;
                    self.consume_sse_stream(&login, response, &cancel).await;
                }
                // Older servers without `/api/desktop/events`, or expired sign-ins: stop quietly.
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED | StatusCode::UNAUTHORIZED => {
                    return;
                }
                _ => {}
            }
            if cancel.run_until_cancelled(tokio::time::sleep(backoff)).await.is_none() {
                return;
            }
            backoff = (backoff * 2).min(MAX_RETRY);
        }
    }

    async fn consume_sse_stream(
        &self,
        login: &SavedLogin,
        response: reqwest::Response,
        cancel: &CancellationToken,
    ) {
        let mut stream = response.bytes_stream();
        let mut buffer = String::new();
        let mut event_name = String::new();
        let mut data_lines: Vec<String> = Vec::new();
        while let Some(next) = cancel.run_until_cancelled(stream.next()).await {
            let Some(Ok(chunk)) = next else {
                break;
            };
            if !self.valid(login) {
                break;
            }
            buffer.push_str(&String::from_utf8_lossy(&chunk));
            if buffer.len() > MAX_SSE_BUFFER {
                buffer.clear();
                event_name.clear();
                data_lines.clear();
                continue;
            }
            while let Some(newline) = buffer.find('\n') {
                let mut line = buffer[..newline].to_owned();
                buffer.drain(..=newline);
                if line.ends_with('\r') {
                    line.pop();
                }
                if line.is_empty() {
                    if event_name == "activity" && !data_lines.is_empty() {
                        self.handle_sse_activity(login, &data_lines.join("\n"));
                    }
                    event_name.clear();
                    data_lines.clear();
                    continue;
                }
                if line.starts_with(':') {
                    continue;
                }
                if let Some(rest) = line.strip_prefix("event:") {
                    event_name = rest.trim().to_owned();
                } else if let Some(rest) = line.strip_prefix("data:") {
                    let value = rest.strip_prefix(' ').unwrap_or(rest);
                    data_lines.push(value.to_owned());
                }
            }
        }
    }

    fn handle_sse_activity(&self, login: &SavedLogin, raw: &str) {
        let Ok(payload) = serde_json::from_str::<WireActivityEvent>(raw) else {
            return;
        };
        if !payload.valid() {
            return;
        }
        let session = SessionRef {
            server: login.origin.clone(),
            account_id: login.account.id.clone(),
            target_id: payload.target_id,
            session_id: payload.session_id,
        };
        let key = session.key();
        if matches!(payload.state.as_str(), "working" | "waiting" | "finished" | "error") {
            let now_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as f64;
            self.record_session_activity(&key, now_ms);
        }
        self.outbox.emit(
            "sessionActivity",
            json!({
                "key": key,
                "server": session.server,
                "accountId": session.account_id,
                "targetId": session.target_id,
                "targetName": payload.target_name,
                "sessionId": session.session_id,
                "sessionName": payload.session_name,
                "state": payload.state,
                "previous": payload.previous,
                "detail": payload.detail,
            }),
        );
    }
}
