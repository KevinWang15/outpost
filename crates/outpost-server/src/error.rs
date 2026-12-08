//! Unified server errors with structured `ErrorDetails` and Hosted-mode 5xx redaction.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use outpost_protocol::error::{ErrorCode, ErrorDetails, ErrorField, ValidationError};
use outpost_protocol::machine::RemoteError;
use outpost_protocol::target::DeploymentMode;
use serde_json::{json, Map, Value};
use std::fmt;

#[derive(Debug, Clone)]
pub struct ServerError {
    pub status: StatusCode,
    pub message: String,
    pub public_message: Option<String>,
    pub details: ErrorDetails,
    pub service_required: bool,
}

pub type ServerResult<T> = Result<T, ServerError>;

impl ServerError {
    pub fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
            public_message: None,
            details: ErrorDetails::default(),
            service_required: false,
        }
    }

    pub fn from_status(status_code: u16, message: impl Into<String>) -> Self {
        let status = StatusCode::from_u16(status_code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        Self::new(status, message)
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, message)
    }

    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }

    pub fn gone(message: impl Into<String>) -> Self {
        Self::new(StatusCode::GONE, message)
    }

    pub fn payload_too_large(message: impl Into<String>) -> Self {
        Self::new(StatusCode::PAYLOAD_TOO_LARGE, message)
    }

    pub fn unsupported_media_type(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, message)
    }

    pub fn too_many_requests(message: impl Into<String>) -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, message)
    }

    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::from_status(499, message)
    }

    pub fn bad_gateway(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, message)
    }

    pub fn service_unavailable(message: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, message)
    }

    pub fn gateway_timeout(message: impl Into<String>) -> Self {
        Self::new(StatusCode::GATEWAY_TIMEOUT, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }

    pub fn machine_connection(
        public_message: impl Into<String>,
        status: StatusCode,
        detail: impl Into<String>,
        service_required: bool,
    ) -> Self {
        Self {
            status,
            message: detail.into(),
            public_message: Some(public_message.into()),
            details: ErrorDetails::default(),
            service_required,
        }
    }

    pub fn with_code(mut self, code: ErrorCode) -> Self {
        self.details.code = Some(code);
        self
    }

    pub fn with_field(mut self, field: ErrorField) -> Self {
        self.details.field = Some(field);
        self
    }

    pub fn with_details(mut self, details: ErrorDetails) -> Self {
        self.details = details;
        self
    }

    pub fn from_remote(err: RemoteError) -> Self {
        let status = StatusCode::from_u16(err.status).unwrap_or(StatusCode::BAD_GATEWAY);
        Self {
            status,
            message: err.message,
            public_message: None,
            details: err.details,
            service_required: false,
        }
    }

    /// Format response body respecting Hosted-mode 5xx redaction while keeping
    /// safe `public_message` and structured `ErrorDetails`.
    pub fn into_response_for_mode(self, mode: DeploymentMode) -> Response {
        let status_u16 = self.status.as_u16();
        if status_u16 >= 500 {
            tracing::error!(status = status_u16, error = %self.message, "server error");
        }
        let message = if mode == DeploymentMode::Hosted && status_u16 >= 500 {
            self.public_message
                .unwrap_or_else(|| "Something went wrong. Please try again later.".to_owned())
        } else {
            self.message
        };
        let mut obj = Map::new();
        obj.insert("message".into(), Value::String(message));
        if let Some(code) = self.details.code
            && let Ok(v) = serde_json::to_value(code)
        {
            obj.insert("code".into(), v);
        }
        if let Some(field) = self.details.field
            && let Ok(v) = serde_json::to_value(field)
        {
            obj.insert("field".into(), v);
        }
        (self.status, Json(Value::Object(obj))).into_response()
    }
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ServerError {}

impl From<ValidationError> for ServerError {
    fn from(value: ValidationError) -> Self {
        Self::bad_request(value.message).with_details(value.details)
    }
}

impl From<std::io::Error> for ServerError {
    fn from(value: std::io::Error) -> Self {
        Self::internal(value.to_string())
    }
}

impl From<rusqlite::Error> for ServerError {
    fn from(value: rusqlite::Error) -> Self {
        Self::internal(value.to_string())
    }
}

impl From<serde_json::Error> for ServerError {
    fn from(value: serde_json::Error) -> Self {
        Self::bad_request(format!("Invalid JSON: {value}"))
    }
}

impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        let mut obj = Map::new();
        obj.insert("message".into(), Value::String(self.message));
        if let Some(code) = self.details.code
            && let Ok(v) = serde_json::to_value(code)
        {
            obj.insert("code".into(), v);
        }
        if let Some(field) = self.details.field
            && let Ok(v) = serde_json::to_value(field)
        {
            obj.insert("field".into(), v);
        }
        (self.status, Json(json!(obj))).into_response()
    }
}
