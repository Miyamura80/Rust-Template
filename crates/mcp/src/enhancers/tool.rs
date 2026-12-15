//! [`EnhancedTool`]: what an enhancer gets. Runs the pure command, reports
//! client capabilities, asks the user for input, and collects the extra MCP
//! content (app reference, text blocks) for the result.

use engine::{AppContext, CommandError, CommandRegistry, CommandSchema, Ctx, Identity, Surface};
use rmcp::model::{ContentBlock, ProtocolVersion};
use rmcp::service::{ElicitationError, ElicitationSafe, Peer, RequestContext};
use rmcp::RoleServer;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::sync::Arc;

/// The user's answer to [`EnhancedTool::elicit`].
#[derive(Debug)]
pub enum Elicited<T> {
    Accepted(T),
    Declined,
    Cancelled,
}

/// What the pure command did during this call, as the crash fallback needs it.
#[derive(Debug, Default)]
enum CallState {
    #[default]
    NotCalled,
    Done(Value),
    /// The command's own error was returned to the enhancer.
    Failed,
}

/// How [`McpServer`](crate::McpServer) answers after an enhancer failed.
pub(crate) enum Recovery {
    /// This is the result (the command's own error, or its completed output).
    Answer(Result<Value, CommandError>),
    /// The command never ran and is read-only: run it headless.
    RerunHeadless,
}

pub struct EnhancedTool {
    pub schema: CommandSchema,
    /// The tool arguments as received (an object, or `Null` for none).
    pub input: Value,
    caps: Arc<AppContext>,
    registry: Arc<CommandRegistry>,
    request_id: String,
    identity: Option<Identity>,
    peer: Peer<RoleServer>,
    can_elicit: bool,
    apps_enabled: bool,
    state: CallState,
    pub(crate) app_uri: Option<String>,
    pub(crate) extra_content: Vec<ContentBlock>,
}

impl EnhancedTool {
    /// `cx` is the request's own context: the command runs with its id and
    /// identity.
    pub(crate) fn new(
        server: &crate::McpServer,
        schema: &CommandSchema,
        input: Value,
        cx: &Ctx<'_>,
        context: &RequestContext<RoleServer>,
    ) -> Self {
        let over_http = context.extensions.get::<http::request::Parts>().is_some();
        Self {
            schema: schema.clone(),
            input,
            caps: server.caps.clone(),
            registry: server.registry.clone(),
            request_id: cx.request_id.clone(),
            identity: cx.identity.clone(),
            peer: context.peer.clone(),
            can_elicit: client_can_elicit(context, over_http),
            apps_enabled: server.options.apps,
            state: CallState::NotCalled,
            app_uri: None,
            extra_content: Vec::new(),
        }
    }

    /// Run the pure command with [`input`](Self::input). The result is kept
    /// so the crash fallback can answer with it instead of running it twice.
    pub async fn call(&mut self) -> Result<Value, CommandError> {
        // A second call returns the first success: never run a command twice.
        if let CallState::Done(v) = &self.state {
            return Ok(v.clone());
        }
        let cx = Ctx::new(&self.caps)
            .with_request_id(self.request_id.clone())
            .with_identity(self.identity.clone());
        let result = self
            .registry
            .call(Surface::Mcp, &self.schema.name, self.input.clone(), &cx)
            .await;
        self.state = match &result {
            Ok(v) => CallState::Done(v.clone()),
            Err(_) => CallState::Failed,
        };
        result
    }

    /// The enhancer failed with `err`. A failure of the command itself is the
    /// answer; a completed output is reused; a command that never ran is
    /// re-run headless only when that is safe (read-only, and not the
    /// caller's mistake). A mutating command never runs twice.
    pub(crate) fn recover(&mut self, err: CommandError) -> Recovery {
        match std::mem::take(&mut self.state) {
            CallState::Failed => Recovery::Answer(Err(err)),
            CallState::Done(v) => {
                tracing::warn!(tool = %self.schema.name, error = %err, "enhancer failed after the call; using its result");
                Recovery::Answer(Ok(v))
            }
            CallState::NotCalled if self.schema.mutating || err.is_client_error() => {
                Recovery::Answer(Err(err))
            }
            CallState::NotCalled => {
                tracing::warn!(tool = %self.schema.name, error = %err, "enhancer failed; running headless");
                self.app_uri = None;
                self.extra_content.clear();
                Recovery::RerunHeadless
            }
        }
    }

    /// True only when an in-band `elicitation/create` can complete: the
    /// client declared elicitation, the protocol predates 2026-07-28 (which
    /// removed server-to-client requests) and the transport has a
    /// back-channel. The HTTP mount answers in JSON-response mode, so this is
    /// stdio-only today. Never attempt-when-unknown.
    pub fn can_elicit(&self) -> bool {
        self.can_elicit
    }

    /// Ask the user for a flat, primitive-only form (`T` needs
    /// `rmcp::elicit_safe!(T)`). Check [`can_elicit`](Self::can_elicit) first.
    pub async fn elicit<T>(&self, message: &str) -> Result<Elicited<T>, CommandError>
    where
        T: ElicitationSafe + DeserializeOwned,
    {
        match self.peer.elicit::<T>(message).await {
            Ok(Some(v)) => Ok(Elicited::Accepted(v)),
            Ok(None) | Err(ElicitationError::NoContent) => Ok(Elicited::Cancelled),
            Err(ElicitationError::UserDeclined) => Ok(Elicited::Declined),
            Err(ElicitationError::UserCancelled) => Ok(Elicited::Cancelled),
            Err(e) => Err(CommandError::internal("elicitation", e)),
        }
    }

    /// No standard capability says a host renders apps, so this is true
    /// unless `mcp.disable_apps` is set for a misbehaving host.
    pub fn can_show_app(&self) -> bool {
        self.apps_enabled
    }

    /// Attach a `ui://` app to this result (`_meta.ui.resourceUri`).
    /// Ignored when apps are disabled, so `mcp.disable_apps` holds even for an
    /// enhancer that skips [`Self::can_show_app`].
    pub fn send_app(&mut self, uri: &str) {
        if self.apps_enabled {
            self.app_uri = Some(uri.to_string());
        }
    }

    /// Add a text block after the structured output's own text block.
    pub fn add_text(&mut self, text: impl Into<String>) {
        self.extra_content.push(ContentBlock::text(text));
    }
}

fn client_can_elicit(context: &RequestContext<RoleServer>, over_http: bool) -> bool {
    let declared = context
        .client_capabilities()
        .is_some_and(|c| c.elicitation.is_some());
    let legacy = context
        .protocol_version()
        .is_some_and(|v| v < ProtocolVersion::V_2026_07_28);
    declared && legacy && !over_http
}
