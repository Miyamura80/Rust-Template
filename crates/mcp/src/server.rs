//! [`McpServer`]: the `rmcp` `ServerHandler` over the engine registry.
//!
//! Tools are generated from the registry: every command whose
//! `expose().mcp` is true becomes a tool, so adding a command needs no MCP
//! code (MCP-Template's "(MCP) Nothing - auto-registers" step).

use crate::tools::{to_result, to_tool};
use engine::{AppContext, CommandRegistry, CommandSchema, Ctx, Identity, Risk};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde_json::Value;
use std::sync::Arc;

/// Static server identity and behaviour, shared by every session.
#[derive(Debug, Clone)]
pub struct McpOptions {
    /// `serverInfo.name` (defaults to the binary name).
    pub name: String,
    pub version: String,
    /// Optional `instructions` sent to the client at initialization.
    pub instructions: Option<String>,
}

impl Default for McpOptions {
    fn default() -> Self {
        Self {
            name: "appctl".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            instructions: None,
        }
    }
}

/// One handler instance per MCP session (cheap: everything is behind `Arc`).
#[derive(Clone)]
pub struct McpServer {
    caps: Arc<AppContext>,
    registry: Arc<CommandRegistry>,
    options: Arc<McpOptions>,
}

impl McpServer {
    pub fn new(caps: Arc<AppContext>, registry: Arc<CommandRegistry>, options: McpOptions) -> Self {
        Self {
            caps,
            registry,
            options: Arc::new(options),
        }
    }

    /// The commands visible to this request. Over HTTP,
    /// `/mcp?dangerous_tools=false` hides `risk = dangerous` tools, so a host
    /// can connect a "safe" profile of the same server.
    fn visible(&self, context: &RequestContext<RoleServer>) -> Vec<CommandSchema> {
        let hide_dangerous = http_parts(context)
            .and_then(|p| p.uri.query())
            .is_some_and(|q| q.split('&').any(|kv| kv == "dangerous_tools=false"));
        self.registry
            .schemas()
            .into_iter()
            .filter(|s| s.expose.mcp)
            .filter(|s| !(hide_dangerous && s.risk == Risk::Dangerous))
            .collect()
    }
}

/// The HTTP request behind this MCP request, when served over streamable HTTP
/// (`None` over stdio).
fn http_parts(context: &RequestContext<RoleServer>) -> Option<&http::request::Parts> {
    context.extensions.get::<http::request::Parts>()
}

/// The caller identity the HTTP auth middleware attached, if any.
fn identity(context: &RequestContext<RoleServer>) -> Option<Identity> {
    http_parts(context).and_then(|p| p.extensions.get::<Identity>().cloned())
}

impl ServerHandler for McpServer {
    fn get_info(&self) -> ServerConfig {
        let mut info = ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                &self.options.name,
                &self.options.version,
            ));
        if let Some(i) = &self.options.instructions {
            info = info.with_instructions(i.clone());
        }
        info
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let tools = self.visible(&context).iter().map(to_tool).collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.registry
            .schema(name)
            .filter(|s| s.expose.mcp)
            .map(|s| to_tool(&s))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let name = request.name.as_ref();
        if !self.visible(&context).iter().any(|s| s.name == name) {
            return Err(McpError::invalid_params(
                format!("unknown tool: {name}"),
                None,
            ));
        }
        let args = request.arguments.map(Value::Object).unwrap_or(Value::Null);
        let cx = Ctx::new(&self.caps).with_identity(identity(&context));
        tracing::info!(tool = name, run_id = %cx.request_id, "mcp tools/call");
        let result = self.registry.call(name, args, &cx).await;
        Ok(to_result(result).into())
    }
}
