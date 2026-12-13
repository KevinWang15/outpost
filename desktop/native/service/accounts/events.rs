//! Maintain one shared activity subscription for each connected Desktop login.
use super::{Accounts, logins::SavedLogin};
use outpost_client::activity::{self, Feed};
use serde_json::json;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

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
        let feed = activity::watch(&self.client, &login.origin, &login.token, |event| {
            if self.outbox.closing() || !self.valid(&login) {
                return std::future::ready(false);
            }
            if let Feed::Change {
                change,
                timestamp_ms,
                alert,
            } = event
            {
                let key = change.session(&login.origin, &login.account.id).key();
                use outpost_protocol::activity::ActivityState;
                if change.status.needs_attention() || change.status.state == ActivityState::Working
                {
                    self.record_session_activity(&key, timestamp_ms as f64);
                }
                self.outbox.emit(
                    "sessionActivity",
                    json!({
                        "key": key, "server": login.origin, "accountId": login.account.id,
                        "targetId": change.target_id, "targetName": change.target_name,
                        "sessionId": change.session_id, "sessionName": change.session_name,
                        "state": change.status.state, "previous": change.previous,
                        "label": change.status.label(), "alert": alert,
                        "occurrenceId": change.occurrence_id, "detail": change.detail,
                    }),
                );
            }
            std::future::ready(true)
        });
        cancel.run_until_cancelled(feed).await;
    }
}
