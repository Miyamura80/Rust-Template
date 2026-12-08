//! [`EnhancedTool`]: what an enhancer gets. Runs the pure command, reports
//! client capabilities, asks the user for input, and collects the extra MCP
//! content (app reference, text blocks) for the result.

use engine::{AppContext, CommandError, CommandRegistry, CommandSchema, Ctx, Identity};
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

pub struct EnhancedTool {
    pub schema: CommandSchema,
    /// The tool arguments as received (an object, or `Null` for none).
    pub input: Value,
    caps: Arc<AppContext>,
    registry: Arc<CommandRegistry>,
    identity: Option<Identity>,
    request_id: String,
    peer: Peer<RoleServer>,
    can_elicit: bool,
    /// Output of the last successful [`call`](Self::call); cleared on entry.
    pub(crate) call_result: Option<Value>,
    /// The last [`call`](Self::call) failed (its error is the command's own).
    pub(crate) call_failed: bool,
    pub(crate) app_uri: Option<String>,
    pub(crate) extra_content: Vec<ContentBlock>,
}

impl EnhancedTool {
    pub(crate) fn new(
        schema: CommandSchema,
        input: Value,
        caps: Arc<AppContext>,
        registry: Arc<CommandRegistry>,
        identity: Option<Identity>,
        request_id: String,
        context: &RequestContext<RoleServer>,
    ) -> Self {
        let over_http = context.extensions.get::<http::request::Parts>().is_some();
        Self {
            schema,
            input,
            caps,
            registry,
            identity,
            request_id,
            peer: context.peer.clone(),
            can_elicit: client_can_elicit(context, over_http),
            call_result: None,
            call_failed: false,
            app_uri: None,
            extra_content: Vec::new(),
        }
    }

    /// Run the pure command with [`input`](Self::input).
    pub async fn call(&mut self) -> Result<Value, CommandError> {
        self.call_with(self.input.clone()).await
    }

    /// Run the pure command with other arguments (never mutate `input`).
    pub async fn call_with(&mut self, input: Value) -> Result<Value, CommandError> {
        // Reset first: a stale result must not make this failure look like
        // success to the crash fallback.
        self.call_result = None;
        self.call_failed = false;
        let cx = Ctx::new(&self.caps)
            .with_request_id(self.request_id.clone())
            .with_identity(self.identity.clone());
        match self.registry.call(&self.schema.name, input, &cx).await {
            Ok(v) => {
                self.call_result = Some(v.clone());
                Ok(v)
            }
            Err(e) => {
                self.call_failed = true;
                Err(e)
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

    /// No standard capability says a host renders apps, so this defaults to
    /// true; `MCP_DISABLE_APPS=1` forces it off for a misbehaving host.
    pub fn can_show_app(&self) -> bool {
        std::env::var_os("MCP_DISABLE_APPS").is_none_or(|v| v.is_empty())
    }

    /// Attach a `ui://` app to this result (`_meta.ui.resourceUri`).
    pub fn send_app(&mut self, uri: &str) {
        self.app_uri = Some(uri.to_string());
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
