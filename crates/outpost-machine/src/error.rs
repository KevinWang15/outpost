//! Unified machine service errors with HTTP status codes and actionable `ErrorDetails`.

use outpost_protocol::error::{ErrorCode, ErrorDetails, ErrorField, ValidationError};
use outpost_protocol::machine::RemoteError;
use std::fmt;

#[derive(Debug)]
pub struct MachineError {
    pub status: u16,
    pub message: String,
    pub details: ErrorDetails,
}

impl MachineError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self { status, message: message.into(), details: ErrorDetails::default() }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(404, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(409, message)
    }

    pub fn gone(message: impl Into<String>) -> Self {
        Self::new(410, message)
    }

    pub fn payload_too_large(message: impl Into<String>) -> Self {
        Self::new(413, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(500, message)
    }

    pub fn bad_gateway(message: impl Into<String>) -> Self {
        Self::new(502, message)
    }

    pub fn with_field(mut self, field: ErrorField) -> Self {
        self.details.field = Some(field);
        self
    }

    pub fn with_code(mut self, code: ErrorCode) -> Self {
        self.details.code = Some(code);
        self
    }

    pub fn to_remote_error(&self) -> RemoteError {
        RemoteError {
            message: self.message.clone(),
            status: self.status,
            details: self.details.clone(),
        }
    }
}

impl fmt::Display for MachineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MachineError {}

impl From<ValidationError> for MachineError {
    fn from(err: ValidationError) -> Self {
        Self { status: 400, message: err.message, details: err.details }
    }
}

impl From<rusqlite::Error> for MachineError {
    fn from(err: rusqlite::Error) -> Self {
        Self::internal(format!("Database error: {err}"))
    }
}

impl From<std::io::Error> for MachineError {
    fn from(err: std::io::Error) -> Self {
        Self::internal(err.to_string())
    }
}

impl From<serde_json::Error> for MachineError {
    fn from(err: serde_json::Error) -> Self {
        Self::internal(format!("JSON serialization error: {err}"))
    }
}

pub type MachineResult<T> = Result<T, MachineError>;
