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
use outpost_protocol::target::{InstallationStatus, SoftwareId};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

/// Mirror of Web's `HEAVY_LAG_THRESHOLD_SECONDS`: normal everyday catch-up stays hidden.
const HEAVY_LAG_THRESHOLD_SECONDS: u64 = 60;
const IDLE_POLL_INTERVAL: Duration = Duration::from_secs(30);
const ACTIVE_POLL_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct BrokenToolHealth {
    pub(super) id: String,
    pub(super) label: String,
    pub(super) detail: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct SoftwareHealth {
    #[serde(default)]
    pub(super) checked_at: String,
    #[serde(default)]
    pub(super) error: Option<String>,
    #[serde(default)]
    pub(super) missing_core: Vec<String>,
    #[serde(default)]
    pub(super) broken_tools: Vec<BrokenToolHealth>,
    #[serde(default)]
    pub(super) installed_tools: usize,
    #[serde(default)]
    pub(super) total_tools: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct InstallationHealth {
    pub(super) id: String,
    #[serde(default)]
    pub(super) software: Vec<SoftwareId>,
    pub(super) status: InstallationStatus,
    #[serde(default)]
    pub(super) error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct MachineHealth {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(default)]
    pub(super) kind: String,
    #[serde(default = "default_true")]
    pub(super) connected: bool,
    #[serde(default)]
    pub(super) software: Option<SoftwareHealth>,
    #[serde(default)]
    pub(super) software_stale: bool,
    #[serde(default)]
    pub(super) installations: Vec<InstallationHealth>,
    /// Populated locally if `catalogue.rs` failed to list sessions for this target.
    #[serde(skip)]
    pub(super) session_error: Option<String>,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct WireEmbeddingConfig {
    #[serde(default)]
    source: String,
    #[serde(default)]
    custom_endpoint: Option<String>,
    #[serde(default)]
    proxy_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct WireEmbedderSnapshot {
    #[serde(default)]
    state: String,
    #[serde(default)]
    active_source: Option<String>,
    #[serde(default)]
    current_file: Option<String>,
    #[serde(default)]
    bytes_downloaded: u64,
    #[serde(default)]
    bytes_total: Option<u64>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    config: WireEmbeddingConfig,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct WireHistoryCoverage {
    #[serde(default)]
    searchable_chunks: u64,
    #[serde(default)]
    embedded_chunks: u64,
    #[serde(default)]
    pending_chunks: u64,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct HistoryMachineHealth {
    pub(super) id: String,
    pub(super) name: String,
    #[serde(default)]
    pub(super) error: Option<String>,
    #[serde(default)]
    pub(super) warnings: Vec<String>,
    #[serde(default)]
    pub(super) indexing: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(super) struct HistoryHealth {
    #[serde(default)]
    can_configure: bool,
    #[serde(default)]
    coverage: WireHistoryCoverage,
    #[serde(default)]
    embedding_running: bool,
    #[serde(default)]
    embedding_error: Option<String>,
    #[serde(default)]
    embedding_eta_seconds: Option<u64>,
    #[serde(default)]
    embedding: Option<WireEmbedderSnapshot>,
    #[serde(default)]
    machines: Vec<HistoryMachineHealth>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct ServerHealth {
    pub(super) history: Option<HistoryHealth>,
    pub(super) machines: Vec<MachineHealth>,
    /// Target-level session listing errors remembered across status refreshes.
    pub(super) session_errors: HashMap<String, (String, String)>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireDesktopStatus {
    history: Option<HistoryHealth>,
    #[serde(default)]
    machines: Vec<MachineHealth>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WireTargetSoftware {
    software: SoftwareHealth,
    #[serde(default)]
    installations: Vec<InstallationHealth>,
}

/// One surfaced issue or active background status entry for Desktop UI.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HealthNotice {
    pub(crate) id: String,
    pub(crate) origin: String,
    /// `"history-embedding"` | `"history-downloading"` | `"history-lag"` | `"history-machine"`
    /// | `"machine-offline"` | `"machine-error"` | `"machine-software"` | `"machine-install"`
    pub(crate) kind: String,
    /// `"error"` | `"warning"` | `"info"`
    pub(crate) severity: String,
    pub(crate) title: String,
    pub(crate) summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) target_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) target_name: Option<String>,
    /// Whether Desktop can offer the one-click `hf-mirror.com` fallback action.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) can_use_mirror: bool,
    /// Whether Desktop can dismiss failed software setup jobs for this target.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) can_dismiss_installs: bool,
}

pub(crate) fn describe_embedding_error(raw: &str) -> &'static str {
    let lower = raw.to_lowercase();
    if lower.contains("checksum mismatch") {
        return "A downloaded model file failed SHA-256 verification. Retry or switch to another mirror.";
    }
    if lower.contains("http 401") || lower.contains("http 403") || lower.contains("http 404") {
        return "The configured model endpoint rejected the download request. Check the mirror URL or switch sources.";
    }
    if lower.contains("error sending request")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("dns")
        || lower.contains("connect")
        || lower.contains("connection")
    {
        return "Could not reach the model download host (huggingface.co is often unreachable without a mirror or proxy). Keyword search still works; semantic search is paused.";
    }
    "The semantic search embedding engine could not initialize. Keyword search still works; semantic search is paused."
}

fn format_chunk_count(count: u64) -> String {
    if count >= 1_000_000 {
        let s = format!("{:.2}", count as f64 / 1_000_000.0);
        format!("{}M", s.trim_end_matches('0').trim_end_matches('.'))
    } else if count >= 10_000 {
        format!("{}k", ((count as f64) / 1_000.0).round() as u64)
    } else if count >= 1_000 {
        let s = format!("{:.1}", count as f64 / 1_000.0);
        format!("{}k", s.trim_end_matches(".0"))
    } else {
        count.to_string()
    }
}

fn format_byte_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{} KB", ((bytes as f64) / 1024.0).round() as u64)
    } else {
        format!("{bytes} B")
    }
}

fn format_eta(seconds: u64) -> String {
    if seconds < 60 {
        return "<1m".to_owned();
    }
    let mins = ((seconds as f64) / 60.0).round() as u64;
    if mins < 60 {
        return format!("~{mins}m");
    }
    let hours = mins / 60;
    let rem = mins % 60;
    if rem > 0 { format!("~{hours}h {rem}m") } else { format!("~{hours}h") }
}

fn describe_software_ids(ids: &[SoftwareId]) -> String {
    let visible: Vec<&str> = ids
        .iter()
        .copied()
        .filter(|id| *id != SoftwareId::Bash)
        .map(SoftwareId::label)
        .collect();
    if visible.is_empty()
        || visible
            .iter()
            .all(|label| SoftwareId::CORE.iter().any(|core| core.label() == *label))
    {
        "machine software".to_owned()
    } else {
        visible.join(", ")
    }
}

impl ServerHealth {
    pub(super) fn has_active_work(&self) -> bool {
        let downloading = self
            .history
            .as_ref()
            .and_then(|h| h.embedding.as_ref())
            .is_some_and(|e| e.state == "downloading");
        let installing = self
            .machines
            .iter()
            .any(|m| m.installations.iter().any(|j| j.status == InstallationStatus::Running));
        downloading || installing
    }

    /// Distill server & machine health into actionable notices, matching Web's auto-hide rules:
    /// healthy servers and normal background indexing (`ETA <= 60s`) produce zero notices.
    pub(super) fn notices(&self, origin: &str) -> Vec<HealthNotice> {
        let mut out = Vec::new();
        if let Some(history) = &self.history {
            let emb = history.embedding.as_ref();
            let emb_err = history
                .embedding_error
                .as_deref()
                .filter(|s| !s.is_empty())
                .or_else(|| emb.and_then(|e| e.error.as_deref()).filter(|s| !s.is_empty()));
            if let Some(raw) = emb_err {
                let already_mirror = emb.is_some_and(|e| e.config.source == "hf-mirror");
                out.push(HealthNotice {
                    id: format!("{origin}:history-embedding"),
                    origin: origin.to_owned(),
                    kind: "history-embedding".into(),
                    severity: "error".into(),
                    title: "History semantic search paused".into(),
                    summary: describe_embedding_error(raw).into(),
                    detail: Some(raw.to_owned()),
                    target_id: None,
                    target_name: None,
                    can_use_mirror: !already_mirror,
                    can_dismiss_installs: false,
                });
            } else if let Some(emb) = emb.filter(|e| e.state == "downloading") {
                let file = emb.current_file.as_deref().unwrap_or("embedding model");
                let mut parts = vec![format!("Downloading {file}")];
                if let Some(src) = emb.active_source.as_deref().filter(|s| !s.is_empty()) {
                    parts.push(format!("from {src}"));
                }
                let progress = match emb.bytes_total {
                    Some(total) if total > 0 => {
                        let pct = ((emb.bytes_downloaded.saturating_mul(100)) / total).min(100);
                        format!(
                            "{} / {} ({pct}%)",
                            format_byte_size(emb.bytes_downloaded),
                            format_byte_size(total)
                        )
                    }
                    _ => format_byte_size(emb.bytes_downloaded),
                };
                out.push(HealthNotice {
                    id: format!("{origin}:history-downloading"),
                    origin: origin.to_owned(),
                    kind: "history-downloading".into(),
                    severity: "info".into(),
                    title: "Downloading history search model".into(),
                    summary: format!("{} · {progress}", parts.join(" ")),
                    detail: None,
                    target_id: None,
                    target_name: None,
                    can_use_mirror: false,
                    can_dismiss_installs: false,
                });
            } else if history.coverage.pending_chunks > 0
                && let Some(eta) = history.embedding_eta_seconds
                && eta > HEAVY_LAG_THRESHOLD_SECONDS
            {
                out.push(HealthNotice {
                    id: format!("{origin}:history-lag"),
                    origin: origin.to_owned(),
                    kind: "history-lag".into(),
                    severity: "warning".into(),
                    title: "History index catching up".into(),
                    summary: format!(
                        "{} chunks remaining ({})",
                        format_chunk_count(history.coverage.pending_chunks),
                        format_eta(eta)
                    ),
                    detail: None,
                    target_id: None,
                    target_name: None,
                    can_use_mirror: false,
                    can_dismiss_installs: false,
                });
            }

            for machine in &history.machines {
                if let Some(err) = machine.error.as_deref().filter(|s| !s.is_empty()) {
                    out.push(HealthNotice {
                        id: format!("{origin}:history-machine:{}", machine.id),
                        origin: origin.to_owned(),
                        kind: "history-machine".into(),
                        severity: "error".into(),
                        title: format!("{} · History indexing failed", machine.name),
                        summary: err.to_owned(),
                        detail: None,
                        target_id: Some(machine.id.clone()),
                        target_name: Some(machine.name.clone()),
                        can_use_mirror: false,
                        can_dismiss_installs: false,
                    });
                }
            }
        }

        let mut seen_machine_ids = std::collections::HashSet::new();
        for machine in &self.machines {
            seen_machine_ids.insert(machine.id.as_str());
            let session_err = machine
                .session_error
                .as_deref()
                .or_else(|| self.session_errors.get(&machine.id).map(|(_, msg)| msg.as_str()))
                .filter(|s| !s.is_empty());

            if machine.kind == "outbound" && !machine.connected {
                out.push(HealthNotice {
                    id: format!("{origin}:machine-offline:{}", machine.id),
                    origin: origin.to_owned(),
                    kind: "machine-offline".into(),
                    severity: "warning".into(),
                    title: format!("{} · Offline", machine.name),
                    summary: "Outbound machine is disconnected. Check its Outpost service.".into(),
                    detail: None,
                    target_id: Some(machine.id.clone()),
                    target_name: Some(machine.name.clone()),
                    can_use_mirror: false,
                    can_dismiss_installs: false,
                });
            } else if let Some(err) = session_err {
                out.push(HealthNotice {
                    id: format!("{origin}:machine-error:{}", machine.id),
                    origin: origin.to_owned(),
                    kind: "machine-error".into(),
                    severity: "error".into(),
                    title: format!("{} · Unreachable", machine.name),
                    summary: err.to_owned(),
                    detail: None,
                    target_id: Some(machine.id.clone()),
                    target_name: Some(machine.name.clone()),
                    can_use_mirror: false,
                    can_dismiss_installs: false,
                });
            }

            let running_installs: Vec<&InstallationHealth> = machine
                .installations
                .iter()
                .filter(|j| j.status == InstallationStatus::Running)
                .collect();
            let failed_installs: Vec<&InstallationHealth> = machine
                .installations
                .iter()
                .filter(|j| j.status == InstallationStatus::Failed)
                .collect();

            if !running_installs.is_empty() {
                let ids: Vec<SoftwareId> = running_installs
                    .iter()
                    .flat_map(|j| j.software.iter().copied())
                    .collect();
                out.push(HealthNotice {
                    id: format!("{origin}:machine-install-running:{}", machine.id),
                    origin: origin.to_owned(),
                    kind: "machine-install".into(),
                    severity: "info".into(),
                    title: format!("{} · Setting up software", machine.name),
                    summary: format!("Setting up {}…", describe_software_ids(&ids)),
                    detail: None,
                    target_id: Some(machine.id.clone()),
                    target_name: Some(machine.name.clone()),
                    can_use_mirror: false,
                    can_dismiss_installs: false,
                });
            }

            if !failed_installs.is_empty() {
                let ids: Vec<SoftwareId> = failed_installs
                    .iter()
                    .flat_map(|j| j.software.iter().copied())
                    .collect();
                let first_err = failed_installs
                    .iter()
                    .find_map(|j| j.error.as_deref())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Setup failed. Open the machine page to view the full installation log.");
                out.push(HealthNotice {
                    id: format!("{origin}:machine-install-failed:{}", machine.id),
                    origin: origin.to_owned(),
                    kind: "machine-install".into(),
                    severity: "error".into(),
                    title: format!("{} · {} setup failed", machine.name, describe_software_ids(&ids)),
                    summary: first_err.to_owned(),
                    detail: None,
                    target_id: Some(machine.id.clone()),
                    target_name: Some(machine.name.clone()),
                    can_use_mirror: false,
                    can_dismiss_installs: true,
                });
            }

            if let Some(sw) = &machine.software {
                if let Some(err) = sw.error.as_deref().filter(|s| !s.is_empty()) {
                    // Avoid duplicating the exact same reachability error already reported above.
                    if session_err.is_none() && !(machine.kind == "outbound" && !machine.connected) {
                        out.push(HealthNotice {
                            id: format!("{origin}:machine-software-error:{}", machine.id),
                            origin: origin.to_owned(),
                            kind: "machine-software".into(),
                            severity: "error".into(),
                            title: format!("{} · Software check failed", machine.name),
                            summary: err.to_owned(),
                            detail: None,
                            target_id: Some(machine.id.clone()),
                            target_name: Some(machine.name.clone()),
                            can_use_mirror: false,
                            can_dismiss_installs: false,
                        });
                    }
                } else {
                    let mut problems = Vec::new();
                    if !sw.missing_core.is_empty() {
                        problems.push(format!("Missing core software: {}", sw.missing_core.join(", ")));
                    } else if sw.installed_tools == 0 {
                        problems.push("No coding tools installed yet.".to_owned());
                    }
                    for broken in &sw.broken_tools {
                        problems.push(format!("{} is broken: {}", broken.label, broken.detail));
                    }
                    if !problems.is_empty() {
                        out.push(HealthNotice {
                            id: format!("{origin}:machine-software:{}", machine.id),
                            origin: origin.to_owned(),
                            kind: "machine-software".into(),
                            severity: "warning".into(),
                            title: format!("{} · Software needs attention", machine.name),
                            summary: problems.join(" · "),
                            detail: None,
                            target_id: Some(machine.id.clone()),
                            target_name: Some(machine.name.clone()),
                            can_use_mirror: false,
                            can_dismiss_installs: false,
                        });
                    }
                }
            }
        }

        // Surface session-listing failures even on older servers that don't implement `/api/desktop/status`.
        for (target_id, (target_name, err)) in &self.session_errors {
            if seen_machine_ids.contains(target_id.as_str()) || err.is_empty() {
                continue;
            }
            out.push(HealthNotice {
                id: format!("{origin}:machine-error:{target_id}"),
                origin: origin.to_owned(),
                kind: "machine-error".into(),
                severity: "error".into(),
                title: format!("{target_name} · Unreachable"),
                summary: err.clone(),
                detail: None,
                target_id: Some(target_id.clone()),
                target_name: Some(target_name.clone()),
                can_use_mirror: false,
                can_dismiss_installs: false,
            });
        }

        out
    }
}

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
        let Ok(parsed) = serde_json::from_value::<WireDesktopStatus>(resp) else {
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
            let Ok(parsed) = serde_json::from_value::<WireTargetSoftware>(value) else {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn healthy_server_and_short_lag_emit_zero_notices() {
        let health = ServerHealth {
            history: Some(HistoryHealth {
                can_configure: true,
                coverage: WireHistoryCoverage {
                    searchable_chunks: 10_000,
                    embedded_chunks: 9_950,
                    pending_chunks: 50,
                },
                embedding_running: true,
                embedding_error: None,
                embedding_eta_seconds: Some(15),
                embedding: Some(WireEmbedderSnapshot {
                    state: "ready".into(),
                    ..Default::default()
                }),
                machines: vec![HistoryMachineHealth {
                    id: "m1".into(),
                    name: "Main".into(),
                    error: None,
                    warnings: vec![],
                    indexing: false,
                }],
            }),
            machines: vec![MachineHealth {
                id: "m1".into(),
                name: "Main".into(),
                kind: "ssh".into(),
                connected: true,
                software: Some(SoftwareHealth {
                    checked_at: "2026-12-10T00:00:00Z".into(),
                    error: None,
                    missing_core: vec![],
                    broken_tools: vec![],
                    installed_tools: 3,
                    total_tools: 7,
                }),
                software_stale: false,
                installations: vec![],
                session_error: None,
            }],
            session_errors: HashMap::new(),
        };
        assert!(health.notices("https://outpost.example").is_empty());
        assert!(!health.has_active_work());
    }

    #[test]
    fn surfaces_embedding_error_heavy_lag_and_machine_software_problems() {
        let mut health = ServerHealth {
            history: Some(HistoryHealth {
                can_configure: false,
                coverage: WireHistoryCoverage {
                    searchable_chunks: 500_000,
                    embedded_chunks: 100_000,
                    pending_chunks: 400_000,
                },
                embedding_running: false,
                embedding_error: Some("Download config.json failed: error sending request".into()),
                embedding_eta_seconds: None,
                embedding: Some(WireEmbedderSnapshot {
                    state: "error".into(),
                    config: WireEmbeddingConfig { source: "auto".into(), ..Default::default() },
                    ..Default::default()
                }),
                machines: vec![HistoryMachineHealth {
                    id: "m1".into(),
                    name: "Main 114".into(),
                    error: Some("SSH connection timed out".into()),
                    warnings: vec![],
                    indexing: false,
                }],
            }),
            machines: vec![
                MachineHealth {
                    id: "m1".into(),
                    name: "Main 114".into(),
                    kind: "ssh".into(),
                    connected: true,
                    software: Some(SoftwareHealth {
                        missing_core: vec!["Outpost machine service".into()],
                        broken_tools: vec![BrokenToolHealth {
                            id: "antigravity".into(),
                            label: "Antigravity CLI".into(),
                            detail: "missing libc".into(),
                        }],
                        installed_tools: 2,
                        total_tools: 7,
                        ..Default::default()
                    }),
                    installations: vec![InstallationHealth {
                        id: "job1".into(),
                        software: vec![SoftwareId::Antigravity],
                        status: InstallationStatus::Failed,
                        error: Some("tar exited with 1".into()),
                    }],
                    ..Default::default()
                },
                MachineHealth {
                    id: "m2".into(),
                    name: "jxf".into(),
                    kind: "outbound".into(),
                    connected: false,
                    ..Default::default()
                },
            ],
            session_errors: HashMap::new(),
        };

        let notices = health.notices("https://outpost.zoco.cc");
        let kinds: Vec<&str> = notices.iter().map(|n| n.kind.as_str()).collect();
        assert!(kinds.contains(&"history-embedding"));
        assert!(kinds.contains(&"history-machine"));
        assert!(kinds.contains(&"machine-install"));
        assert!(kinds.contains(&"machine-software"));
        assert!(kinds.contains(&"machine-offline"));
        assert!(notices.iter().find(|n| n.kind == "history-embedding").unwrap().can_use_mirror);
        assert!(notices.iter().find(|n| n.kind == "machine-install").unwrap().can_dismiss_installs);

        // Switching to heavy lag (>60s) without error surfaces a warning notice.
        health.history.as_mut().unwrap().embedding_error = None;
        health.history.as_mut().unwrap().embedding.as_mut().unwrap().state = "ready".into();
        health.history.as_mut().unwrap().embedding_eta_seconds = Some(720);
        let notices2 = health.notices("https://outpost.zoco.cc");
        let lag = notices2.iter().find(|n| n.kind == "history-lag").expect("heavy lag shown");
        assert!(lag.summary.contains("400k chunks remaining (~12m)"));
    }
}
