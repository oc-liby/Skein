//! Unified error model shared by IPC responses, the CLI, and the GUI.

use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::RequestId;

pub type SkeinResult<T> = Result<T, SkeinError>;

/// Stable machine-readable error codes. Names are part of the public CLI/IPC
/// contract and must not be renamed without a major API version bump.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    InvalidRequest,
    MethodNotFound,
    ValidationFailed,
    Unauthorized,
    AuthFailed,
    PermissionDenied,
    ProtocolUnsupported,
    NotFound,
    Conflict,
    IdempotencyConflict,
    CredentialNotFound,
    OperationNotCancellable,
    Timeout,
    Cancelled,
    RateLimited,
    Unavailable,
    HostKeyUnknown,
    HostKeyMismatch,
    IntegrityMismatch,
    Internal,
}

impl ErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::MethodNotFound => "method_not_found",
            Self::ValidationFailed => "validation_failed",
            Self::Unauthorized => "unauthorized",
            Self::AuthFailed => "auth_failed",
            Self::PermissionDenied => "permission_denied",
            Self::ProtocolUnsupported => "protocol_unsupported",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::IdempotencyConflict => "idempotency_conflict",
            Self::CredentialNotFound => "credential_not_found",
            Self::OperationNotCancellable => "operation_not_cancellable",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::RateLimited => "rate_limited",
            Self::Unavailable => "unavailable",
            Self::HostKeyUnknown => "host_key_unknown",
            Self::HostKeyMismatch => "host_key_mismatch",
            Self::IntegrityMismatch => "integrity_mismatch",
            Self::Internal => "internal",
        }
    }

    /// CLI process exit code, stable for shell/AI automation.
    pub const fn exit_code(self) -> i32 {
        match self {
            Self::InvalidRequest | Self::MethodNotFound | Self::ValidationFailed => 2,
            Self::NotFound | Self::CredentialNotFound => 3,
            Self::Unauthorized
            | Self::AuthFailed
            | Self::PermissionDenied
            | Self::HostKeyUnknown
            | Self::HostKeyMismatch => 4,
            Self::Conflict
            | Self::IdempotencyConflict
            | Self::OperationNotCancellable
            | Self::IntegrityMismatch => 5,
            Self::Unavailable => 6,
            Self::Timeout => 7,
            Self::Cancelled => 8,
            Self::RateLimited => 9,
            Self::ProtocolUnsupported => 10,
            Self::Internal => 1,
        }
    }

    pub const fn default_retryable(self) -> bool {
        matches!(self, Self::Timeout | Self::Unavailable | Self::RateLimited)
    }

    pub fn parse(value: &str) -> Option<Self> {
        let code = match value {
            "invalid_request" => Self::InvalidRequest,
            "method_not_found" => Self::MethodNotFound,
            "validation_failed" => Self::ValidationFailed,
            "unauthorized" => Self::Unauthorized,
            "auth_failed" => Self::AuthFailed,
            "permission_denied" => Self::PermissionDenied,
            "protocol_unsupported" => Self::ProtocolUnsupported,
            "not_found" => Self::NotFound,
            "conflict" => Self::Conflict,
            "idempotency_conflict" => Self::IdempotencyConflict,
            "credential_not_found" => Self::CredentialNotFound,
            "operation_not_cancellable" => Self::OperationNotCancellable,
            "timeout" => Self::Timeout,
            "cancelled" => Self::Cancelled,
            "rate_limited" => Self::RateLimited,
            "unavailable" => Self::Unavailable,
            "host_key_unknown" => Self::HostKeyUnknown,
            "host_key_mismatch" => Self::HostKeyMismatch,
            "integrity_mismatch" => Self::IntegrityMismatch,
            "internal" => Self::Internal,
            _ => return None,
        };
        Some(code)
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Structured error payload. `message` is human-readable; automation should
/// branch on `code` and `retryable`, never on message text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkeinError {
    pub code: ErrorCode,
    pub message: String,
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<RequestId>,
}

impl SkeinError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            retryable: code.default_retryable(),
            details: None,
            request_id: None,
        }
    }

    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidRequest, message)
    }

    pub fn validation(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::ValidationFailed, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::NotFound, message)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Conflict, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Unavailable, message)
    }

    pub fn with_retryable(mut self, retryable: bool) -> Self {
        self.retryable = retryable;
        self
    }

    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }

    pub fn with_request_id(mut self, request_id: RequestId) -> Self {
        self.request_id = Some(request_id);
        self
    }
}

impl fmt::Display for SkeinError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for SkeinError {}

impl From<std::io::Error> for SkeinError {
    fn from(error: std::io::Error) -> Self {
        Self::new(ErrorCode::Unavailable, error.to_string()).with_retryable(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_are_stable_and_distinct_by_category() {
        assert_eq!(ErrorCode::ValidationFailed.exit_code(), 2);
        assert_eq!(ErrorCode::NotFound.exit_code(), 3);
        assert_eq!(ErrorCode::AuthFailed.exit_code(), 4);
        assert_eq!(ErrorCode::IdempotencyConflict.exit_code(), 5);
        assert_eq!(ErrorCode::Unavailable.exit_code(), 6);
        assert_eq!(ErrorCode::Timeout.exit_code(), 7);
    }

    #[test]
    fn error_json_uses_snake_case_codes() {
        let error = SkeinError::validation("name is required");
        let value = serde_json::to_value(&error).unwrap();
        assert_eq!(value["code"], "validation_failed");
        assert_eq!(value["retryable"], false);
    }
}
