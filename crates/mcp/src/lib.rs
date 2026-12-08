//! MCP transport for the engine command registry.
//!
//! - [`streamable_http`]: a tower service to mount at `/mcp` inside the axum
//!   app (`appctl serve`). One mount serves 2026-07-28 stateless requests and
//!   handshake-era (2025-11-25 and earlier) sessions.
//! - [`serve_stdio`]: MCP over stdin/stdout (`appctl mcp`), for hosts that
//!   spawn the server as a child process. Legacy/dev-only, as in MCP-Template.
//!
//! The crate depends on `engine` only; auth and CORS stay in the HTTP layer
//! that mounts it. An auth middleware passes the caller through by inserting
//! an [`engine::Identity`] into the request extensions.

pub mod enhancers;
mod mrtr;
mod server;
mod tools;

pub use enhancers::{Elicited, EnhancedTool, Enhancer};
pub use server::{McpOptions, McpServer};

use engine::{AppContext, CommandRegistry};
use rmcp::transport::streamable_http_server::{
    session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
};
use rmcp::ServiceExt;
use std::sync::Arc;

/// Network settings for the streamable-HTTP mount.
#[derive(Debug, Clone, Default)]
pub struct HttpOptions {
    /// Accepted `Host` header values on top of loopback (DNS-rebinding guard).
    /// Add the public hostname when deploying.
    pub allowed_hosts: Vec<String>,
    /// Accepted browser `Origin`s; empty disables Origin validation.
    pub allowed_origins: Vec<String>,
}

/// The streamable-HTTP MCP service, ready for `Router::nest_service("/mcp", ..)`.
pub fn streamable_http(
    caps: Arc<AppContext>,
    registry: Arc<CommandRegistry>,
    options: McpOptions,
    http: HttpOptions,
) -> StreamableHttpService<McpServer, LocalSessionManager> {
    let server = McpServer::new(caps, registry, options);
    let mut hosts: Vec<String> = ["localhost", "127.0.0.1", "::1"]
        .into_iter()
        .map(String::from)
        .collect();
    hosts.extend(http.allowed_hosts);
    let mut config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(hosts)
        .with_json_response(true);
    if !http.allowed_origins.is_empty() {
        config = config.with_allowed_origins(http.allowed_origins);
    }
    StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        config,
    )
}

/// Serve MCP over stdio until the client disconnects.
pub async fn serve_stdio(
    caps: Arc<AppContext>,
    registry: Arc<CommandRegistry>,
    options: McpOptions,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let server = McpServer::new(caps, registry, options);
    let running = server.serve(rmcp::transport::io::stdio()).await?;
    running.waiting().await?;
    Ok(())
}
