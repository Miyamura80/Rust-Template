//! [`McpServer`]: the `rmcp` `ServerHandler` over the engine registry.
//!
//! Tools are generated from the registry: every command whose
//! `expose().mcp` is true becomes a tool, so adding a command needs no MCP
//! code (MCP-Template's "(MCP) Nothing - auto-registers" step).

use crate::enhancers::{
    self, Channel, EnhancedTool, Enhancer, Recovery, Round, APPS_EXTENSION, APP_MIME_TYPE,
};
use crate::mrtr::{self, Mrtr, BAD_STATE, DEFAULT_STATE_TTL};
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
use std::time::Duration;

/// Static server identity and behaviour, shared by every session.
#[derive(Clone)]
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
    /// HMAC key (32+ bytes) sealing the 2026-07-28 `requestState` used to
    /// ask the user in rounds. `None` uses a random per-process key: a
    /// pending question then dies with a restart and cannot be answered on
    /// another replica. Set the same key on every replica to share them.
    pub request_state_key: Option<Vec<u8>>,
    /// How long the user has to answer a question asked in rounds.
    pub request_state_ttl: Duration,
}

impl std::fmt::Debug for McpOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpOptions")
            .field("name", &self.name)
            .field("version", &self.version)
            .field("instructions", &self.instructions)
            .field("enhancers", &self.enhancers)
            .field("apps", &self.apps)
            .field(
                "request_state_key",
                &self.request_state_key.as_ref().map(|_| "<redacted>"),
            )
            .field("request_state_ttl", &self.request_state_ttl)
            .finish()
    }
}

impl Default for McpOptions {
    fn default() -> Self {
        Self {
            name: "appctl".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            instructions: None,
            enhancers: true,
            apps: true,
            request_state_key: None,
            request_state_ttl: DEFAULT_STATE_TTL,
        }
    }
}

/// One handler instance per MCP session (cheap: everything is behind `Arc`).
#[derive(Clone)]
pub struct McpServer {
    pub(crate) caps: Arc<AppContext>,
    pub(crate) registry: Arc<CommandRegistry>,
    pub(crate) options: Arc<McpOptions>,
    /// `requestState` sealing and single-use bookkeeping, shared by sessions.
    mrtr: Arc<Mrtr>,
}

impl McpServer {
    pub fn new(caps: Arc<AppContext>, registry: Arc<CommandRegistry>, options: McpOptions) -> Self {
        // A shared key lets any replica open a state, but without a database
        // the single-use record is per process: the same final retry could
        // then run a mutating command once on each replica. So a shared key
        // needs the database; without one, keep states process-local.
        let key = match (&options.request_state_key, caps.db()) {
            (Some(_), None) => {
                tracing::error!(
                    "mcp request_state_key needs a database for single-use confirmations; \
                     using a per-process key instead"
                );
                None
            }
            (key, _) => key.as_deref(),
        };
        let mrtr = Mrtr::new(key, options.request_state_ttl);
        Self {
            caps,
            registry,
            options: Arc::new(options),
            mrtr: Arc::new(mrtr),
        }
    }

    /// How an enhanced call can ask the user. On 2026-07-28 that is rounds,
    /// after verifying any echoed `requestState`; before it, in band where
    /// there is a back-channel. A `requestState` that fails to verify is a
    /// protocol error, whatever the client's capabilities.
    fn channel(
        &self,
        context: &RequestContext<RoleServer>,
        tool: &str,
        args: &Value,
        subject: &str,
        request_state: Option<String>,
        responses: Option<rmcp::model::InputResponses>,
    ) -> Result<Channel, McpError> {
        if !enhancers::uses_rounds(context) {
            // A state only means something in rounds. Echoing one under an
            // older protocol must not turn a pending (or declined) question
            // into a headless run.
            if request_state.is_some() {
                return Err(McpError::invalid_params(BAD_STATE, None));
            }
            return Ok(enhancers::in_band_channel(context));
        }
        let binding = mrtr::binding(subject, tool, args);
        let state = match request_state {
            Some(sealed) => Some(
                self.mrtr
                    .open(&sealed, &binding)
                    .map_err(|()| McpError::invalid_params(BAD_STATE, None))?,
            ),
            None => None,
        };
        if !enhancers::declares_form_elicitation(context) {
            // A resumed call keeps its safeguards: dropping the capability
            // must not turn a confirmed (or declined) flow into a headless
            // run that skips the single-use claim.
            if state.is_some() {
                return Err(McpError::invalid_params(
                    "requestState needs the form elicitation capability it was issued under",
                    None,
                ));
            }
            return Ok(Channel::None);
        }
        Ok(Channel::Rounds(Box::new(Round::new(
            self.mrtr.clone(),
            binding,
            state,
            responses,
        ))))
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
        if let Some(e) = self.enhancer(&schema.name) {
            let mut input = (*tool.input_schema).clone();
            e.input_schema(&mut input);
            tool.input_schema = std::sync::Arc::new(input);
        }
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
        let channel = self.channel(
            &context,
            name,
            &args,
            cx.subject(),
            request.request_state,
            request.input_responses,
        )?;
        let mut tool = EnhancedTool::new(self, schema, args.clone(), &cx, channel);
        let outcome = enhancer.run(&mut tool).await;
        // A question without an answer ends this round, whatever the enhancer
        // returned; the command has not run in it (`EnhancedTool::call`
        // refuses while a question is pending).
        match tool.input_required() {
            Ok(Some(ask)) => return Ok(ask.into()),
            Ok(None) => {}
            Err(e) => return Ok(to_result(Err(e)).into()),
        }
        let result = match outcome {
            Ok(v) => Ok(v),
            Err(e) => match tool.recover(e) {
                Recovery::Answer(r) => r,
                Recovery::RerunHeadless => headless(args).await,
            },
        };
        Ok(decorate(to_result(result), tool).into())
    }
}
