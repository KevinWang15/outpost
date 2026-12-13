//! Native health notices derived from the authenticated status snapshot.
use outpost_protocol::target::{InstallationStatus, SoftwareId};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Mirror of Web's `HEAVY_LAG_THRESHOLD_SECONDS`: normal everyday catch-up stays hidden.
const HEAVY_LAG_THRESHOLD_SECONDS: u64 = 60;
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BrokenToolHealth {
    pub id: String,
    pub label: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SoftwareHealth {
    #[serde(default)]
    pub checked_at: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub missing_core: Vec<String>,
    #[serde(default)]
    pub broken_tools: Vec<BrokenToolHealth>,
    #[serde(default)]
    pub installed_tools: usize,
    #[serde(default)]
    pub total_tools: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InstallationHealth {
    pub id: String,
    #[serde(default)]
    pub software: Vec<SoftwareId>,
    pub status: InstallationStatus,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MachineHealth {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default = "default_true")]
    pub connected: bool,
    #[serde(default)]
    pub software: Option<SoftwareHealth>,
    #[serde(default)]
    pub software_stale: bool,
    #[serde(default)]
    pub installations: Vec<InstallationHealth>,
    /// Populated locally if `catalogue.rs` failed to list sessions for this target.
    #[serde(skip)]
    pub session_error: Option<String>,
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
pub struct HistoryMachineHealth {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub indexing: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HistoryHealth {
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

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerHealth {
    pub history: Option<HistoryHealth>,
    pub machines: Vec<MachineHealth>,
    /// Target-level session listing errors remembered across status refreshes.
    #[serde(skip)]
    pub session_errors: HashMap<String, (String, String)>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetSoftware {
    pub software: SoftwareHealth,
    #[serde(default)]
    pub installations: Vec<InstallationHealth>,
}

/// One surfaced issue or active background status entry for native clients.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HealthNotice {
    pub id: String,
    pub origin: String,
    /// `"history-embedding"` | `"history-downloading"` | `"history-lag"` | `"history-machine"`
    /// | `"machine-offline"` | `"machine-error"` | `"machine-software"` | `"machine-install"`
    pub kind: String,
    /// `"error"` | `"warning"` | `"info"`
    pub severity: String,
    pub title: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_name: Option<String>,
    /// Whether Desktop can offer the one-click `hf-mirror.com` fallback action.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_use_mirror: bool,
    /// Whether Desktop can dismiss failed software setup jobs for this target.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_dismiss_installs: bool,
}

pub fn describe_embedding_error(raw: &str) -> &'static str {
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
    if rem > 0 {
        format!("~{hours}h {rem}m")
    } else {
        format!("~{hours}h")
    }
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
    pub fn has_active_work(&self) -> bool {
        let downloading = self
            .history
            .as_ref()
            .and_then(|h| h.embedding.as_ref())
            .is_some_and(|e| e.state == "downloading");
        let installing = self.machines.iter().any(|m| {
            m.installations
                .iter()
                .any(|j| j.status == InstallationStatus::Running)
        });
        downloading || installing
    }

    /// Distill server & machine health into actionable notices, matching Web's auto-hide rules:
    /// healthy servers and normal background indexing (`ETA <= 60s`) produce zero notices.
    pub fn notices(&self, origin: &str) -> Vec<HealthNotice> {
        let mut out = Vec::new();
        if let Some(history) = &self.history {
            let emb = history.embedding.as_ref();
            let emb_err = history
                .embedding_error
                .as_deref()
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    emb.and_then(|e| e.error.as_deref())
                        .filter(|s| !s.is_empty())
                });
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
                .or_else(|| {
                    self.session_errors
                        .get(&machine.id)
                        .map(|(_, msg)| msg.as_str())
                })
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
                    .unwrap_or(
                        "Setup failed. Open the machine page to view the full installation log.",
                    );
                out.push(HealthNotice {
                    id: format!("{origin}:machine-install-failed:{}", machine.id),
                    origin: origin.to_owned(),
                    kind: "machine-install".into(),
                    severity: "error".into(),
                    title: format!(
                        "{} · {} setup failed",
                        machine.name,
                        describe_software_ids(&ids)
                    ),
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
                    if session_err.is_none() && !(machine.kind == "outbound" && !machine.connected)
                    {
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
                        problems.push(format!(
                            "Missing core software: {}",
                            sw.missing_core.join(", ")
                        ));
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
                    config: WireEmbeddingConfig {
                        source: "auto".into(),
                        ..Default::default()
                    },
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
        assert!(
            notices
                .iter()
                .find(|n| n.kind == "history-embedding")
                .unwrap()
                .can_use_mirror
        );
        assert!(
            notices
                .iter()
                .find(|n| n.kind == "machine-install")
                .unwrap()
                .can_dismiss_installs
        );

        // Switching to heavy lag (>60s) without error surfaces a warning notice.
        health.history.as_mut().unwrap().embedding_error = None;
        health
            .history
            .as_mut()
            .unwrap()
            .embedding
            .as_mut()
            .unwrap()
            .state = "ready".into();
        health.history.as_mut().unwrap().embedding_eta_seconds = Some(720);
        let notices2 = health.notices("https://outpost.zoco.cc");
        let lag = notices2
            .iter()
            .find(|n| n.kind == "history-lag")
            .expect("heavy lag shown");
        assert!(lag.summary.contains("400k chunks remaining (~12m)"));
    }
}
