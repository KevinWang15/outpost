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
use serde::{de, Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;

pub const MAX_LAUNCH_BYTES: usize = 16 * 1024;
pub const MAX_INSTRUCTIONS_CHARS: usize = 32_000;
pub const MAX_ARGS_CHARS: usize = 8192;
pub const MAX_ENV_VARS: usize = 32;
pub const MAX_MCP_SERVERS: usize = 16;
pub const MAX_MCP_ARGS: usize = 64;
pub const MAX_MCP_HEADERS: usize = 16;
pub const MAX_CONVERSATIONS: usize = 200;
pub const MIN_CONTEXT_WINDOW: u64 = 1_000;
pub const MAX_CONTEXT_WINDOW: u64 = 100_000_000;
pub const MAX_REASONING_EFFORT_CHARS: usize = 64;

/// Validate a canonicalized reasoning effort override string.
pub fn validate_reasoning_effort(effort: &str) -> Result<(), ValidationError> {
    if !is_plain_text(effort, MAX_REASONING_EFFORT_CHARS)
        || effort.chars().any(char::is_whitespace)
    {
        return Err(ValidationError::field(
            ErrorField::ReasoningEffort,
            "Reasoning effort must be up to 64 characters without spaces or control characters (e.g. low, medium, high, xhigh, max).",
        ));
    }
    Ok(())
}

/// Normalize and validate a reasoning effort override (trims whitespace and lowercases ASCII).
pub fn parse_reasoning_effort(raw: &str) -> Result<String, ValidationError> {
    let normalized = raw.trim().to_ascii_lowercase();
    validate_reasoning_effort(&normalized)?;
    Ok(normalized)
}

/// Parse an optional form input string for reasoning effort (blank -> `Ok(None)`).
pub fn parse_opt_reasoning_effort(raw: &str) -> Result<Option<String>, ValidationError> {
    if raw.trim().is_empty() {
        Ok(None)
    } else {
        parse_reasoning_effort(raw).map(Some)
    }
}

fn deserialize_opt_reasoning_effort<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let opt = Option::<String>::deserialize(deserializer)?;
    Ok(opt.map(|s| s.trim().to_ascii_lowercase()))
}

fn deserialize_patch_reasoning_effort<'de, D>(
    deserializer: D,
) -> Result<Patch<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_opt_reasoning_effort(deserializer).map(Patch::Set)
}

/// Validate a numeric max context window token count.
pub fn validate_context_window(tokens: u64) -> Result<u64, ValidationError> {
    if !(MIN_CONTEXT_WINDOW..=MAX_CONTEXT_WINDOW).contains(&tokens) {
        return Err(ValidationError::field(
            ErrorField::ContextWindow,
            "Max context window must be between 1k (1,000) and 100M (100,000,000) tokens.",
        ));
    }
    Ok(tokens)
}

/// Parse a human-friendly context window override such as `"200k"`, `"500K"`, `"1m"`, `"1M"`,
/// `"1.5M"`, `"128000"`, or `"1,000,000"` into an exact token count.
pub fn parse_context_window(raw: &str) -> Result<u64, ValidationError> {
    let invalid = || {
        ValidationError::field(
            ErrorField::ContextWindow,
            "Enter a token count such as 200k, 500K, 1M, or 200000.",
        )
    };
    let s = raw.trim();
    if s.is_empty() || s.len() > 32 {
        return Err(invalid());
    }
    let (num_part, mult): (&str, u128) = match s.as_bytes().last() {
        Some(b'k' | b'K') => (s[..s.len() - 1].trim_end(), 1_000),
        Some(b'm' | b'M') => (s[..s.len() - 1].trim_end(), 1_000_000),
        _ => (s, 1),
    };
    if num_part.is_empty() {
        return Err(invalid());
    }
    let mut parts = num_part.split('.');
    let whole_raw = parts.next().unwrap_or("");
    let frac_raw = parts.next();
    if parts.next().is_some() {
        return Err(invalid());
    }
    // Allow commas/underscores as digit separators in the whole part only, never leading/trailing.
    let mut whole_digits = String::with_capacity(whole_raw.len());
    let mut prev_sep = true;
    for b in whole_raw.bytes() {
        if b.is_ascii_digit() {
            whole_digits.push(b as char);
            prev_sep = false;
        } else if (b == b',' || b == b'_') && !prev_sep {
            prev_sep = true;
        } else {
            return Err(invalid());
        }
    }
    if prev_sep && !whole_raw.is_empty() {
        return Err(invalid());
    }
    let frac_digits = match frac_raw {
        Some(f) => {
            if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            f.trim_end_matches('0')
        }
        None => "",
    };
    if whole_digits.is_empty() && frac_raw.is_none() {
        return Err(invalid());
    }
    let whole_val: u128 = if whole_digits.is_empty() {
        0
    } else {
        whole_digits.parse().map_err(|_| invalid())?
    };
    let frac_val: u128 = if frac_digits.is_empty() {
        0
    } else {
        let scale = 10u128.checked_pow(frac_digits.len() as u32).ok_or_else(invalid)?;
        if mult % scale != 0 {
            return Err(invalid());
        }
        let frac_num: u128 = frac_digits.parse().map_err(|_| invalid())?;
        frac_num
            .checked_mul(mult / scale)
            .ok_or_else(invalid)?
    };
    let total = whole_val
        .checked_mul(mult)
        .and_then(|v| v.checked_add(frac_val))
        .ok_or_else(|| {
            ValidationError::field(
                ErrorField::ContextWindow,
                "Max context window must be between 1k (1,000) and 100M (100,000,000) tokens.",
            )
        })?;
    let tokens = u64::try_from(total).map_err(|_| {
        ValidationError::field(
            ErrorField::ContextWindow,
            "Max context window must be between 1k (1,000) and 100M (100,000,000) tokens.",
        )
    })?;
    validate_context_window(tokens)
}

/// Parse an optional form input string for max context window (blank -> `Ok(None)`).
pub fn parse_opt_context_window(raw: &str) -> Result<Option<u64>, ValidationError> {
    if raw.trim().is_empty() {
        Ok(None)
    } else {
        parse_context_window(raw).map(Some)
    }
}

/// Format a token count in clean shorthand (`200k`, `500k`, `1M`, `1.5M`, or exact integer).
pub fn format_context_window(tokens: u64) -> String {
    if tokens >= 1_000_000 && tokens.is_multiple_of(1_000_000) {
        format!("{}M", tokens / 1_000_000)
    } else if tokens >= 1_000_000 && tokens.is_multiple_of(100_000) {
        format!("{}.{}M", tokens / 1_000_000, (tokens % 1_000_000) / 100_000)
    } else if tokens >= 1_000 && tokens.is_multiple_of(1_000) {
        format!("{}k", tokens / 1_000)
    } else {
        tokens.to_string()
    }
}

fn deserialize_opt_context_window<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    struct ContextWindowVisitor;

    impl<'de> de::Visitor<'de> for ContextWindowVisitor {
        type Value = Option<u64>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a positive token count (e.g. 200000, \"200k\", \"1M\") or null")
        }

        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }

        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
            Ok(Some(v))
        }

        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
            u64::try_from(v)
                .map(Some)
                .map_err(|_| E::custom("Max context window must be a positive token count."))
        }

        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            parse_context_window(v).map(Some).map_err(E::custom)
        }
    }

    deserializer.deserialize_any(ContextWindowVisitor)
}

fn deserialize_patch_context_window<'de, D>(
    deserializer: D,
) -> Result<Patch<Option<u64>>, D::Error>
where
    D: Deserializer<'de>,
{
    deserialize_opt_context_window(deserializer).map(Patch::Set)
}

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
    #[serde(default, deserialize_with = "deserialize_opt_context_window")]
    #[cfg_attr(feature = "ts-export", ts(type = "number | null"))]
    pub context_window: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_opt_reasoning_effort")]
    pub reasoning_effort: Option<String>,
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
        if let Some(tokens) = self.context_window {
            validate_context_window(tokens)?;
        }
        if let Some(ref effort) = self.reasoning_effort {
            validate_reasoning_effort(effort)?;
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
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_context_window"
    )]
    #[cfg_attr(feature = "ts-export", ts(type = "number | null"))]
    pub context_window: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_reasoning_effort"
    )]
    pub reasoning_effort: Option<String>,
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
            context_window: self.context_window,
            reasoning_effort: self.reasoning_effort.clone(),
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
        if self.launch.context_window != next.launch.context_window {
            update.context_window = Patch::Set(next.launch.context_window);
        }
        if self.launch.reasoning_effort != next.launch.reasoning_effort {
            update.reasoning_effort = Patch::Set(next.launch.reasoning_effort.clone());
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
    #[serde(
        default,
        skip_serializing_if = "Patch::is_unchanged",
        deserialize_with = "deserialize_patch_context_window"
    )]
    #[cfg_attr(feature = "ts-export", ts(type = "number | null"))]
    pub context_window: Patch<Option<u64>>,
    #[serde(
        default,
        skip_serializing_if = "Patch::is_unchanged",
        deserialize_with = "deserialize_patch_reasoning_effort"
    )]
    pub reasoning_effort: Patch<Option<String>>,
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
            || self.context_window.is_set()
            || self.reasoning_effort.is_set()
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
        if let Patch::Set(Some(tokens)) = self.context_window {
            validate_context_window(tokens)?;
        }
        if let Patch::Set(Some(ref effort)) = self.reasoning_effort {
            validate_reasoning_effort(effort)?;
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

    #[test]
    fn context_window_parsing_formatting_and_serde_round_trip() {
        assert_eq!(parse_context_window("200k").unwrap(), 200_000);
        assert_eq!(parse_context_window("500K").unwrap(), 500_000);
        assert_eq!(parse_context_window("1m").unwrap(), 1_000_000);
        assert_eq!(parse_context_window("1M").unwrap(), 1_000_000);
        assert_eq!(parse_context_window("1.5M").unwrap(), 1_500_000);
        assert_eq!(parse_context_window("1.25m").unwrap(), 1_250_000);
        assert_eq!(parse_context_window("200 k").unwrap(), 200_000);
        assert_eq!(parse_context_window("128000").unwrap(), 128_000);
        assert_eq!(parse_context_window("1,000,000").unwrap(), 1_000_000);
        assert_eq!(parse_context_window("262_144").unwrap(), 262_144);
        assert_eq!(parse_opt_context_window("   ").unwrap(), None);
        assert_eq!(parse_opt_context_window("500K").unwrap(), Some(500_000));

        for bad in ["", "abc", "200kb", "200.5", "1.", ".", ",1000", "1000,", "1,,000", "-200k", "500", "0k", "101M"] {
            let err = parse_context_window(bad).unwrap_err();
            assert_eq!(err.details.field, Some(ErrorField::ContextWindow), "expected ContextWindow field for {bad:?}");
        }

        assert_eq!(format_context_window(200_000), "200k");
        assert_eq!(format_context_window(500_000), "500k");
        assert_eq!(format_context_window(1_000_000), "1M");
        assert_eq!(format_context_window(1_500_000), "1.5M");
        assert_eq!(format_context_window(262_144), "262144");
        for &tokens in &[1_000, 128_000, 200_000, 262_144, 500_000, 1_000_000, 1_500_000, 2_000_000] {
            assert_eq!(parse_context_window(&format_context_window(tokens)).unwrap(), tokens);
        }

        // Legacy SessionConfig without contextWindow deserializes cleanly via #[serde(default)].
        let legacy: SessionConfig = serde_json::from_str(
            r#"{"revision":1,"instructions":null,"model":"sonnet","mode":null,"mcpServers":{},"args":"","env":{},"proxy":null,"provider":null}"#,
        )
        .unwrap();
        assert_eq!(legacy.launch.context_window, None);

        // Flattened SessionSettings accepts both integer and shorthand strings ("500K", "1M").
        let with_shorthand: SessionSettings = serde_json::from_str(
            r#"{"name":"dev","tool":"codex","rootDir":"/work","conversation":null,"delivery":"auto","instructions":null,"model":null,"contextWindow":"500K","mode":null,"mcpServers":{},"args":"","env":{},"proxy":null,"provider":null}"#,
        )
        .unwrap();
        assert_eq!(with_shorthand.launch.context_window, Some(500_000));
        let serialized = serde_json::to_value(&with_shorthand).unwrap();
        assert_eq!(serialized["contextWindow"], 500_000);

        // SessionUpdate distinguishes omitted vs null vs shorthand vs integer.
        let omitted: SessionUpdate = serde_json::from_str(r#"{"revision":1,"model":"o3"}"#).unwrap();
        assert_eq!(omitted.context_window, Patch::Unchanged);
        let cleared: SessionUpdate = serde_json::from_str(r#"{"revision":1,"contextWindow":null}"#).unwrap();
        assert_eq!(cleared.context_window, Patch::Set(None));
        assert!(cleared.has_changes());
        assert!(cleared.validate().is_ok());
        let set_shorthand: SessionUpdate = serde_json::from_str(r#"{"revision":1,"contextWindow":"1M"}"#).unwrap();
        assert_eq!(set_shorthand.context_window, Patch::Set(Some(1_000_000)));
        assert!(set_shorthand.validate().is_ok());
        let out_of_range: SessionUpdate = serde_json::from_str(r#"{"revision":1,"contextWindow":500}"#).unwrap();
        assert_eq!(out_of_range.validate().unwrap_err().details.field, Some(ErrorField::ContextWindow));
    }

    #[test]
    fn reasoning_effort_parsing_validation_and_serde_round_trip() {
        assert_eq!(parse_reasoning_effort("high").unwrap(), "high");
        assert_eq!(parse_reasoning_effort("  XHIGH  ").unwrap(), "xhigh");
        assert_eq!(parse_reasoning_effort("Max").unwrap(), "max");
        assert_eq!(parse_opt_reasoning_effort("   ").unwrap(), None);
        assert_eq!(parse_opt_reasoning_effort("Medium").unwrap(), Some("medium".into()));

        for bad in ["", "   ", "very high", "high\nlow", &"a".repeat(65)] {
            let err = parse_reasoning_effort(bad).unwrap_err();
            assert_eq!(
                err.details.field,
                Some(ErrorField::ReasoningEffort),
                "expected ReasoningEffort field for {bad:?}"
            );
        }

        // Legacy SessionConfig without reasoningEffort deserializes cleanly via #[serde(default)].
        let legacy: SessionConfig = serde_json::from_str(
            r#"{"revision":1,"instructions":null,"model":"sonnet","mode":null,"mcpServers":{},"args":"","env":{},"proxy":null,"provider":null}"#,
        )
        .unwrap();
        assert_eq!(legacy.launch.reasoning_effort, None);

        // SessionSettings normalizes case/whitespace on deserialize.
        let with_effort: SessionSettings = serde_json::from_str(
            r#"{"name":"dev","tool":"codex","rootDir":"/work","conversation":null,"delivery":"auto","instructions":null,"model":null,"contextWindow":null,"reasoningEffort":" High ","mode":null,"mcpServers":{},"args":"","env":{},"proxy":null,"provider":null}"#,
        )
        .unwrap();
        assert_eq!(with_effort.launch.reasoning_effort.as_deref(), Some("high"));
        assert!(with_effort.validate().is_ok());
        let serialized = serde_json::to_value(&with_effort).unwrap();
        assert_eq!(serialized["reasoningEffort"], "high");

        // SessionUpdate distinguishes omitted vs null vs value vs invalid.
        let omitted: SessionUpdate = serde_json::from_str(r#"{"revision":1,"model":"o3"}"#).unwrap();
        assert_eq!(omitted.reasoning_effort, Patch::Unchanged);
        let cleared: SessionUpdate = serde_json::from_str(r#"{"revision":1,"reasoningEffort":null}"#).unwrap();
        assert_eq!(cleared.reasoning_effort, Patch::Set(None));
        assert!(cleared.has_changes());
        assert!(cleared.validate().is_ok());
        let set_val: SessionUpdate = serde_json::from_str(r#"{"revision":1,"reasoningEffort":"XHigh"}"#).unwrap();
        assert_eq!(set_val.reasoning_effort, Patch::Set(Some("xhigh".into())));
        assert!(set_val.validate().is_ok());
        let bad_val: SessionUpdate = serde_json::from_str(r#"{"revision":1,"reasoningEffort":"too high"}"#).unwrap();
        assert_eq!(bad_val.validate().unwrap_err().details.field, Some(ErrorField::ReasoningEffort));
    }
}
