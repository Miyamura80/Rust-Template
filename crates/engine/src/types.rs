//! Shared wire types: the stable error codes every transport maps onto its own
//! status space (HTTP status, MCP `isError` result, CLI exit code).

use serde::{Deserialize, Serialize};

/// Machine-readable error code carried in every error body, whatever the
/// transport. Stable across releases: clients may branch on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidInput,
    NotFound,
    Unauthorized,
    PermissionDenied,
    Conflict,
    Unsupported,
    Unimplemented,
    DependencyMissing,
    NetworkError,
    IoError,
    Timeout,
    InternalError,
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = serde_json::to_value(self)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(|| format!("{self:?}"));
        f.write_str(&s)
    }
}

/// A fresh, unique id for one invocation (surfaced as `x-run-id`).
pub fn new_run_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_code_displays_as_wire_name() {
        assert_eq!(ErrorCode::InvalidInput.to_string(), "INVALID_INPUT");
        assert_eq!(ErrorCode::NotFound.to_string(), "NOT_FOUND");
    }

    #[test]
    fn run_ids_are_unique() {
        assert_ne!(new_run_id(), new_run_id());
    }
}
