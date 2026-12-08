//! HTTP API: an `axum` app that exposes the engine registry over `/api/v1`.
//!
//! Routes are **auto-derived** from the command registry (one `POST` per
//! command), mirroring MCP-Template. Cross-cutting concerns live here in the
//! tower middleware stack (CORS, tracing, timeout, request-id) - never in
//! `engine`. Responses are the **bare typed `Output`**; the `run_id` rides in
//! the `x-run-id` header. The router is built by [`build_app`] so it can be
//! driven in-process by `tower::ServiceExt::oneshot` in tests. With the `mcp`
//! feature, the MCP streamable-HTTP service is nested at `/mcp`.

mod auth;
mod handlers;
mod idempotency;
pub(crate) use idempotency::spawn_sweeper;
mod problem;
mod rate_limit;

use handlers::{get_config, healthz, list_commands, run_command};
use std::sync::Arc;
use std::time::Duration;

use axum::{
    http::{HeaderValue, StatusCode},
    routing::{get, post},
    Router,
};
use engine::{AppContext, CommandRegistry};
use tower_http::{
    cors::{Any, CorsLayer},
    timeout::TimeoutLayer,
    trace::TraceLayer,
};

/// Shared application state: capabilities + registry, both cheap to clone.
#[derive(Clone)]
pub struct AppState {
    pub caps: Arc<AppContext>,
    pub registry: Arc<CommandRegistry>,
    /// Require an API key on `/api/v1/commands*` and `/mcp`.
    pub auth_required: bool,
}

/// Router-level tunables (`server.*`): the tower layers consume them, so they
/// stay out of [`AppState`], which handlers and middleware read per request.
pub struct ServeSettings {
    pub request_timeout: Duration,
    pub cors_allow_origins: Vec<String>,
    /// `None` = no rate limiting (the default for tests and embedding;
    /// [`ServeSettings::from_config`] turns it on unless config says off).
    pub rate_limit: Option<app_config::RateLimitConfig>,
}

impl Default for ServeSettings {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(30),
            cors_allow_origins: Vec::new(),
            rate_limit: None,
        }
    }
}

impl ServeSettings {
    /// Project the loaded config into serve-time settings. A `0` (or absent)
    /// timeout falls back to 30s rather than 408-ing instantly.
    pub fn from_config(cfg: &app_config::AppConfig) -> Self {
        let server = &cfg.server;
        let secs = server.request_timeout_secs.filter(|&s| s > 0).unwrap_or(30);
        Self {
            request_timeout: Duration::from_secs(secs),
            cors_allow_origins: server.cors_allow_origins.clone(),
            rate_limit: Some(cfg.rate_limit.clone()),
        }
    }
}

/// Permissive CORS when no origins are configured (dev default); otherwise an
/// explicit origin allowlist. Set `server.cors_allow_origins` to lock down.
fn cors_layer(origins: &[String]) -> CorsLayer {
    if origins.is_empty() {
        return CorsLayer::permissive();
    }
    // Surface misconfigured origins instead of silently narrowing the allowlist
    // (an all-invalid list would otherwise deny every cross-origin request).
    let allowed: Vec<HeaderValue> = origins
        .iter()
        .filter_map(|o| match o.parse::<HeaderValue>() {
            Ok(v) => Some(v),
            Err(_) => {
                eprintln!("warning: ignoring unparseable CORS origin: {o}");
                None
            }
        })
        .collect();
    CorsLayer::new()
        .allow_origin(allowed)
        .allow_methods(Any)
        .allow_headers(Any)
}

/// Build the router. Pure function of state + settings → easy to unit-test.
pub fn build_app(state: AppState, settings: &ServeSettings) -> Router {
    let commands = Router::new()
        .route("/commands", get(list_commands))
        .route("/commands/{name}", post(run_command));
    // Everything that runs commands sits behind the API-key check, then the
    // per-subject rate limit (the last `route_layer` runs first).
    let mut protected = mount_mcp(Router::new().nest("/api/v1", commands), &state);
    if let Some(rl) = settings
        .rate_limit
        .as_ref()
        .and_then(rate_limit::RateLimiter::from_config)
    {
        protected = protected.route_layer(axum::middleware::from_fn_with_state(
            Arc::new(rl),
            rate_limit::limit,
        ));
    }
    let protected = protected.route_layer(axum::middleware::from_fn_with_state(
        state.clone(),
        auth::require_api_key,
    ));

    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/config", get(get_config))
        .merge(protected)
        // Cross-cutting middleware, never in engine.
        .layer(TraceLayer::new_for_http())
        .layer(cors_layer(&settings.cors_allow_origins))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            settings.request_timeout,
        ))
        .with_state(state)
}

/// Mount the MCP streamable-HTTP service at `/mcp` (same process, port,
/// middleware stack and state as the REST API).
#[cfg(feature = "mcp")]
fn mount_mcp(router: Router<AppState>, state: &AppState) -> Router<AppState> {
    let (options, http) = crate::mcp::options();
    let svc = app_mcp::streamable_http(state.caps.clone(), state.registry.clone(), options, http);
    router.nest_service("/mcp", svc)
}

#[cfg(not(feature = "mcp"))]
fn mount_mcp(router: Router<AppState>, _state: &AppState) -> Router<AppState> {
    router
}

/// Bind and serve until SIGTERM/SIGINT, then shut down gracefully. Startup
/// policy (preflight checks, warnings, exit codes) belongs to the caller.
pub async fn run_server(
    host: &str,
    port: u16,
    state: AppState,
    settings: &ServeSettings,
) -> anyhow::Result<()> {
    use anyhow::Context;
    let app = build_app(state, settings);
    // Bind with a (host, port) tuple rather than a formatted string so a bare
    // IPv6 host (e.g. `::1`) resolves correctly instead of being mis-parsed.
    let listener = tokio::net::TcpListener::bind((host, port))
        .await
        .with_context(|| format!("cannot bind {host}:{port}"))?;
    // Bracket a bare IPv6 host so the logged URL is valid (`http://[::1]:8080`).
    let display_host = if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    eprintln!("appctl serve listening on http://{display_host}:{port}");
    // Connect info gives the rate limiter a client IP when auth is off.
    let app = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .context("server error")
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_auth;
#[cfg(test)]
mod tests_idempotency;
#[cfg(test)]
mod tests_rate_limit;
