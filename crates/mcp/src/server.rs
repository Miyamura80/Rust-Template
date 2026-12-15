//! [`McpServer`]: the `rmcp` `ServerHandler` over the engine registry.
//!
//! Tools are generated from the registry: every command whose
//! `expose().mcp` is true becomes a tool, so adding a command needs no MCP
//! code (MCP-Template's "(MCP) Nothing - auto-registers" step).

use crate::enhancers::{self, EnhancedTool, Enhancer, Recovery, APPS_EXTENSION, APP_MIME_TYPE};
use crate::tools::{to_result, to_tool};
use engine::{AppContext, CommandRegistry, CommandSchema, Ctx, Identity, Risk, Surface};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ExtensionCapabilities, Implementation,
    ListResourcesResult, ListToolsResult, PaginatedRequestParams, ReadResourceRequestParams,
    ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, ServerCapabilities,
    ServerConfig, Tool,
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
    /// Use registered enhancers (`mcp.disable_enhancers` turns them off).
    pub enhancers: bool,
    /// Let enhancers attach `ui://` apps (`mcp.disable_apps` turns them off).
    pub apps: bool,
}

impl Default for McpOptions {
    fn default() -> Self {
        Self {
            name: "appctl".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            instructions: None,
            enhancers: true,
            apps: true,
        }
    }
}

/// One handler instance per MCP session (cheap: everything is behind `Arc`).
#[derive(Clone)]
pub struct McpServer {
    pub(crate) caps: Arc<AppContext>,
    pub(crate) registry: Arc<CommandRegistry>,
    pub(crate) options: Arc<McpOptions>,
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
    fn visible<'s>(
        &'s self,
        context: &RequestContext<RoleServer>,
    ) -> impl Iterator<Item = &'s CommandSchema> {
        let hide_dangerous = http_parts(context)
            .and_then(|p| p.uri.query())
            .is_some_and(|q| q.split('&').any(|kv| kv == "dangerous_tools=false"));
        self.registry
            .visible(Surface::Mcp)
            .filter(move |s| !(hide_dangerous && s.risk == Risk::Dangerous))
    }

    /// The enhancer for `tool`, unless enhancers are switched off.
    fn enhancer(&self, tool: &str) -> Option<&'static dyn Enhancer> {
        self.options
            .enhancers
            .then(|| enhancers::find(tool))
            .flatten()
    }

    /// `to_tool` plus the enhancer's app declaration (`_meta.ui.resourceUri`).
    fn tool_def(&self, schema: &CommandSchema) -> Tool {
        let mut tool = to_tool(schema);
        let app = self.enhancer(&schema.name).and_then(|e| e.app_uri());
        if let Some(uri) = app.filter(|_| self.options.apps) {
            tool.meta = Some(enhancers::app_meta(uri));
        }
        tool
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

/// Add the enhancer's app reference and extra content to a result.
fn decorate(mut result: CallToolResult, tool: EnhancedTool) -> CallToolResult {
    if result.is_error != Some(true) {
        result.content.extend(tool.extra_content);
        if let Some(uri) = tool.app_uri {
            result.meta = Some(enhancers::app_meta(&uri));
        }
    }
    result
}

impl ServerHandler for McpServer {
    fn get_info(&self) -> ServerConfig {
        let mut capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_resources()
            .build();
        let mut ext = ExtensionCapabilities::new();
        let mut apps = rmcp::model::JsonObject::new();
        apps.insert("mimeTypes".into(), serde_json::json!([APP_MIME_TYPE]));
        ext.insert(APPS_EXTENSION.into(), apps);
        capabilities.extensions = Some(ext);
        let mut info = ServerConfig::new(capabilities).with_server_info(Implementation::new(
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
        let tools = self.visible(&context).map(|s| self.tool_def(s)).collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.registry
            .lookup(Surface::Mcp, name)
            .ok()
            .map(|s| self.tool_def(s))
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, McpError> {
        let resources = enhancers::apps()
            .into_iter()
            .map(|a| {
                let mut r = Resource::new(a.uri, a.name).with_description(a.description);
                r.mime_type = Some(APP_MIME_TYPE.into());
                r
            })
            .collect();
        Ok(ListResourcesResult::with_all_items(resources))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, McpError> {
        let Some(app) = enhancers::app(&request.uri) else {
            return Err(McpError::resource_not_found(
                format!("unknown resource: {}", request.uri),
                None,
            ));
        };
        let mut contents = ResourceContents::text(app.html, app.uri);
        if let ResourceContents::TextResourceContents { mime_type, .. } = &mut contents {
            *mime_type = Some(APP_MIME_TYPE.into());
        }
        Ok(ReadResourceResult::new(vec![contents]).into())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let name = request.name.as_ref();
        let Some(schema) = self.visible(&context).find(|s| s.name == name) else {
            return Err(McpError::invalid_params(
                format!("unknown tool: {name}"),
                None,
            ));
        };
        let args = request.arguments.map(Value::Object).unwrap_or(Value::Null);
        let cx = Ctx::new(&self.caps).with_identity(identity(&context));
        tracing::info!(tool = name, run_id = %cx.request_id, "mcp tools/call");
        let headless = |args| self.registry.call(Surface::Mcp, name, args, &cx);
        let Some(enhancer) = self.enhancer(name) else {
            return Ok(to_result(headless(args).await).into());
        };
        let mut tool = EnhancedTool::new(self, schema, args.clone(), &cx, &context);
        let result = match enhancer.run(&mut tool).await {
            Ok(v) => Ok(v),
            Err(e) => match tool.recover(e) {
                Recovery::Answer(r) => r,
                Recovery::RerunHeadless => headless(args).await,
            },
        };
        Ok(decorate(to_result(result), tool).into())
    }
}
