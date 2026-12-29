//! Structured client-actionable error codes, form fields, and validation errors.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Reasons a client can act on (e.g., offer to create a missing directory or resend verification).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub enum ErrorCode {
    #[serde(rename = "directory-missing")]
    DirectoryMissing,
    #[serde(rename = "email-not-verified")]
    EmailNotVerified,
}

impl ErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DirectoryMissing => "directory-missing",
            Self::EmailNotVerified => "email-not-verified",
        }
    }
}

/// Form fields an error can target so clients highlight the exact field to fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
#[serde(rename_all = "camelCase")]
pub enum ErrorField {
    Name,
    Description,
    SessionName,
    Tool,
    RootDir,
    Conversation,
    Branch,
    Instructions,
    Model,
    ContextWindow,
    ReasoningEffort,
    Mode,
    McpServers,
    Args,
    Env,
    Proxy,
    Provider,
}

impl ErrorField {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Description => "description",
            Self::SessionName => "sessionName",
            Self::Tool => "tool",
            Self::RootDir => "rootDir",
            Self::Conversation => "conversation",
            Self::Branch => "branch",
            Self::Instructions => "instructions",
            Self::Model => "model",
            Self::ContextWindow => "contextWindow",
            Self::ReasoningEffort => "reasoningEffort",
            Self::Mode => "mode",
            Self::McpServers => "mcpServers",
            Self::Args => "args",
            Self::Env => "env",
            Self::Proxy => "proxy",
            Self::Provider => "provider",
        }
    }
}

/// Extra structured details carried across every HTTP / WS / machine hop alongside `message`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-export", derive(ts_rs::TS))]
#[cfg_attr(feature = "ts-export", ts(export))]
pub struct ErrorDetails {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<ErrorCode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<ErrorField>,
}

impl ErrorDetails {
    pub fn is_empty(&self) -> bool {
        self.code.is_none() && self.field.is_none()
    }
}

/// Domain validation error with optional HTTP status hint and structured `ErrorDetails`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    pub message: String,
    pub details: ErrorDetails,
}

impl ValidationError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), details: ErrorDetails::default() }
    }

    pub fn field(field: ErrorField, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            details: ErrorDetails { code: None, field: Some(field) },
        }
    }

    pub fn code(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            details: ErrorDetails { code: Some(code), field: None },
        }
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ValidationError {}
