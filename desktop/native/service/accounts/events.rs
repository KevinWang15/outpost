//! Maintain one activity subscription for each connected workspace.
use outpost_client::workspace::Workspace;
use super::Accounts;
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
        let mut to_spawn: Vec<(Workspace, CancellationToken)> = Vec::new();
        {
            let mut state = self.state();
            if !state.background {
                return;
            }
            let connected: Vec<Workspace> = logins
                .into_iter()
                .filter(|login| login.unavailable().is_none())
                .filter(|login| {
                    state
                        .connections
                        .get(&login.key)
                        .is_some_and(|conn| conn.is_connected(login))
                })
                .collect();
            state.event_streams.retain(|origin, (subscription, cancel)| {
                let keep = connected
                    .iter()
                    .any(|login| login.key == *origin && login.same_route(subscription));
                if !keep {
                    cancel.cancel();
                }
                keep
            });
            for login in connected {
                if !state.event_streams.contains_key(&login.key) {
                    let cancel = self.lifetime.child_token();
                    state
                        .event_streams
                        .insert(login.key.clone(), (login.clone(), cancel.clone()));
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

    async fn watch_events(self: Arc<Self>, login: Workspace, cancel: CancellationToken) {
        let mut disconnected = false;
        let feed = activity::watch(&self.client, &login, |event| {
            if self.outbox.closing() || !self.valid(&login) {
                return std::future::ready(false);
            }
            match event {
                Feed::Connected => {
                    if std::mem::take(&mut disconnected) {
                        let accounts = self.clone();
                        tokio::spawn(async move { accounts.refresh().await });
                    }
                }
                Feed::Disconnected => {
                    disconnected = true;
                }
                Feed::Change {
                    change,
                    timestamp_ms,
                    alert,
                } => {
                    let key = change.session(&login.key, &login.credential.account.id).key();
                    use outpost_protocol::activity::ActivityState;
                    if change.status.needs_attention() || change.status.state == ActivityState::Working
                    {
                        self.record_session_activity(&key, timestamp_ms as f64);
                    }
                    self.outbox.emit(
                        "sessionActivity",
                        json!({
                            "key": key, "server": login.key, "accountId": login.credential.account.id,
                            "targetId": change.target_id, "targetName": change.target_name,
                            "sessionId": change.session_id, "sessionName": change.session_name,
                            "state": change.status.state, "previous": change.previous,
                            "label": change.status.label(), "alert": alert,
                            "occurrenceId": change.occurrence_id, "detail": change.detail,
                        }),
                    );
                }
                Feed::Alert {
                    alert,
                    timestamp_ms,
                } => {
                    let key = alert.session(&login.key, &login.credential.account.id).key();
                    self.record_session_activity(&key, timestamp_ms as f64);
                    self.outbox.emit(
                        "urgentAlert",
                        json!({
                            "key": key, "alertId": alert.alert_id,
                            "server": login.key, "accountId": login.credential.account.id,
                            "targetId": alert.target_id, "targetName": alert.target_name,
                            "sessionId": alert.session_id, "sessionName": alert.session_name,
                            "style": alert.style, "badge": alert.badge,
                            "title": alert.title, "message": alert.message,
                            "url": alert.url, "actionLabel": alert.action_label,
                            "timestampMs": timestamp_ms,
                        }),
                    );
                }
            }
            std::future::ready(true)
        });
        cancel.run_until_cancelled(feed).await;
    }
}
