//! Native Activity Log v1 (backed by `outpost.sqlite`) and Webhook contracts.

use crate::error::ValidationError;
use crate::validate::{
    has_control_chars, is_valid_header_name, is_valid_http_url, is_valid_name,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

pub const MAX_WEBHOOKS: usize = 20;
pub const MAX_WEBHOOK_HEADERS: usize = 16;
pub const MAX_ACTIVITY_LOGS_PER_USER: usize = 50_000;

pub const RESERVED_WEBHOOK_HEADERS: [&str; 11] = [
    "host",
    "content-length",
    "content-type",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "te",
    "trailer",
    "expect",
    "user-agent",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum LogKind {
    Agent,
    Message,
    Session,
    Machine,
    Channel,
    Schedule,
    Terminal,
    Webhook,
}

impl LogKind {
    pub const ALL: [Self; 8] = [
        Self::Agent,
        Self::Message,
        Self::Session,
        Self::Machine,
        Self::Channel,
        Self::Schedule,
        Self::Terminal,
        Self::Webhook,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Agent => "Agent status",
            Self::Message => "Messages",
            Self::Session => "Sessions",
            Self::Machine => "Machines",
            Self::Channel => "Channels",
            Self::Schedule => "Schedules",
            Self::Terminal => "Terminals",
            Self::Webhook => "Webhooks",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "lowercase")]
pub enum LogLevel {
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct NamedRef {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(untagged)]
pub enum LogDetailValue {
    String(String),
    Number(f64),
    Bool(bool),
    Null,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct LogEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-export", ts(type = "number | null"))]
    pub seq: Option<i64>,
    pub id: String,
    pub time: String,
    pub level: LogLevel,
    pub kind: LogKind,
    #[serde(rename = "type")]
    pub event_type: String,
    pub message: String,
    pub machine: Option<NamedRef>,
    pub session: Option<NamedRef>,
    pub details: BTreeMap<String, LogDetailValue>,
}

/// Native Activity Log query parameters (`GET /api/logs/events`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct LogQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<LogLevel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<LogKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-export", ts(type = "number | null"))]
    pub before_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "ts-export", ts(type = "number | null"))]
    pub after_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct LogPage {
    pub events: Vec<LogEvent>,
    pub has_more: bool,
    #[cfg_attr(feature = "ts-export", ts(type = "number"))]
    pub latest_seq: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct WebhookPayload {
    pub version: u8,
    pub webhook: NamedRef,
    pub event: LogEvent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(deny_unknown_fields)]
pub struct WebhookHeaderInput {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WebhookInput {
    pub name: String,
    pub url: String,
    pub headers: Vec<WebhookHeaderInput>,
    pub kinds: Vec<LogKind>,
    pub level: LogLevel,
    pub enabled: bool,
}

impl WebhookInput {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if !is_valid_name(&self.name) {
            return Err(ValidationError::new("Enter a webhook name of up to 80 characters."));
        }
        if self.url.len() < 8 || !is_valid_http_url(&self.url, 2048) {
            return Err(ValidationError::new("Enter a valid http:// or https:// webhook URL."));
        }
        if self.headers.len() > MAX_WEBHOOK_HEADERS {
            return Err(ValidationError::new("At most 16 webhook headers are allowed."));
        }
        let mut seen_headers = HashSet::new();
        for h in &self.headers {
            if !is_valid_header_name(&h.name) {
                return Err(ValidationError::new(format!("Invalid header name: {}", h.name)));
            }
            let lower = h.name.to_ascii_lowercase();
            if RESERVED_WEBHOOK_HEADERS.contains(&lower.as_str()) {
                return Err(ValidationError::new(format!(
                    "Header {} is reserved by HTTP or Outpost.",
                    h.name
                )));
            }
            if !seen_headers.insert(lower) {
                return Err(ValidationError::new(format!("Duplicate header: {}", h.name)));
            }
            if let Some(ref v) = h.value
                && (v.chars().count() > 4096 || has_control_chars(v))
            {
                return Err(ValidationError::new(format!("Invalid value for header {}.", h.name)));
            }
        }
        let unique_kinds: HashSet<_> = self.kinds.iter().copied().collect();
        if unique_kinds.len() != self.kinds.len() {
            return Err(ValidationError::new("Duplicate log kinds in webhook filter."));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct WebhookHeaderName {
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct WebhookDelivery {
    pub at: String,
    pub ok: bool,
    pub status: Option<u16>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub struct Webhook {
    pub id: String,
    pub name: String,
    pub url: String,
    pub headers: Vec<WebhookHeaderName>,
    pub kinds: Vec<LogKind>,
    pub level: LogLevel,
    pub enabled: bool,
    pub created_at: String,
    pub last_delivery: Option<WebhookDelivery>,
}
