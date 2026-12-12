//! Workspace targets (`ssh`, `local`, `wsl`, `outbound`), execution environment, software, and installations.

use crate::error::ValidationError;
use crate::harness::HarnessId;
use crate::validate::{
    is_absolute_machine_path, is_base64url_43, is_plain_text, is_uuid_lower,
    is_valid_identity_file, is_valid_linux_user, is_valid_name, is_valid_ssh_host,
    is_valid_wsl_distro,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SshAddress {
    pub host: String,
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

impl SshAddress {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if !is_valid_ssh_host(&self.host) {
            return Err(ValidationError::new("Invalid SSH host."));
        }
        if !is_valid_linux_user(&self.user) {
            return Err(ValidationError::new("Invalid SSH username."));
        }
        if self.port == Some(0) {
            return Err(ValidationError::new("SSH port must be between 1 and 65535."));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExecutionEnvironment {
    pub home: String,
    pub username: String,
    pub uid: Option<u32>,
    pub shell: String,
}

impl ExecutionEnvironment {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if !is_absolute_machine_path(&self.home) {
            return Err(ValidationError::new("Invalid home directory."));
        }
        if !is_plain_text(&self.username, 256) {
            return Err(ValidationError::new("Invalid execution username."));
        }
        if !is_absolute_machine_path(&self.shell) {
            return Err(ValidationError::new("Invalid login shell path."));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum TargetInput {
    #[serde(rename_all = "camelCase")]
    Ssh {
        name: String,
        host: String,
        user: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        jump: Option<SshAddress>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity_file: Option<String>,
    },
    Local {
        name: String,
    },
    Wsl {
        name: String,
        distro: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user: Option<String>,
    },
    Outbound {
        name: String,
    },
}

impl TargetInput {
    pub fn name(&self) -> &str {
        match self {
            Self::Ssh { name, .. }
            | Self::Local { name }
            | Self::Wsl { name, .. }
            | Self::Outbound { name } => name,
        }
    }

    pub fn validate(&self) -> Result<(), ValidationError> {
        if !is_valid_name(self.name()) {
            return Err(ValidationError::new("Invalid machine name."));
        }
        match self {
            Self::Ssh { host, user, port, jump, identity_file, .. } => {
                SshAddress { host: host.clone(), user: user.clone(), port: *port }.validate()?;
                if let Some(j) = jump {
                    j.validate()?;
                }
                if let Some(id_file) = identity_file
                    && !is_valid_identity_file(id_file)
                {
                    return Err(ValidationError::new("Invalid SSH identity file path."));
                }
            }
            Self::Wsl { distro, user, .. } => {
                if !is_valid_wsl_distro(distro) {
                    return Err(ValidationError::new("Invalid WSL distribution name."));
                }
                if let Some(u) = user
                    && !is_valid_linux_user(u)
                {
                    return Err(ValidationError::new("Invalid WSL Linux username."));
                }
            }
            Self::Local { .. } | Self::Outbound { .. } => {}
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum Target {
    #[serde(rename_all = "camelCase")]
    Ssh {
        id: String,
        name: String,
        created_at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<ExecutionEnvironment>,
        host: String,
        user: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        jump: Option<SshAddress>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity_file: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Local {
        id: String,
        name: String,
        created_at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<ExecutionEnvironment>,
    },
    #[serde(rename_all = "camelCase")]
    Wsl {
        id: String,
        name: String,
        created_at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<ExecutionEnvironment>,
        distro: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Outbound {
        id: String,
        name: String,
        created_at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<ExecutionEnvironment>,
    },
}

impl Target {
    pub fn id(&self) -> &str {
        match self {
            Self::Ssh { id, .. }
            | Self::Local { id, .. }
            | Self::Wsl { id, .. }
            | Self::Outbound { id, .. } => id,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Self::Ssh { name, .. }
            | Self::Local { name, .. }
            | Self::Wsl { name, .. }
            | Self::Outbound { name, .. } => name,
        }
    }

    pub fn environment(&self) -> Option<&ExecutionEnvironment> {
        match self {
            Self::Ssh { environment, .. }
            | Self::Local { environment, .. }
            | Self::Wsl { environment, .. }
            | Self::Outbound { environment, .. } => environment.as_ref(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TargetUpdate {
    pub name: String,
}

impl TargetUpdate {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if !is_valid_name(&self.name) {
            return Err(ValidationError::new("Invalid machine name."));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OutboundEnrollmentInput {
    pub target_id: String,
    pub code: String,
    pub secret: String,
}

impl OutboundEnrollmentInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if !is_uuid_lower(&self.target_id)
            || !is_base64url_43(&self.code)
            || !is_base64url_43(&self.secret)
        {
            return Err(ValidationError::new("Invalid outbound enrollment payload."));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum MachineMethodOption {
    Local,
    Wsl { distros: Vec<String> },
    Ssh,
    Outbound,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum DeploymentMode {
    Local,
    Hosted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct Environment {
    pub mode: DeploymentMode,
    pub methods: Vec<MachineMethodOption>,
}

// Software & Installations ------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub enum SoftwareId {
    #[serde(rename = "bash")]
    Bash,
    #[serde(rename = "outpost-terminal")]
    OutpostTerminal,
    #[serde(rename = "claude")]
    Claude,
    #[serde(rename = "codex")]
    Codex,
    #[serde(rename = "kimi")]
    Kimi,
    #[serde(rename = "deepseek")]
    Deepseek,
    #[serde(rename = "antigravity")]
    Antigravity,
    #[serde(rename = "pi")]
    Pi,
    #[serde(rename = "omp")]
    Omp,
    #[serde(rename = "opencode")]
    Opencode,
    #[serde(rename = "nex")]
    Nex,
    #[serde(rename = "claude-agent-acp")]
    ClaudeAgentAcp,
}

impl SoftwareId {
    pub const ALL: [Self; 12] = [
        Self::Bash,
        Self::OutpostTerminal,
        Self::Claude,
        Self::Codex,
        Self::Kimi,
        Self::Deepseek,
        Self::Antigravity,
        Self::Pi,
        Self::Omp,
        Self::Opencode,
        Self::Nex,
        Self::ClaudeAgentAcp,
    ];

    pub const CORE: [Self; 2] = [Self::Bash, Self::OutpostTerminal];

    pub fn from_harness(id: HarnessId) -> Self {
        match id {
            HarnessId::Claude => Self::Claude,
            HarnessId::Codex => Self::Codex,
            HarnessId::Kimi => Self::Kimi,
            HarnessId::Deepseek => Self::Deepseek,
            HarnessId::Antigravity => Self::Antigravity,
            HarnessId::Pi => Self::Pi,
            HarnessId::Omp => Self::Omp,
            HarnessId::Opencode => Self::Opencode,
            HarnessId::Nex => Self::Nex,
        }
    }

    pub fn to_harness(self) -> Option<HarnessId> {
        match self {
            Self::Claude => Some(HarnessId::Claude),
            Self::Codex => Some(HarnessId::Codex),
            Self::Kimi => Some(HarnessId::Kimi),
            Self::Deepseek => Some(HarnessId::Deepseek),
            Self::Antigravity => Some(HarnessId::Antigravity),
            Self::Pi => Some(HarnessId::Pi),
            Self::Omp => Some(HarnessId::Omp),
            Self::Opencode => Some(HarnessId::Opencode),
            Self::Nex => Some(HarnessId::Nex),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        if let Some(h) = self.to_harness() {
            return h.label();
        }
        match self {
            Self::Bash => "Bash",
            Self::OutpostTerminal => "Outpost machine service",
            Self::ClaudeAgentAcp => "Claude Code chat adapter",
            _ => unreachable!(),
        }
    }
}

pub fn setup_targets(requested: &[SoftwareId]) -> Vec<SoftwareId> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for id in SoftwareId::CORE.iter().copied().chain(requested.iter().copied()) {
        if seen.insert(id) {
            out.push(id);
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InstallationInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub software: Option<Vec<SoftwareId>>,
}

impl InstallationInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if let Some(ref list) = self.software {
            if list.is_empty() || list.len() > SoftwareId::ALL.len() {
                return Err(ValidationError::new("Invalid software list."));
            }
            let unique: HashSet<_> = list.iter().copied().collect();
            if unique.len() != list.len() {
                return Err(ValidationError::new("Duplicate software entries."));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum SoftwareState {
    Installed,
    Missing,
    Broken,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct SoftwareStatus {
    pub id: SoftwareId,
    pub status: SoftwareState,
    pub path: Option<String>,
    pub version: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct SoftwareReport {
    pub environment: ExecutionEnvironment,
    pub checked_at: String,
    pub software: Vec<SoftwareStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum InstallationStatus {
    Running,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct Installation {
    pub id: String,
    pub software: Vec<SoftwareId>,
    pub status: InstallationStatus,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum InstallationEvent {
    Output { text: String },
    Status { installation: Installation },
    Complete { installation: Installation },
}
