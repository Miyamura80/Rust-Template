//! MCP-only enhancements of engine commands (MCP-Template's `@enhance`).
//!
//! A command stays a pure, transport-agnostic `engine::Command`. When the MCP
//! transport needs something only MCP offers (asking the user mid-call,
//! rendering an MCP App iframe, attaching extra content), an [`Enhancer`]
//! wraps that one tool on MCP. CLI and REST callers never see it.
//!
//! ```ignore
//! struct MyEnhancer;
//!
//! #[async_trait]
//! impl Enhancer for MyEnhancer {
//!     fn tool(&self) -> &'static str { "my_command" }
//!     fn app_uri(&self) -> Option<&'static str> { Some(MY_APP) }
//!     async fn run(&self, tool: &mut EnhancedTool) -> Result<Value, CommandError> {
//!         let out = tool.call().await?;
//!         if tool.can_show_app() { tool.send_app(MY_APP); }
//!         Ok(out)
//!     }
//! }
//! register_enhancer!(MyEnhancer);
//! ```
//!
//! If `run` fails after `tool.call()` succeeded, the server reuses that
//! result; a read-only command is re-run headless; a mutating command is
//! never re-executed (see `McpServer::call_tool`).
//!
//! `tool.elicit()` works in band on stdio and, on 2026-07-28, in multi
//! round-trip rounds on any transport (`crate::mrtr`): there `run` is called
//! again on each retry, so ask the same questions in the same order, and ask
//! before calling a mutating command.
//!
//! MCP Apps are `ui://` HTML resources registered with [`register_app!`];
//! the enhancer that renders one names it in [`Enhancer::app_uri`], which
//! puts `_meta.ui.resourceUri` on the tool definition.

mod notes;
mod tool;

pub(crate) use tool::{
    declares_form_elicitation, in_band_channel, uses_rounds, Channel, Recovery, Round,
};
pub use tool::{Elicited, EnhancedTool};

use async_trait::async_trait;
use engine::CommandError;
use rmcp::model::MetaObject;
use serde_json::{json, Value};

/// MIME type of an MCP App resource (ext-apps).
pub const APP_MIME_TYPE: &str = "text/html;profile=mcp-app";

/// Extension identifier advertised under `capabilities.extensions`.
pub const APPS_EXTENSION: &str = "io.modelcontextprotocol/ui";

/// An MCP-only wrapper around one registered command.
#[async_trait]
pub trait Enhancer: Send + Sync + 'static {
    /// The engine command this enhancer wraps.
    fn tool(&self) -> &'static str;

    /// The `ui://` app this tool can render, declared on `tools/list`.
    fn app_uri(&self) -> Option<&'static str> {
        None
    }

    /// Adjust this tool's `inputSchema` as served on `tools/list`. MCP only:
    /// the CLI and REST API keep the command's own schema. Use it when the
    /// enhancer accepts input the command alone would reject (e.g. a field
    /// it can ask the user for). Default: unchanged.
    fn input_schema(&self, _schema: &mut rmcp::model::JsonObject) {}

    /// Produce the tool's structured output. Call `tool.call()` to run the
    /// pure command; everything else is MCP presentation.
    async fn run(&self, tool: &mut EnhancedTool) -> Result<Value, CommandError>;
}

#[doc(hidden)]
pub struct EnhancerRegistration(pub &'static dyn Enhancer);
inventory::collect!(EnhancerRegistration);

/// A bundled MCP App: a single-file HTML page served as a `ui://` resource.
pub struct AppResource {
    pub name: &'static str,
    pub uri: &'static str,
    pub description: &'static str,
    pub html: &'static str,
}
inventory::collect!(AppResource);

/// Register an [`Enhancer`] (a unit struct value) at link time.
#[macro_export]
macro_rules! register_enhancer {
    ($e:expr) => {
        ::inventory::submit! { $crate::enhancers::EnhancerRegistration(&$e) }
    };
}

/// Register an [`AppResource`] at link time.
#[macro_export]
macro_rules! register_app {
    ($app:expr) => {
        ::inventory::submit! { $app }
    };
}

/// The enhancer registered for `tool`, if any. Whether enhancers are used at
/// all is the server's call (`McpOptions::enhancers`).
pub fn find(tool: &str) -> Option<&'static dyn Enhancer> {
    inventory::iter::<EnhancerRegistration>
        .into_iter()
        .map(|r| r.0)
        .find(|e| e.tool() == tool)
}

/// Every bundled app, sorted by URI.
pub fn apps() -> Vec<&'static AppResource> {
    let mut v: Vec<_> = inventory::iter::<AppResource>.into_iter().collect();
    v.sort_by_key(|a| a.uri);
    v
}

pub fn app(uri: &str) -> Option<&'static AppResource> {
    inventory::iter::<AppResource>
        .into_iter()
        .find(|a| a.uri == uri)
}

/// `_meta` declaring an app: the nested spec key plus the deprecated flat
/// key that older hosts still read.
pub fn app_meta(uri: &str) -> MetaObject {
    let Value::Object(m) = json!({
        "ui": { "resourceUri": uri },
        "ui/resourceUri": uri,
    }) else {
        unreachable!()
    };
    MetaObject(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_app_uri_named_by_an_enhancer_is_bundled() {
        for r in inventory::iter::<EnhancerRegistration> {
            if let Some(uri) = r.0.app_uri() {
                assert!(app(uri).is_some(), "{} names missing app {uri}", r.0.tool());
            }
        }
    }

    #[test]
    fn enhancers_wrap_registered_commands_once() {
        let registry = engine::CommandRegistry::new();
        let mut seen = std::collections::HashSet::new();
        for r in inventory::iter::<EnhancerRegistration> {
            let name = r.0.tool();
            assert!(
                registry.schema(name).is_some(),
                "enhancer for unknown command {name}"
            );
            assert!(seen.insert(name), "two enhancers for {name}");
        }
    }

    #[test]
    fn apps_are_ui_uris_with_html() {
        assert!(!apps().is_empty());
        for a in apps() {
            assert!(a.uri.starts_with("ui://"), "{}", a.uri);
            assert!(a.html.contains("<html"), "{} is not HTML", a.uri);
        }
    }
}
