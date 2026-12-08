//! Application context: shared capabilities plus per-request state.
//!
//! Two layers:
//! - [`AppContext`] holds the shared capabilities (database, LLM client). It
//!   is built once at process start and shared (behind an `Arc` in the HTTP
//!   server's state).
//! - [`Ctx`] is built **per request/invocation**. It borrows the shared
//!   capabilities and carries request-scoped data: `request_id`, `deadline`
//!   and the caller's `identity` (set by the auth layer).
//!
//! Configuration is read through [`app_config::get_config`], the same way
//! MCP-Template services read `global_config`.

use crate::types::new_run_id;
use serde::Serialize;
use std::time::Instant;

/// Shared capabilities. [`AppContext::default`] wires the real ones; the
/// builder methods are the seam for injecting fakes in tests.
#[derive(Default)]
pub struct AppContext {}

/// Who is calling. Set by the transport's auth layer; `None` when auth is
/// disabled (local dev, the CLI).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Identity {
    /// Stable id of the principal (the API key's owner, an OAuth `sub`).
    pub subject: String,
    /// Granted scopes, e.g. `["tools:read", "tools:write"]`.
    pub scopes: Vec<String>,
}

/// Per-request context passed to every [`Command`](crate::commands::Command).
pub struct Ctx<'a> {
    /// Unique id for this invocation (the `x-run-id` HTTP header).
    pub request_id: String,
    /// Optional wall-clock deadline. Enforcement lives in the transport (tower
    /// timeout, CLI `--timeout`); long-running commands may consult it.
    pub deadline: Option<Instant>,
    /// The authenticated caller, if any.
    pub identity: Option<Identity>,
    caps: &'a AppContext,
}

impl<'a> Ctx<'a> {
    /// Build a per-request context over shared capabilities with a fresh id.
    pub fn new(caps: &'a AppContext) -> Self {
        Self {
            request_id: new_run_id(),
            deadline: None,
            identity: None,
            caps,
        }
    }

    /// Use a caller-supplied request id (an inbound `x-run-id` header).
    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = request_id.into();
        self
    }

    pub fn with_deadline(mut self, deadline: Instant) -> Self {
        self.deadline = Some(deadline);
        self
    }

    pub fn with_identity(mut self, identity: Option<Identity>) -> Self {
        self.identity = identity;
        self
    }

    /// The shared capability bundle.
    pub fn caps(&self) -> &AppContext {
        self.caps
    }
}
