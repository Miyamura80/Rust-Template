//! `appctl mcp`: serve the command registry over MCP stdio.
//!
//! Streamable HTTP (`/mcp` on `appctl serve`) is the primary transport; stdio
//! is for hosts that spawn the server as a child process (local dev, Claude
//! Desktop-style configs). Both expose the same tools, built by `app-mcp` from
//! the registry. stdout carries the protocol, so all logs go to stderr.
//!
//! Ungated in `main` (like `init` and `new`) so a build without the `mcp`
//! feature still answers the subcommand with a clear message.

#[cfg(feature = "mcp")]
pub fn options() -> (app_mcp::McpOptions, app_mcp::HttpOptions) {
    let cfg = app_config::try_get_config()
        .ok()
        .map(|c| c.mcp.clone())
        .unwrap_or_default();
    let defaults = app_mcp::McpOptions::default();
    // Unset key: the MCP crate's random per-process key.
    let request_state_key = cfg.request_state_key().map(<[u8]>::to_vec);
    let mcp = app_mcp::McpOptions {
        name: env!("CARGO_PKG_NAME").into(),
        version: env!("CARGO_PKG_VERSION").into(),
        instructions: cfg.instructions,
        enhancers: !cfg.disable_enhancers,
        apps: !cfg.disable_apps,
        request_state_key,
        request_state_ttl: cfg
            .request_state_ttl_secs
            .filter(|&s| s > 0)
            .map_or(defaults.request_state_ttl, std::time::Duration::from_secs),
    };
    let http = app_mcp::HttpOptions {
        allowed_hosts: cfg.allowed_hosts,
        allowed_origins: cfg.allowed_origins,
    };
    (mcp, http)
}

#[cfg(feature = "mcp")]
pub async fn run() {
    use std::sync::Arc;
    let (options, _) = options();
    let caps = Arc::new(crate::load_caps_lenient().await);
    let registry = Arc::new(engine::CommandRegistry::new());
    if let Err(e) = app_mcp::serve_stdio(caps, registry, options).await {
        eprintln!("error: mcp stdio server failed: {e}");
        std::process::exit(1);
    }
}

/// Built without the `mcp` feature: exit with `EX_UNAVAILABLE` (69).
#[cfg(not(feature = "mcp"))]
pub async fn run() {
    eprintln!(
        "appctl was built without the `mcp` feature.\n\
         Rebuild with `cargo build -p appctl --features mcp` (it is on by default)."
    );
    std::process::exit(69);
}
