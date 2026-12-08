//! [`CommandError`]: the one error type every command returns.
//!
//! Transports never see a command's internals, only this enum. Its `Display`
//! text is **model-facing** on MCP and **client-facing** on HTTP, so variants
//! must carry first-party text: say what went wrong and what to do next, and
//! never interpolate a third-party error's text (a database, HTTP client or
//! parser error may carry URLs, paths, DSNs or response bodies). Log the
//! underlying error with `tracing` and return a short message instead; the
//! [`CommandError::internal`] helper does exactly that.

use crate::types::ErrorCode;

#[derive(Debug, thiserror::Error)]
pub enum CommandError {
    /// The caller's mistake; raised before any side effect, so a retry with
    /// corrected input is safe (HTTP 400, idempotency claim released).
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("unimplemented: {0}")]
    Unimplemented(String),
    /// A required dependency (API key, database, external service) is not
    /// configured. The message should name the config key to set.
    #[error("dependency missing: {0}")]
    DependencyMissing(String),
    #[error("network error: {0}")]
    NetworkError(String),
    #[error("timeout")]
    Timeout,
    #[error("internal error: {0}")]
    Internal(String),
}

impl CommandError {
    pub fn error_code(&self) -> ErrorCode {
        match self {
            CommandError::InvalidInput(_) => ErrorCode::InvalidInput,
            CommandError::NotFound(_) => ErrorCode::NotFound,
            CommandError::Unauthorized(_) => ErrorCode::Unauthorized,
            CommandError::PermissionDenied(_) => ErrorCode::PermissionDenied,
            CommandError::Conflict(_) => ErrorCode::Conflict,
            CommandError::Unsupported(_) => ErrorCode::Unsupported,
            CommandError::Unimplemented(_) => ErrorCode::Unimplemented,
            CommandError::DependencyMissing(_) => ErrorCode::DependencyMissing,
            CommandError::NetworkError(_) => ErrorCode::NetworkError,
            CommandError::Timeout => ErrorCode::Timeout,
            CommandError::Internal(_) => ErrorCode::InternalError,
        }
    }

    /// True when the failure happened before any side effect, so the
    /// idempotency layer may release its claim and let the caller retry.
    pub fn is_client_error(&self) -> bool {
        matches!(
            self,
            CommandError::InvalidInput(_)
                | CommandError::NotFound(_)
                | CommandError::Unauthorized(_)
                | CommandError::PermissionDenied(_)
                | CommandError::Unsupported(_)
                | CommandError::DependencyMissing(_)
        )
    }

    /// Log `err` in full and return a generic internal error whose text is
    /// safe to show a client or a model.
    pub fn internal(context: &str, err: impl std::fmt::Display) -> Self {
        tracing::error!(error = %err, "{context}");
        CommandError::Internal(context.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_hides_the_underlying_error_text() {
        let e = CommandError::internal("saving the record failed", "postgres://user:pw@db");
        assert_eq!(e.to_string(), "internal error: saving the record failed");
        assert_eq!(e.error_code(), ErrorCode::InternalError);
    }

    #[test]
    fn client_errors_are_classified() {
        assert!(CommandError::InvalidInput("x".into()).is_client_error());
        assert!(!CommandError::Internal("x".into()).is_client_error());
        assert!(!CommandError::Timeout.is_client_error());
    }
}
