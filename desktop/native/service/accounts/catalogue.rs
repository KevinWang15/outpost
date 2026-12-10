//! The sessions of every signed-in account,
//! and refreshing them. Servers are asked four requests at a time; only current
//! accounts' sessions are published, and one machine's failure hides no others.
use super::{
    Accounts,
    api::{self, Call},
    auth::{ListedSession, SessionChoice, text, valid_id},
    logins::SavedLogin,
};
use crate::service::{ServiceError, error::Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{cmp::Ordering, sync::Mutex};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

/// A machine on an account (`DesktopTarget`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    pub id: String,
    pub name: String,
}

/// A server's machine list, as discovery and session creation both read it.
pub(super) fn parse_targets(value: Option<Value>) -> Result<Vec<Target>> {
    let invalid = || ServiceError::new("Invalid server machine list.");
    let Some(Value::Array(items)) = value else { return Err(invalid()) };
    if items.len() > 1000 {
        return Err(invalid());
    }
    items
        .into_iter()
        .map(|item| match serde_json::from_value::<Target>(item) {
            Ok(target) if valid_id(&target.id) && text(&target.name, 512) => Ok(target),
            _ => Err(invalid()),
        })
        .collect()
}

/// A machine's session list, every entry on that machine.
fn parse_sessions(value: Option<Value>, target_id: &str) -> Result<Vec<ListedSession>> {
    let invalid = || ServiceError::new("Invalid server session list.");
    let Some(Value::Array(items)) = value else { return Err(invalid()) };
    if items.len() > 10_000 {
        return Err(invalid());
    }
    items
        .into_iter()
        .map(|item| match serde_json::from_value::<ListedSession>(item) {
            Ok(session) if session.valid(target_id) => Ok(session),
            _ => Err(invalid()),
        })
        .collect()
}

/// Titles in a person's order: case aside, then lowercase first, as `localeCompare`
/// orders plain names.
pub(super) fn by_title(a: &str, b: &str) -> Ordering {
    a.to_lowercase().cmp(&b.to_lowercase()).then_with(|| b.cmp(a))
}

/// Most recently used first, then by title.
pub(super) fn newest_first(a: &SessionChoice, b: &SessionChoice) -> Ordering {
    let used = |choice: &SessionChoice| choice.last_used_at.unwrap_or(0.);
    used(b).total_cmp(&used(a)).then_with(|| by_title(&a.title, &b.title))
}

impl Accounts {
    /// Check every login, then list every account's sessions again. A newer refresh
    /// cancels this one's listing.
    pub(super) async fn refresh(&self) {
        if self.outbox.closing() {
            return;
        }
        let listing = self.lifetime.child_token();
        let previous = self.state().listing.replace(listing.clone());
        if let Some(previous) = previous {
            previous.cancel();
        }
        self.check_logins().await;
        let known = self.state().catalogue.clone();
        self.load_catalogue(&listing, known).await;
    }

    /// List every saved account's machines and their sessions, publishing as
    /// answers arrive. Rows from `previous` stay for machines that could not be
    /// listed; a machine that answered replaces its own rows.
    async fn load_catalogue(&self, signal: &CancellationToken, previous: Vec<SessionChoice>) {
        let queue = Semaphore::new(4);
        let servers = self.logins.list();
        let found: Mutex<Vec<Vec<SessionChoice>>> = Mutex::new(
            servers
                .iter()
                .map(|login| {
                    let owned = |choice: &&SessionChoice| {
                        choice.session.server == login.origin && choice.session.account_id == login.account.id
                    };
                    previous.iter().filter(owned).cloned().collect()
                })
                .collect(),
        );
        let errors: Mutex<Vec<String>> = Mutex::default();
        let update = || {
            if signal.is_cancelled() {
                return;
            }
            let mut sessions: Vec<SessionChoice> = {
                let found = found.lock().unwrap();
                servers
                    .iter()
                    .zip(found.iter())
                    .filter(|(login, _)| self.valid(login))
                    .flat_map(|(_, rows)| rows.clone())
                    .collect()
            };
            sessions.sort_by(newest_first);
            let errors = errors.lock().unwrap().clone();
            self.publish_catalogue(sessions, errors);
        };
        let failed = |login: &SavedLogin, error: ServiceError, target: Option<&str>| {
            if signal.is_cancelled() || !self.valid(login) {
                return;
            }
            if error.status.is_none() && self.is_starting_local_server_for(&login.origin) {
                return;
            }
            let place = target.map_or_else(String::new, |name| format!(" · {name}"));
            errors.lock().unwrap().push(format!("{}{place}: {}", login.origin, error.message));
            update();
        };
        futures_util::future::join_all(servers.iter().enumerate().map(|(index, login)| {
            let (queue, found, update, failed) = (&queue, &found, &update, &failed);
            async move {
                if !self.valid(login) || self.is_starting_local_server_for(&login.origin) {
                    return;
                }
                let targets = self.queued(queue, signal, login, "/targets".into()).await.and_then(parse_targets);
                let targets = match targets {
                    Ok(targets) => targets,
                    Err(error) => return failed(login, error, None),
                };
                if !self.valid(login) || signal.is_cancelled() {
                    return;
                }
                let target_ids: Vec<String> = targets.iter().map(|t| t.id.clone()).collect();
                self.retain_health_targets(&login.origin, &target_ids);
                found.lock().unwrap()[index].retain(|choice| targets.iter().any(|t| t.id == choice.session.target_id));
                update();
                let sessions_fut = futures_util::future::join_all(targets.into_iter().map(|target| async move {
                    let path = format!("/targets/{}/sessions", api::encode(&target.id));
                    let listed = self
                        .queued(queue, signal, login, path)
                        .await
                        .and_then(|value| parse_sessions(value, &target.id));
                    let listed = match listed {
                        Ok(listed) => {
                            self.record_machine_session_error(&login.origin, &target.id, &target.name, None);
                            listed
                        }
                        Err(error) => {
                            if !signal.is_cancelled() && self.valid(login) {
                                self.record_machine_session_error(
                                    &login.origin,
                                    &target.id,
                                    &target.name,
                                    Some(error.message.clone()),
                                );
                            }
                            return failed(login, error, Some(&target.name));
                        }
                    };
                    if !self.valid(login) || signal.is_cancelled() {
                        return;
                    }
                    {
                        let rows = &mut found.lock().unwrap()[index];
                        rows.retain(|choice| choice.session.target_id != target.id);
                        rows.extend(
                            listed
                                .into_iter()
                                .map(|session| session.choice(&login.origin, &login.account.id, &target.name)),
                        );
                    }
                    update();
                }));
                let health_fut = self.load_server_health(queue, signal, login, true);
                futures_util::future::join(sessions_fut, health_fut).await;
            }
        }))
        .await;
        update();
    }

    /// A request that waits for its turn in the queue, unless cancelled first.
    pub(super) async fn queued(
        &self,
        queue: &Semaphore,
        signal: &CancellationToken,
        login: &SavedLogin,
        path: String,
    ) -> Result<Option<Value>> {
        let _turn = tokio::select! {
            turn = queue.acquire() => turn.map_err(|_| api::aborted())?,
            () = signal.cancelled() => return Err(api::aborted()),
        };
        if signal.is_cancelled() {
            return Err(api::aborted());
        }
        self.request(login, Call::get(path), Some(signal)).await
    }

    fn publish_catalogue(&self, sessions: Vec<SessionChoice>, errors: Vec<String>) {
        self.state().catalogue = sessions;
        self.snapshot();
        if !errors.is_empty() {
            self.outbox.emit("error", json!({ "message": errors.join("\n") }));
        }
    }

    pub(super) fn update_session_todo_count(&self, session_key: &str, pending_prompts: u32) {
        let changed = {
            let mut state = self.state();
            if let Some(choice) = state.catalogue.iter_mut().find(|c| c.id == session_key)
                && choice.pending_prompts != pending_prompts
            {
                choice.pending_prompts = pending_prompts;
                true
            } else {
                false
            }
        };
        if changed {
            self.snapshot();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_lists_are_checked() {
        let targets = parse_targets(Some(json!([{"id":"m1","name":"Devbox","extra":1}]))).unwrap();
        assert_eq!(targets, [Target { id: "m1".into(), name: "Devbox".into() }]);
        for bad in [json!({}), json!([{"id":"bad id","name":"x"}]), json!([{"id":"m","name":""}]), json!([{"id":"m"}])]
        {
            assert_eq!(parse_targets(Some(bad)).unwrap_err().message, "Invalid server machine list.");
        }
        let sessions = json!([{"sessionId":"s","targetId":"m","title":"T","detail":"","tool":"codex","lastUsedAt":5}]);
        assert_eq!(parse_sessions(Some(sessions.clone()), "m").unwrap().len(), 1);
        assert!(parse_sessions(Some(sessions), "other").is_err());
        let null_time =
            json!([{"sessionId":"s","targetId":"m","title":"T","detail":"","tool":"codex","lastUsedAt":null}]);
        assert!(parse_sessions(Some(null_time), "m").is_err());
    }

    #[test]
    fn titles_order_as_people_read_them() {
        let mut titles = vec!["beta", "Alpha", "alpha", "Gamma"];
        titles.sort_by(|a, b| by_title(a, b));
        assert_eq!(titles, ["alpha", "Alpha", "beta", "Gamma"]);
    }
}
