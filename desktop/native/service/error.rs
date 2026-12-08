//! A failure the service reports: what happened, in words a person can act on,
//! and, when it came from a server or a form, the HTTP status, the form field it
//! names and its error code (`errorDetails` in shared/errors.ts).
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceError {
    pub message: String,
    pub status: Option<u16>,
    pub field: Option<String>,
    pub code: Option<String>,
}

impl ServiceError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), status: None, field: None, code: None }
    }
    pub fn with_status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }
    pub fn with_field(mut self, field: impl Into<String>) -> Self {
        self.field = Some(field.into());
        self
    }
    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = Some(code.into());
        self
    }
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ServiceError {}

impl From<std::io::Error> for ServiceError {
    fn from(error: std::io::Error) -> Self {
        Self::new(error.to_string())
    }
}

impl From<serde_json::Error> for ServiceError {
    fn from(error: serde_json::Error) -> Self {
        Self::new(error.to_string())
    }
}

impl From<anyhow::Error> for ServiceError {
    fn from(error: anyhow::Error) -> Self {
        Self::new(error.to_string())
    }
}

impl From<outpost_protocol::error::ValidationError> for ServiceError {
    fn from(error: outpost_protocol::error::ValidationError) -> Self {
        let mut out = Self::new(error.message).with_status(400);
        if let Some(field) = error.details.field {
            out = out.with_field(field.as_str());
        }
        if let Some(code) = error.details.code {
            out = out.with_code(code.as_str());
        }
        out
    }
}

pub type Result<T> = std::result::Result<T, ServiceError>;
