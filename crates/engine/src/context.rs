//! Application context: shared capabilities plus per-request state.
//!
//! Two layers:
//! - [`AppContext`] holds the shared capabilities (database, LLM client). It
//!   is built once at process start and shared (behind an `Arc` in the HTTP
//!   server's state).
//! - [`Ctx`] is built **per request/invocation**. It borrows the shared
//!   capabilities and carries request-scoped data: `request_id` and the
//!   caller's `identity` (set by the auth layer).
//!
//! Configuration is read through [`app_config::get_config`], the same way
//! MCP-Template services read `global_config`.

use crate::db::{Db, DbError};
use crate::error::CommandError;
use crate::llm::{LlmClient, LlmOps};
use serde::Serialize;
use std::sync::Arc;

/// Shared capabilities. [`AppContext::default`] has none (no database), which
/// suits pure commands and tests; [`AppContext::from_config`] wires the real
/// ones; the `with_*` builders inject fakes.
#[derive(Default)]
pub struct AppContext {
    db: Option<Db>,
    llm: Option<Arc<dyn LlmOps>>,
}

impl AppContext {
    /// Connect everything `cfg` configures. Fails only when a configured
    /// dependency is unreachable; an unset one is simply absent.
    pub async fn from_config(cfg: &app_config::AppConfig) -> Result<Self, DbError> {
        let mut caps = Self::default().with_llm(Arc::new(LlmClient::from_config(cfg)));
        if let Some(url) = cfg.database.url() {
            caps.db = Some(Db::connect(url, cfg.database.max_connections).await?);
        }
        Ok(caps)
    }

    pub fn with_db(mut self, db: Db) -> Self {
        self.db = Some(db);
        self
    }

    pub fn db(&self) -> Option<&Db> {
        self.db.as_ref()
    }

    /// Inject an LLM (the real [`LlmClient`] or a `FakeLlm`).
    pub fn with_llm(mut self, llm: Arc<dyn LlmOps>) -> Self {
        self.llm = Some(llm);
        self
    }

    pub fn llm(&self) -> Option<&dyn LlmOps> {
        self.llm.as_deref()
    }
}

/// The subject used when no identity is present.
pub const ANONYMOUS: &str = "anonymous";

/// A fresh, unique id for one invocation (surfaced as `x-run-id`).
pub fn new_run_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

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
    /// The authenticated caller, if any.
    pub identity: Option<Identity>,
    caps: &'a AppContext,
}

impl<'a> Ctx<'a> {
    /// Build a per-request context over shared capabilities with a fresh id.
    pub fn new(caps: &'a AppContext) -> Self {
        Self {
            request_id: new_run_id(),
            identity: None,
            caps,
        }
    }

    /// Use a caller-supplied request id (an inbound `x-run-id` header).
    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        self.request_id = request_id.into();
        self
    }

    pub fn with_identity(mut self, identity: Option<Identity>) -> Self {
        self.identity = identity;
        self
    }

    /// The principal data is owned by: the identity's subject, or
    /// [`ANONYMOUS`] when auth is off (CLI, local dev).
    pub fn subject(&self) -> &str {
        self.identity
            .as_ref()
            .map_or(ANONYMOUS, |i| i.subject.as_str())
    }

    /// The shared capability bundle.
    pub fn caps(&self) -> &AppContext {
        self.caps
    }

    /// The database, or a `DependencyMissing` error naming the config key.
    pub fn db(&self) -> Result<&Db, CommandError> {
        self.caps.db().ok_or_else(|| {
            CommandError::DependencyMissing(
                "no database is configured; set database.url (APP__DATABASE__URL)".into(),
            )
        })
    }

    /// The LLM capability, or `DependencyMissing` when none is wired (a
    /// bare `AppContext::default()`).
    pub fn llm(&self) -> Result<&dyn LlmOps, CommandError> {
        self.caps
            .llm()
            .ok_or_else(|| CommandError::DependencyMissing("no LLM client is configured".into()))
    }
}
