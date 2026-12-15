//! [`CommandError`]: the one error type every command returns.
//!
//! Transports never see a command's internals, only this enum. Its `Display`
//! text is **model-facing** on MCP and **client-facing** on HTTP, so variants
//! must carry first-party text: say what went wrong and what to do next, and
//! never interpolate a third-party error's text (a database, HTTP client or
//! parser error may carry URLs, paths, DSNs or response bodies). Log the
//! underlying error with `tracing` and return a short message instead; the
//! [`CommandError::internal`] helper does exactly that.

use serde::Serialize;

/// Machine-readable error code carried in every error body, whatever the
/// transport (HTTP status, MCP `isError` result, CLI exit code). Stable across
/// releases: clients may branch on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidInput,
    NotFound,
    Unauthorized,
    PermissionDenied,
    Conflict,
    DependencyMissing,
    NetworkError,
    Timeout,
    InternalError,
}

impl ErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            ErrorCode::InvalidInput => "INVALID_INPUT",
            ErrorCode::NotFound => "NOT_FOUND",
            ErrorCode::Unauthorized => "UNAUTHORIZED",
            ErrorCode::PermissionDenied => "PERMISSION_DENIED",
            ErrorCode::Conflict => "CONFLICT",
            ErrorCode::DependencyMissing => "DEPENDENCY_MISSING",
            ErrorCode::NetworkError => "NETWORK_ERROR",
            ErrorCode::Timeout => "TIMEOUT",
            ErrorCode::InternalError => "INTERNAL_ERROR",
        }
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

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
            CommandError::DependencyMissing(_) => ErrorCode::DependencyMissing,
            CommandError::NetworkError(_) => ErrorCode::NetworkError,
            CommandError::Timeout => ErrorCode::Timeout,
            CommandError::Internal(_) => ErrorCode::InternalError,
        }
    }

    /// True when running the same request again right away would fail too:
    /// bad input, unknown target, missing auth, or a dependency that is not
    /// configured or is down for now (a later retry may then succeed). The
    /// MCP enhancer uses it to return the error instead of re-running the
    /// tool headless. Says nothing about side effects: use
    /// `Command::validate` to reject input before anything happens.
    pub fn is_client_error(&self) -> bool {
        matches!(
            self,
            CommandError::InvalidInput(_)
                | CommandError::NotFound(_)
                | CommandError::Unauthorized(_)
                | CommandError::PermissionDenied(_)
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
    fn error_code_displays_as_wire_name() {
        assert_eq!(ErrorCode::InvalidInput.to_string(), "INVALID_INPUT");
        // `as_str` and serde must agree: both reach clients.
        assert_eq!(
            serde_json::to_value(ErrorCode::DependencyMissing).unwrap(),
            "DEPENDENCY_MISSING"
        );
    }

    #[test]
    fn client_errors_are_classified() {
        assert!(CommandError::InvalidInput("x".into()).is_client_error());
        assert!(!CommandError::Internal("x".into()).is_client_error());
        assert!(!CommandError::Timeout.is_client_error());
    }
}
