//! `appctl`: the Rust server template's unified CLI, HTTP API and MCP binary.
//!
//! Runs the shared `engine` command registry over multiple transports:
//! `serve` (axum HTTP API, with MCP mounted at `/mcp`), `mcp` (MCP over
//! stdio) and the CLI itself (`list`, `call`). `init` onboards the template
//! into a real project and `new` scaffolds a fresh engine command. Transports
//! are cargo features (`cli`, `http-api`, `mcp`) so `appctl init` can prune a
//! surface and still leave a compiling project.

#[cfg(feature = "cli")]
mod call;
#[cfg(feature = "http-api")]
mod http;
mod init;
mod mcp;
mod scaffold;

use clap::{Parser, Subcommand};

#[cfg(any(feature = "cli", feature = "http-api"))]
use engine::{AppContext, CommandRegistry};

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
    #[cfg(feature = "cli")]
    List {
        /// Output JSON schemas instead of a table.
        #[arg(long)]
        json: bool,
    },

    /// Invoke a command by name with JSON args; prints its output as JSON.
    #[cfg(feature = "cli")]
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

// Main

#[tokio::main]
async fn main() {
    // Install ring as the rustls crypto provider (reqwest needs this with rustls-no-provider)
    let _ = rustls::crypto::ring::default_provider().install_default();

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
        #[cfg(feature = "cli")]
        Commands::List { json } => call::cmd_list(&CommandRegistry::new(), json),
        #[cfg(feature = "cli")]
        Commands::Call { cmd, args, timeout } => {
            let caps = AppContext::default();
            call::cmd_call(&caps, &CommandRegistry::new(), &cmd, &args, timeout).await
        }
        #[cfg(feature = "http-api")]
        Commands::Serve { host, port } => {
            let ctx = AppContext::default();
            let registry = CommandRegistry::new();
            let config = match app_config::try_get_config() {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("error: failed to load configuration: {e}");
                    eprintln!(
                        "hint: ensure global_config.yaml exists, or set APP_CONFIG_PATH \
                         to point at your config file."
                    );
                    std::process::exit(1);
                }
            };
            let cfg = &config.server;
            let host = host.unwrap_or_else(|| cfg.host.clone());
            let port = port.unwrap_or(cfg.port);
            let settings = http::ServeSettings::from_config(cfg);
            http::run_server(host, port, ctx, registry, settings).await
        }
    }
}
