//! Session records, launch settings, MCP servers, strict `SessionUpdate` patches, and form options.

use crate::activity::SessionActivity;
use crate::error::{ErrorField, ValidationError};
use crate::harness::{DriverKind, HarnessId};
use crate::provider::{is_provider_id, ProviderChoice};
use crate::proxy::{is_proxy_id, ProxyChoice};
use crate::target::{SoftwareReport, SoftwareState};
use crate::validate::{
    is_plain_text, is_uuid_lower, is_valid_env_name, is_valid_header_name, is_valid_header_value,
    is_valid_http_url, is_valid_name, is_valid_root_dir, Patch,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MAX_LAUNCH_BYTES: usize = 16 * 1024;
pub const MAX_INSTRUCTIONS_CHARS: usize = 32_000;
pub const MAX_ARGS_CHARS: usize = 8192;
pub const MAX_ENV_VARS: usize = 32;
pub const MAX_MCP_SERVERS: usize = 16;
pub const MAX_MCP_ARGS: usize = 64;
pub const MAX_MCP_HEADERS: usize = 16;
pub const MAX_CONVERSATIONS: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum DeliveryMode {
    #[default]
    Auto,
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(untagged)]
pub enum McpServer {
    Http(HttpMcpServer),
    Stdio(StdioMcpServer),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StdioMcpServer {
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<StdioTag>,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub enum StdioTag {
    #[serde(rename = "stdio")]
    Stdio,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HttpMcpServer {
    #[serde(rename = "type")]
    pub kind: HttpTag,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub enum HttpTag {
    #[serde(rename = "http")]
    Http,
}

fn validate_env(env: &BTreeMap<String, String>) -> Result<(), ValidationError> {
    if env.len() > MAX_ENV_VARS {
        return Err(ValidationError::field(
            ErrorField::Env,
            "At most 32 environment variables are allowed.",
        ));
    }
    for (k, v) in env {
        if !is_valid_env_name(k) {
            return Err(ValidationError::field(
                ErrorField::Env,
                format!("Invalid environment variable name: {k}"),
            ));
        }
        if v.chars().count() > 4096 || v.contains('\0') {
            return Err(ValidationError::field(
                ErrorField::Env,
                format!("Invalid value for environment variable {k}."),
            ));
        }
    }
    Ok(())
}

fn validate_mcp_servers(servers: &BTreeMap<String, McpServer>) -> Result<(), ValidationError> {
    if servers.len() > MAX_MCP_SERVERS {
        return Err(ValidationError::field(
            ErrorField::McpServers,
            "At most 16 MCP servers are allowed.",
        ));
    }
    for (name, server) in servers {
        if name == "outpost"
            || name.is_empty()
            || name.len() > 64
            || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(ValidationError::field(
                ErrorField::McpServers,
                format!("Invalid MCP server name: {name}"),
            ));
        }
        match server {
            McpServer::Stdio(s) => {
                if !is_plain_text(&s.command, 4096) {
                    return Err(ValidationError::field(
                        ErrorField::McpServers,
                        format!("MCP server {name} requires a valid command."),
                    ));
                }
                if let Some(ref args) = s.args
                    && (args.len() > MAX_MCP_ARGS
                        || args.iter().any(|a| a.chars().count() > 4096 || a.contains('\0')))
                {
                    return Err(ValidationError::field(
                        ErrorField::McpServers,
                        format!("MCP server {name} has invalid arguments."),
                    ));
                }
                if let Some(ref env) = s.env {
                    validate_env(env)?;
                }
            }
            McpServer::Http(h) => {
                if !is_valid_http_url(&h.url, 2048) {
                    return Err(ValidationError::field(
                        ErrorField::McpServers,
                        format!("MCP server {name} requires a valid http(s) URL."),
                    ));
                }
                if let Some(ref headers) = h.headers {
                    if headers.len() > MAX_MCP_HEADERS {
                        return Err(ValidationError::field(
                            ErrorField::McpServers,
                            format!("MCP server {name} has too many headers."),
                        ));
                    }
                    for (hk, hv) in headers {
                        if !is_valid_header_name(hk) || !is_valid_header_value(hv) {
                            return Err(ValidationError::field(
                                ErrorField::McpServers,
                                format!("MCP server {name} has invalid header {hk}."),
                            ));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Launch settings shared by `SessionConfig` and `SessionSettings`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LaunchSettings {
    pub instructions: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub mcp_servers: BTreeMap<String, McpServer>,
    pub args: String,
    pub env: BTreeMap<String, String>,
    pub proxy: Option<String>,
    pub provider: Option<String>,
}

impl LaunchSettings {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if let Some(ref instr) = self.instructions
            && instr.chars().count() > MAX_INSTRUCTIONS_CHARS
        {
            return Err(ValidationError::field(
                ErrorField::Instructions,
                "Instructions must be at most 32,000 characters.",
            ));
        }
        if let Some(ref model) = self.model
            && !is_plain_text(model, 200)
        {
            return Err(ValidationError::field(
                ErrorField::Model,
                "Model must be up to 200 characters without control characters.",
            ));
        }
        if let Some(ref mode) = self.mode
            && !is_plain_text(mode, 200)
        {
            return Err(ValidationError::field(
                ErrorField::Mode,
                "Mode must be up to 200 characters without control characters.",
            ));
        }
        validate_mcp_servers(&self.mcp_servers)?;
        if self.args.chars().count() > MAX_ARGS_CHARS || self.args.contains('\0') {
            return Err(ValidationError::field(
                ErrorField::Args,
                "Arguments must be at most 8,192 characters without NUL bytes.",
            ));
        }
        validate_env(&self.env)?;
        if let Some(ref p) = self.proxy
            && !is_proxy_id(p)
        {
            return Err(ValidationError::field(ErrorField::Proxy, "Invalid proxy ID."));
        }
        if let Some(ref p) = self.provider
            && !is_provider_id(p)
        {
            return Err(ValidationError::field(ErrorField::Provider, "Invalid provider ID."));
        }
        let launch_bytes = serde_json::to_vec(&(&self.env, &self.args)).map(|v| v.len()).unwrap_or(0);
        if launch_bytes > MAX_LAUNCH_BYTES {
            return Err(ValidationError::field(
                ErrorField::Env,
                "Combined environment variables and arguments exceed 16 KiB.",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionConfig {
    #[cfg_attr(feature = "ts-export", ts(type = "number"))]
    pub revision: u64,
    #[serde(flatten)]
    pub launch: LaunchSettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ForkInput {
    pub session: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionInput {
    pub name: String,
    pub root_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create_directory: Option<bool>,
    pub tool: HarnessId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_servers: Option<BTreeMap<String, McpServer>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork: Option<ForkInput>,
}

impl SessionInput {
    pub fn to_launch(&self) -> LaunchSettings {
        LaunchSettings {
            instructions: self.instructions.clone(),
            model: self.model.clone(),
            mode: self.mode.clone(),
            mcp_servers: self.mcp_servers.clone().unwrap_or_default(),
            args: self.args.clone().unwrap_or_default(),
            env: self.env.clone().unwrap_or_default(),
            proxy: self.proxy.clone(),
            provider: self.provider.clone(),
        }
    }

    pub fn validate(&self) -> Result<(), ValidationError> {
        if !is_valid_name(&self.name) {
            return Err(ValidationError::field(
                ErrorField::Name,
                "Enter a session name of up to 80 characters.",
            ));
        }
        if !is_valid_root_dir(&self.root_dir) {
            return Err(ValidationError::field(
                ErrorField::RootDir,
                "Enter an absolute path or a path starting with ~/.",
            ));
        }
        if let Some(ref fork) = self.fork {
            if !is_uuid_lower(&fork.session) {
                return Err(ValidationError::new("Invalid fork source session ID."));
            }
            if let Some(ref branch) = fork.branch
                && !is_plain_text(branch, 256)
            {
                return Err(ValidationError::field(
                    ErrorField::Branch,
                    "Branch name must be up to 256 characters without control characters.",
                ));
            }
        }
        self.to_launch().validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionSettings {
    pub name: String,
    pub tool: HarnessId,
    pub root_dir: String,
    pub conversation: Option<String>,
    pub delivery: DeliveryMode,
    #[serde(flatten)]
    pub launch: LaunchSettings,
}

impl SessionSettings {
    pub fn from_session(session: &Session) -> Self {
        Self {
            name: session.name.clone(),
            tool: session.tool,
            root_dir: session.root_dir.clone(),
            conversation: session.conversation.clone(),
            delivery: session.delivery,
            launch: session.config.launch.clone(),
        }
    }

    pub fn validate(&self) -> Result<(), ValidationError> {
        if !is_valid_name(&self.name) {
            return Err(ValidationError::field(
                ErrorField::Name,
                "Enter a session name of up to 80 characters.",
            ));
        }
        if !is_valid_root_dir(&self.root_dir) {
            return Err(ValidationError::field(
                ErrorField::RootDir,
                "Enter an absolute path or a path starting with ~/.",
            ));
        }
        if let Some(ref conv) = self.conversation
            && !self.tool.valid_native_id(conv)
        {
            return Err(ValidationError::field(
                ErrorField::Conversation,
                format!(
                    "Invalid conversation ID for {}: expected {}.",
                    self.tool.label(),
                    self.tool.native_id_hint()
                ),
            ));
        }
        self.launch.validate()
    }

    /// Compute the minimal `SessionUpdate` transforming `self` into `next`, or `None` if identical.
    pub fn diff(&self, next: &Self, revision: u64) -> Option<SessionUpdate> {
        let mut update = SessionUpdate { revision, ..Default::default() };
        if self.name != next.name {
            update.name = Patch::Set(next.name.clone());
        }
        if self.tool != next.tool {
            update.tool = Patch::Set(next.tool);
        }
        if self.root_dir != next.root_dir {
            update.root_dir = Patch::Set(next.root_dir.clone());
        }
        if self.conversation != next.conversation {
            update.conversation = Patch::Set(next.conversation.clone());
        }
        if self.delivery != next.delivery {
            update.delivery = Patch::Set(next.delivery);
        }
        if self.launch.instructions != next.launch.instructions {
            update.instructions = Patch::Set(next.launch.instructions.clone());
        }
        if self.launch.model != next.launch.model {
            update.model = Patch::Set(next.launch.model.clone());
        }
        if self.launch.mode != next.launch.mode {
            update.mode = Patch::Set(next.launch.mode.clone());
        }
        if self.launch.mcp_servers != next.launch.mcp_servers {
            update.mcp_servers = Patch::Set(next.launch.mcp_servers.clone());
        }
        if self.launch.args != next.launch.args {
            update.args = Patch::Set(next.launch.args.clone());
        }
        if self.launch.env != next.launch.env {
            update.env = Patch::Set(next.launch.env.clone());
        }
        if self.launch.proxy != next.launch.proxy {
            update.proxy = Patch::Set(next.launch.proxy.clone());
        }
        if self.launch.provider != next.launch.provider {
            update.provider = Patch::Set(next.launch.provider.clone());
        }
        update.has_changes().then_some(update)
    }
}

/// Optimistic-concurrency session patch (`Patch<T>` distinguishes omitted vs explicit `null`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionUpdate {
    #[cfg_attr(feature = "ts-export", ts(type = "number"))]
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub name: Patch<String>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub tool: Patch<HarnessId>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub root_dir: Patch<String>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub conversation: Patch<Option<String>>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub delivery: Patch<DeliveryMode>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub instructions: Patch<Option<String>>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub model: Patch<Option<String>>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub mode: Patch<Option<String>>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub mcp_servers: Patch<BTreeMap<String, McpServer>>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub args: Patch<String>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub env: Patch<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub proxy: Patch<Option<String>>,
    #[serde(default, skip_serializing_if = "Patch::is_unchanged")]
    pub provider: Patch<Option<String>>,
}

impl SessionUpdate {
    pub fn has_changes(&self) -> bool {
        self.name.is_set()
            || self.tool.is_set()
            || self.root_dir.is_set()
            || self.conversation.is_set()
            || self.delivery.is_set()
            || self.instructions.is_set()
            || self.model.is_set()
            || self.mode.is_set()
            || self.mcp_servers.is_set()
            || self.args.is_set()
            || self.env.is_set()
            || self.proxy.is_set()
            || self.provider.is_set()
    }

    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.revision < 1 {
            return Err(ValidationError::new("Session revision must be >= 1."));
        }
        if !self.has_changes() {
            return Err(ValidationError::new("Session update must change at least one field."));
        }
        if let Patch::Set(ref name) = self.name
            && !is_valid_name(name)
        {
            return Err(ValidationError::field(
                ErrorField::Name,
                "Enter a session name of up to 80 characters.",
            ));
        }
        if let Patch::Set(ref dir) = self.root_dir
            && !is_valid_root_dir(dir)
        {
            return Err(ValidationError::field(
                ErrorField::RootDir,
                "Enter an absolute path or a path starting with ~/.",
            ));
        }
        if let Patch::Set(Some(ref conv)) = self.conversation
            && (conv.is_empty() || conv.len() > 128)
        {
            return Err(ValidationError::field(
                ErrorField::Conversation,
                "Invalid conversation ID.",
            ));
        }
        if let Patch::Set(Some(ref instr)) = self.instructions
            && instr.chars().count() > MAX_INSTRUCTIONS_CHARS
        {
            return Err(ValidationError::field(
                ErrorField::Instructions,
                "Instructions must be at most 32,000 characters.",
            ));
        }
        if let Patch::Set(Some(ref model)) = self.model
            && !is_plain_text(model, 200)
        {
            return Err(ValidationError::field(ErrorField::Model, "Invalid model."));
        }
        if let Patch::Set(Some(ref mode)) = self.mode
            && !is_plain_text(mode, 200)
        {
            return Err(ValidationError::field(ErrorField::Mode, "Invalid mode."));
        }
        if let Patch::Set(ref servers) = self.mcp_servers {
            validate_mcp_servers(servers)?;
        }
        if let Patch::Set(ref args) = self.args
            && (args.chars().count() > MAX_ARGS_CHARS || args.contains('\0'))
        {
            return Err(ValidationError::field(ErrorField::Args, "Invalid arguments."));
        }
        if let Patch::Set(ref env) = self.env {
            validate_env(env)?;
        }
        if let Patch::Set(Some(ref p)) = self.proxy
            && !is_proxy_id(p)
        {
            return Err(ValidationError::field(ErrorField::Proxy, "Invalid proxy ID."));
        }
        if let Patch::Set(Some(ref p)) = self.provider
            && !is_provider_id(p)
        {
            return Err(ValidationError::field(ErrorField::Provider, "Invalid provider ID."));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct MovedToSession {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    pub id: String,
    pub tool: HarnessId,
    pub started_at: String,
    pub moved_to: Option<MovedToSession>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum SessionStatus {
    Ready,
    Attached,
    Detached,
    Stopped,
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub name: String,
    pub tool: HarnessId,
    pub root_dir: String,
    pub created_at: String,
    pub last_connected_at: Option<String>,
    pub storage: BTreeMap<String, String>,
    pub delivery: DeliveryMode,
    pub config: SessionConfig,
    pub conversation: Option<String>,
    pub conversations: Vec<Conversation>,
    pub status: SessionStatus,
    pub driver: Option<DriverKind>,
    #[cfg_attr(feature = "ts-export", ts(type = "number | null"))]
    pub running_revision: Option<u64>,
    pub activity: SessionActivity,
    /// Number of non-empty pending prompts queued in this session's TODO list.
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub pending_prompts: u32,
}

impl Session {
    /// Most recent real activity timestamp (`activity.updated_at`), falling back to
    /// `last_connected_at` only for sessions that have never recorded activity yet.
    pub fn last_activity_at(&self) -> Option<&str> {
        self.activity
            .updated_at
            .as_deref()
            .or(self.last_connected_at.as_deref())
    }

    pub fn last_used_at(&self) -> &str {
        self.last_activity_at()
            .unwrap_or(self.created_at.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct DirectorySuggestions {
    pub directories: Vec<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct SessionFormOptions {
    pub tools: Vec<HarnessId>,
    pub missing: Vec<crate::target::SoftwareId>,
    pub proxies: Vec<ProxyChoice>,
    pub providers: Vec<ProviderChoice>,
}

impl SessionFormOptions {
    pub fn from_software(
        report: &SoftwareReport,
        proxies: Vec<ProxyChoice>,
        providers: Vec<ProviderChoice>,
    ) -> Self {
        let required_core: Vec<crate::target::SoftwareId> = if report.software.is_empty() {
            crate::target::SoftwareId::CORE.to_vec()
        } else {
            crate::target::SoftwareId::CORE
                .iter()
                .copied()
                .filter(|id| {
                    *id == crate::target::SoftwareId::OutpostTerminal
                        || report.software.iter().any(|s| s.id == *id)
                })
                .collect()
        };
        let missing = required_core
            .into_iter()
            .filter(|id| {
                !report
                    .software
                    .iter()
                    .any(|s| s.id == *id && s.status == SoftwareState::Installed)
            })
            .collect();
        let tools = HarnessId::ALL
            .iter()
            .copied()
            .filter(|tool| {
                let sid = crate::target::SoftwareId::from_harness(*tool);
                report
                    .software
                    .iter()
                    .any(|s| s.id == sid && s.status == SoftwareState::Installed)
            })
            .collect();
        Self { tools, missing, proxies, providers }
    }
}

pub const MAX_TODO_SCRATCHPAD_CHARS: usize = 64_000;
pub const MAX_TODO_PROMPTS: usize = 100;
pub const MAX_TODO_PROMPT_CHARS: usize = 16_000;

/// One pending prompt saved in a session's TODO list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionTodoPrompt {
    pub id: String,
    pub text: String,
}

/// Per-session scratch pad and pending prompt queue persisted on the server.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionTodo {
    #[serde(default)]
    pub scratchpad: String,
    #[serde(default)]
    pub prompts: Vec<SessionTodoPrompt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// Payload for updating a session's TODO state.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionTodoInput {
    #[serde(default)]
    pub scratchpad: String,
    #[serde(default)]
    pub prompts: Vec<SessionTodoPrompt>,
}

pub fn is_valid_todo_prompt_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

pub fn count_pending_prompts(prompts: &[SessionTodoPrompt]) -> u32 {
    prompts
        .iter()
        .filter(|p| !p.text.trim().is_empty())
        .count()
        .min(u32::MAX as usize) as u32
}

impl SessionTodo {
    pub fn pending_prompt_count(&self) -> u32 {
        count_pending_prompts(&self.prompts)
    }
}

impl SessionTodoInput {
    pub fn pending_prompt_count(&self) -> u32 {
        count_pending_prompts(&self.prompts)
    }

    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.scratchpad.contains('\0') {
            return Err(ValidationError::new("Scratch pad cannot contain NUL characters."));
        }
        if self.scratchpad.chars().count() > MAX_TODO_SCRATCHPAD_CHARS {
            return Err(ValidationError::new(format!(
                "Scratch pad is too long (maximum {MAX_TODO_SCRATCHPAD_CHARS} characters)."
            )));
        }
        if self.prompts.len() > MAX_TODO_PROMPTS {
            return Err(ValidationError::new(format!(
                "At most {MAX_TODO_PROMPTS} pending prompts are allowed."
            )));
        }
        let mut seen = std::collections::HashSet::with_capacity(self.prompts.len());
        for prompt in &self.prompts {
            if !is_valid_todo_prompt_id(&prompt.id) {
                return Err(ValidationError::new("Invalid pending prompt ID."));
            }
            if !seen.insert(prompt.id.as_str()) {
                return Err(ValidationError::new("Pending prompt IDs must be unique."));
            }
            if prompt.text.contains('\0') {
                return Err(ValidationError::new("Pending prompts cannot contain NUL characters."));
            }
            if prompt.text.chars().count() > MAX_TODO_PROMPT_CHARS {
                return Err(ValidationError::new(format!(
                    "A pending prompt is too long (maximum {MAX_TODO_PROMPT_CHARS} characters)."
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod todo_tests {
    use super::*;

    #[test]
    fn validates_session_todo_input() {
        let valid = SessionTodoInput {
            scratchpad: "Keep an eye on migrations".into(),
            prompts: vec![
                SessionTodoPrompt { id: "p-1".into(), text: "Run cargo test".into() },
                SessionTodoPrompt { id: "p_2".into(), text: "Check logs\nline 2".into() },
            ],
        };
        assert!(valid.validate().is_ok());

        let dup = SessionTodoInput {
            scratchpad: String::new(),
            prompts: vec![
                SessionTodoPrompt { id: "same".into(), text: "a".into() },
                SessionTodoPrompt { id: "same".into(), text: "b".into() },
            ],
        };
        assert!(dup.validate().is_err());

        let bad_id = SessionTodoInput {
            scratchpad: String::new(),
            prompts: vec![SessionTodoPrompt { id: "bad/id".into(), text: "a".into() }],
        };
        assert!(bad_id.validate().is_err());

        let too_many = SessionTodoInput {
            scratchpad: String::new(),
            prompts: (0..=MAX_TODO_PROMPTS)
                .map(|i| SessionTodoPrompt { id: format!("p-{i}"), text: String::new() })
                .collect(),
        };
        assert!(too_many.validate().is_err());

        let nul = SessionTodoInput { scratchpad: "a\0b".into(), prompts: vec![] };
        assert!(nul.validate().is_err());

        // Blank/whitespace-only prompts are not counted as pending prompts.
        let mixed = SessionTodoInput {
            scratchpad: "notes".into(),
            prompts: vec![
                SessionTodoPrompt { id: "p-1".into(), text: "Run tests".into() },
                SessionTodoPrompt { id: "p-2".into(), text: "   \n\t ".into() },
                SessionTodoPrompt { id: "p-3".into(), text: String::new() },
                SessionTodoPrompt { id: "p-4".into(), text: "Deploy".into() },
            ],
        };
        assert_eq!(mixed.pending_prompt_count(), 2);
    }

    #[test]
    fn last_activity_at_prefers_activity_over_merely_opening_session() {
        let mut session = Session {
            id: "11111111-1111-4111-8111-111111111111".into(),
            name: "redsnap".into(),
            tool: HarnessId::Claude,
            root_dir: "/work".into(),
            created_at: "2026-12-01T00:00:00Z".into(),
            last_connected_at: Some("2026-12-10T05:09:00Z".into()),
            storage: BTreeMap::new(),
            delivery: DeliveryMode::Auto,
            config: SessionConfig { revision: 1, launch: LaunchSettings::default() },
            conversation: None,
            conversations: vec![],
            status: SessionStatus::Stopped,
            driver: None,
            running_revision: None,
            activity: SessionActivity {
                state: crate::activity::ActivityState::Idle,
                blocked_kind: None,
                progress: None,
                updated_at: Some("2026-12-10T03:16:00Z".into()),
                completion_id: None,
                detail: None,
                observation: crate::activity::ActivityObservation::Current,
                observed_at: None,
            },
            pending_prompts: 0,
        };
        // Even though the session was opened at 05:09, last activity stays 03:16.
        assert_eq!(session.last_activity_at(), Some("2026-12-10T03:16:00Z"));
        assert_eq!(session.last_used_at(), "2026-12-10T03:16:00Z");

        // Legacy session with no activity timestamp yet falls back to last_connected_at, then created_at.
        session.activity.updated_at = None;
        assert_eq!(session.last_activity_at(), Some("2026-12-10T05:09:00Z"));
        session.last_connected_at = None;
        assert_eq!(session.last_activity_at(), None);
        assert_eq!(session.last_used_at(), "2026-12-01T00:00:00Z");
    }
}
