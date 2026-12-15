//! `appctl`: the Rust server template's unified CLI, HTTP API and MCP binary.
//!
//! Runs the shared `engine` command registry over multiple transports:
//! `serve` (axum HTTP API, with MCP mounted at `/mcp`), `mcp` (MCP over
//! stdio) and the CLI itself (`list`, `call`). `init` onboards the template
//! into a real project and `new` scaffolds a fresh engine command. Transports
//! are cargo features (`cli`, `http-api`, `mcp`) so `appctl init` can prune a
//! surface and still leave a compiling project.

// `call` is also the operator entry point for CLI-only commands such as
// `api_key_create`, so a server-only build keeps it.
#[cfg(any(feature = "cli", feature = "http-api"))]
mod call;
#[cfg(feature = "http-api")]
mod http;
mod init;
mod mcp;
mod scaffold;

use clap::{Parser, Subcommand};

#[cfg(any(feature = "cli", feature = "http-api"))]
use engine::CommandRegistry;

// CLI definition

#[derive(Parser)]
#[command(
    name = "appctl",
    version,
    about = "CLI, HTTP API and MCP server for the Rust server template"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Onboard this template into a real project (rename, prune, .env).
    Init(init::InitArgs),

    /// Scaffold a new engine command from the template.
    New(scaffold::NewArgs),

    /// Serve the command registry over MCP stdio (for hosts that spawn a child process).
    Mcp,

    /// List the commands available on the CLI.
    #[cfg(any(feature = "cli", feature = "http-api"))]
    List {
        /// Output JSON schemas instead of a table.
        #[arg(long)]
        json: bool,
    },

    /// Invoke a command by name with JSON args; prints its output as JSON.
    #[cfg(any(feature = "cli", feature = "http-api"))]
    Call {
        /// Command name (see `appctl list`).
        cmd: String,
        /// JSON args to pass to the command.
        #[arg(long, default_value = "{}")]
        args: String,
        /// Abort the command after this long (e.g. "30s", "5000ms", "2m").
        #[arg(long)]
        timeout: Option<String>,
    },

    /// Start the HTTP API server (axum), with MCP at /mcp. Host/port default from config.
    #[cfg(feature = "http-api")]
    Serve {
        /// Bind host (overrides config `server.host`).
        #[arg(long)]
        host: Option<String>,
        /// Bind port (overrides config `server.port`).
        #[arg(long)]
        port: Option<u16>,
    },
}

/// The loaded config, or exit with a hint (the server cannot run without it).
#[cfg(feature = "http-api")]
fn config_or_exit() -> &'static app_config::AppConfig {
    app_config::try_get_config().unwrap_or_else(|e| {
        eprintln!("error: failed to load configuration: {e}");
        eprintln!(
            "hint: ensure global_config.yaml exists, or set APP_CONFIG_PATH \
             to point at your config file."
        );
        std::process::exit(1);
    })
}

/// Connect the capabilities `cfg` configures. `strict` (the server) exits when
/// one is unreachable; otherwise it warns and continues without it, so
/// commands that do not need the database still work.
#[cfg(any(feature = "cli", feature = "http-api", feature = "mcp"))]
async fn connect(cfg: &app_config::AppConfig, strict: bool) -> engine::AppContext {
    match engine::AppContext::from_config(cfg).await {
        Ok(caps) => caps,
        Err(e) if strict => {
            eprintln!("error: {e}");
            eprintln!("hint: check database.url (APP__DATABASE__URL), or set it empty to run without a database.");
            std::process::exit(1);
        }
        Err(e) => {
            eprintln!("warning: {e}; continuing without a database");
            engine::AppContext::default()
        }
    }
}

/// Capabilities for one-shot CLI calls and stdio MCP: best effort, never exits.
#[cfg(any(feature = "cli", feature = "http-api", feature = "mcp"))]
pub(crate) async fn load_caps_lenient() -> engine::AppContext {
    match app_config::try_get_config() {
        Ok(cfg) => connect(cfg, false).await,
        Err(e) => {
            eprintln!("warning: configuration failed to load ({e}); running without a database");
            engine::AppContext::default()
        }
    }
}

/// `appctl serve`: load config once, check it is safe to start, then serve.
#[cfg(feature = "http-api")]
async fn serve(host: Option<String>, port: Option<u16>) {
    let cfg = config_or_exit();
    // Pure config checks first, before any database connection.
    let settings = http::ServeSettings::from_config(cfg).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(1);
    });
    let caps = connect(cfg, true).await;
    let auth_required = cfg.auth_enabled();
    if auth_required && caps.db().is_none() {
        eprintln!("error: auth is enabled but no database is configured (API keys live there).");
        eprintln!("hint: set database.url, or auth.enabled: false for local development.");
        std::process::exit(1);
    }
    for warning in cfg.production_warnings() {
        eprintln!("warning: {warning}");
    }
    if let Some(db) = caps.db() {
        http::spawn_sweeper(db.clone());
    }
    let state = http::AppState {
        caps: std::sync::Arc::new(caps),
        registry: std::sync::Arc::new(CommandRegistry::new()),
        auth_required,
    };
    let host = host.unwrap_or_else(|| cfg.server.host.clone());
    let port = port.unwrap_or(cfg.server.port);
    if let Err(e) = http::run_server(&host, port, state, &settings).await {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}

// Main

#[tokio::main]
async fn main() {
    // Initialise tracing for CLI (structured, no config dependency)
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    let cli = Cli::parse();

    match cli.command {
        Commands::Init(args) => {
            if let Err(e) = init::run(args) {
                eprintln!("error: {e:#}");
                std::process::exit(1);
            }
        }
        Commands::New(args) => {
            if let Err(e) = scaffold::run(args) {
                eprintln!("error: {e:#}");
                std::process::exit(1);
            }
        }
        Commands::Mcp => mcp::run().await,
        #[cfg(any(feature = "cli", feature = "http-api"))]
        Commands::List { json } => call::cmd_list(&CommandRegistry::new(), json),
        #[cfg(any(feature = "cli", feature = "http-api"))]
        Commands::Call { cmd, args, timeout } => {
            let caps = load_caps_lenient().await;
            call::cmd_call(&caps, &CommandRegistry::new(), &cmd, &args, timeout).await
        }
        #[cfg(feature = "http-api")]
        Commands::Serve { host, port } => serve(host, port).await,
    }
}
