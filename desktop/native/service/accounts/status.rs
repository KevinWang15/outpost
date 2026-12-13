//! Server and machine health tracking for Outpost Desktop:
//! history search / embedding status, per-machine indexing errors, outbound connectivity,
//! cached software readiness, and running/failed software installation jobs.
use super::{
    Accounts,
    api::{self, Call},
    auth::valid_id,
    logins::SavedLogin,
};
use crate::service::{ServiceError, error::Result};
use outpost_client::health::{HealthNotice, HistoryHealth, SoftwareHealth, TargetSoftware};
pub(super) use outpost_client::health::ServerHealth;
use reqwest::Method;
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(30);
const ACTIVE_POLL_INTERVAL: Duration = Duration::from_secs(5);

impl Accounts {
    pub(super) fn record_machine_session_error(
        &self,
        origin: &str,
        target_id: &str,
        target_name: &str,
        error: Option<String>,
    ) {
        let mut state = self.state();
        let entry = state.server_health.entry(origin.to_owned()).or_default();
        match error {
            Some(msg) => {
                entry.session_errors.insert(target_id.to_owned(), (target_name.to_owned(), msg.clone()));
                if let Some(m) = entry.machines.iter_mut().find(|m| m.id == target_id) {
                    m.session_error = Some(msg);
                }
            }
            None => {
                entry.session_errors.remove(target_id);
                if let Some(m) = entry.machines.iter_mut().find(|m| m.id == target_id) {
                    m.session_error = None;
                }
            }
        }
    }

    pub(super) fn retain_health_targets(&self, origin: &str, valid_target_ids: &[String]) {
        let mut state = self.state();
        if let Some(entry) = state.server_health.get_mut(origin) {
            entry.session_errors.retain(|id, _| valid_target_ids.iter().any(|t| t == id));
            entry.machines.retain(|m| valid_target_ids.iter().any(|t| t == &m.id));
        }
    }

    /// Fetch `/api/desktop/status` for one login and asynchronously inspect stale machine software.
    pub(super) async fn load_server_health(
        &self,
        queue: &Semaphore,
        signal: &CancellationToken,
        login: &SavedLogin,
        inspect_stale: bool,
    ) {
        if !self.valid(login) || signal.is_cancelled() || self.is_starting_local_server_for(&login.origin) {
            return;
        }
        let resp = match self.queued(queue, signal, login, "/status".into()).await {
            Ok(Some(value)) => value,
            // Older servers without `/api/desktop/status` return 404 — stay quiet.
            Err(err) if err.status == Some(404) => return,
            _ => return,
        };
        let Ok(parsed) = serde_json::from_value::<ServerHealth>(resp) else {
            return;
        };
        if !self.valid(login) || signal.is_cancelled() {
            return;
        }
        let stale_targets: Vec<String> = parsed
            .machines
            .iter()
            .filter(|m| inspect_stale && m.software_stale && valid_id(&m.id))
            .map(|m| m.id.clone())
            .collect();
        {
            let mut state = self.state();
            let entry = state.server_health.entry(login.origin.clone()).or_default();
            entry.history = parsed.history;
            let session_errors = entry.session_errors.clone();
            let prev_software: HashMap<String, SoftwareHealth> = entry
                .machines
                .iter()
                .filter_map(|m| m.software.clone().map(|sw| (m.id.clone(), sw)))
                .collect();
            entry.machines = parsed
                .machines
                .into_iter()
                .map(|mut m| {
                    m.session_error = session_errors.get(&m.id).map(|(_, err)| err.clone());
                    if m.software.is_none() && (m.kind != "outbound" || m.connected) {
                        m.software = prev_software.get(&m.id).cloned();
                    }
                    m
                })
                .collect();
        }
        self.snapshot();

        if stale_targets.is_empty() {
            return;
        }
        futures_util::future::join_all(stale_targets.into_iter().map(|target_id| async move {
            let path = format!("/targets/{}/software", api::encode(&target_id));
            let Ok(Some(value)) = self.queued(queue, signal, login, path).await else {
                return;
            };
            let Ok(parsed) = serde_json::from_value::<TargetSoftware>(value) else {
                return;
            };
            if !self.valid(login) || signal.is_cancelled() {
                return;
            }
            {
                let mut state = self.state();
                if let Some(entry) = state.server_health.get_mut(&login.origin)
                    && let Some(machine) = entry.machines.iter_mut().find(|m| m.id == target_id)
                {
                    machine.software = Some(parsed.software);
                    machine.software_stale = false;
                    machine.installations = parsed.installations;
                }
            }
            self.snapshot();
        }))
        .await;
    }

    /// Lightweight background poller for `/api/desktop/status` (fast in-memory endpoint on server)
    /// so embedding progress, newly failed installs, and outbound disconnects appear live.
    pub(super) async fn watch_server_health(self: Arc<Self>) {
        let queue = Semaphore::new(4);
        loop {
            let interval = {
                let state = self.state();
                if state.server_health.values().any(ServerHealth::has_active_work) {
                    ACTIVE_POLL_INTERVAL
                } else {
                    IDLE_POLL_INTERVAL
                }
            };
            if self.lifetime.run_until_cancelled(tokio::time::sleep(interval)).await.is_none() {
                return;
            }
            let logins: Vec<SavedLogin> = self
                .logins
                .list()
                .into_iter()
                .filter(|login| self.valid(login) && !self.is_starting_local_server_for(&login.origin))
                .collect();
            if logins.is_empty() {
                continue;
            }
            futures_util::future::join_all(logins.iter().map(|login| {
                self.load_server_health(&queue, &self.lifetime, login, false)
            }))
            .await;
        }
    }

    pub(super) async fn run_history_action(&self, origin: &str, call: Call) -> Result<()> {
        let login = self
            .logins
            .get(origin)
            .ok_or_else(|| ServiceError::new("Sign in to this server first."))?;
        let resp = self.request(&login, call, None).await?;
        if let Some(val) = resp
            && let Ok(history) = serde_json::from_value::<HistoryHealth>(val)
        {
            let mut state = self.state();
            state.server_health.entry(login.origin.clone()).or_default().history = Some(history);
        }
        self.snapshot();
        Ok(())
    }

    pub(super) async fn dismiss_installations(&self, origin: &str, target_id: &str) -> Result<()> {
        if !valid_id(target_id) {
            return Err(ServiceError::new("Choose a machine."));
        }
        let login = self
            .logins
            .get(origin)
            .ok_or_else(|| ServiceError::new("Sign in to this server first."))?;
        let path = format!("/targets/{}/installations", api::encode(target_id));
        self.request(&login, Call::new(Method::DELETE, path), None).await?;
        let queue = Semaphore::new(1);
        self.load_server_health(&queue, &self.lifetime, &login, false).await;
        Ok(())
    }

    /// Build the serialized `health` section for `Accounts::snapshot()` across currently signed-in servers.
    pub(super) fn health_snapshot(&self, state: &super::State) -> Value {
        let mut notices: Vec<HealthNotice> = Vec::new();
        let mut by_origin: serde_json::Map<String, Value> = serde_json::Map::new();
        for login in self.logins.list() {
            let Some(health) = state.server_health.get(&login.origin) else {
                continue;
            };
            let server_notices = health.notices(&login.origin);
            let error_count = server_notices.iter().filter(|n| n.severity == "error").count();
            let warning_count = server_notices.iter().filter(|n| n.severity == "warning").count();
            let info_count = server_notices.iter().filter(|n| n.severity == "info").count();
            by_origin.insert(
                login.origin.clone(),
                json!({
                    "errorCount": error_count,
                    "warningCount": warning_count,
                    "infoCount": info_count,
                    "noticeCount": server_notices.len(),
                }),
            );
            notices.extend(server_notices);
        }
        let attention_count = notices
            .iter()
            .filter(|n| n.severity == "error" || n.severity == "warning")
            .count();
        json!({
            "notices": notices,
            "attentionCount": attention_count,
            "byOrigin": by_origin,
        })
    }
}
