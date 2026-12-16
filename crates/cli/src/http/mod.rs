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
#[cfg(feature = "oauth")]
mod oauth;
mod problem;
mod rate_limit;

use handlers::{get_config, healthz, list_commands, run_command};
use std::sync::Arc;
use std::time::Duration;

use axum::{
    http::{header, HeaderValue, StatusCode},
    middleware::from_fn_with_state,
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
    /// OAuth resource-server mode for `/mcp`; `None` = API keys only.
    #[cfg(feature = "oauth")]
    oauth: Option<Arc<oauth::ResourceServer>>,
}

impl Default for ServeSettings {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(30),
            cors_allow_origins: Vec::new(),
            rate_limit: None,
            #[cfg(feature = "oauth")]
            oauth: None,
        }
    }
}

impl ServeSettings {
    /// Project the loaded config into serve-time settings. A `0` (or absent)
    /// timeout falls back to 30s rather than 408-ing instantly. `Err` names
    /// the setting that cannot work (an incomplete `oauth.*` block).
    pub fn from_config(cfg: &app_config::AppConfig) -> Result<Self, String> {
        let server = &cfg.server;
        let secs = server.request_timeout_secs.filter(|&s| s > 0).unwrap_or(30);
        #[cfg(feature = "oauth")]
        let oauth = oauth::ResourceServer::from_config(&cfg.oauth)?;
        #[cfg(not(feature = "oauth"))]
        if cfg.oauth.enabled {
            return Err(
                "oauth.enabled needs the `oauth` cargo feature, which this build leaves out".into(),
            );
        }
        #[cfg(feature = "oauth")]
        if oauth.is_some() && !cfg!(feature = "mcp") {
            return Err(
                "oauth.enabled protects /mcp, which this build leaves out (no `mcp` feature)"
                    .into(),
            );
        }
        #[cfg(feature = "oauth")]
        if oauth.is_some() && !cfg.auth_enabled() {
            return Err("oauth.enabled needs auth on; set auth.enabled: true".into());
        }
        Ok(Self {
            request_timeout: Duration::from_secs(secs),
            cors_allow_origins: server.cors_allow_origins.clone(),
            rate_limit: Some(cfg.rate_limit.clone()),
            #[cfg(feature = "oauth")]
            oauth: oauth.map(Arc::new),
        })
    }

    /// Turn on OAuth resource-server mode with a fixed JWKS (no network).
    #[cfg(all(test, feature = "oauth"))]
    pub(crate) fn with_oauth(
        mut self,
        cfg: &app_config::OAuthConfig,
        jwks: jsonwebtoken::jwk::JwkSet,
    ) -> Self {
        self.oauth = Some(Arc::new(
            oauth::ResourceServer::with_jwks(cfg, jwks).unwrap(),
        ));
        self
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
        // Browser clients need the OAuth challenge and the rate-limit wait.
        .expose_headers([header::WWW_AUTHENTICATE, header::RETRY_AFTER])
}

/// Build the router. Pure function of state + settings → easy to unit-test.
pub fn build_app(state: AppState, settings: &ServeSettings) -> Router {
    let commands = Router::new()
        .route("/commands", get(list_commands))
        .route("/commands/{name}", post(run_command));
    // Everything that runs commands sits behind authentication, then the
    // per-subject rate limit (the last `route_layer` runs first).
    let limiter = settings
        .rate_limit
        .as_ref()
        .and_then(rate_limit::RateLimiter::from_config)
        .map(Arc::new);
    let limited = |r: Router<AppState>| match &limiter {
        Some(rl) => r.route_layer(from_fn_with_state(rl.clone(), rate_limit::limit)),
        None => r,
    };
    let api_key = from_fn_with_state(state.clone(), auth::require_api_key);
    let mut protected =
        limited(Router::new().nest("/api/v1", commands)).route_layer(api_key.clone());
    if let Some(mcp) = mount_mcp(&state) {
        let mcp = limited(mcp);
        #[cfg(feature = "oauth")]
        let mcp = match &settings.oauth {
            Some(rs) => mcp.route_layer(from_fn_with_state(
                auth::McpGate {
                    st: state.clone(),
                    oauth: rs.clone(),
                },
                auth::require_mcp_auth,
            )),
            None => mcp.route_layer(api_key),
        };
        #[cfg(not(feature = "oauth"))]
        let mcp = mcp.route_layer(api_key);
        protected = protected.merge(mcp);
    }

    let app = Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/config", get(get_config));
    #[cfg(feature = "oauth")]
    let app = with_oauth_metadata(app, settings);
    app.merge(protected)
        // Cross-cutting middleware, never in engine.
        .layer(TraceLayer::new_for_http())
        .layer(cors_layer(&settings.cors_allow_origins))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            settings.request_timeout,
        ))
        .with_state(state)
}

/// RFC 9728 metadata: public, at the path-suffixed and root well-known URIs.
#[cfg(feature = "oauth")]
fn with_oauth_metadata(mut app: Router<AppState>, settings: &ServeSettings) -> Router<AppState> {
    if let Some(rs) = &settings.oauth {
        for path in rs.metadata_paths() {
            let rs = rs.clone();
            app = app.route(
                path,
                get(move || async move {
                    (
                        [(header::CACHE_CONTROL, "public, max-age=3600")],
                        axum::Json(rs.metadata().clone()),
                    )
                }),
            );
        }
    }
    app
}

/// Mount the MCP streamable-HTTP service at `/mcp` (same process, port,
/// middleware stack and state as the REST API).
#[cfg(feature = "mcp")]
fn mount_mcp(state: &AppState) -> Option<Router<AppState>> {
    let (options, http) = crate::mcp::options();
    let svc = app_mcp::streamable_http(state.caps.clone(), state.registry.clone(), options, http);
    Some(Router::new().nest_service("/mcp", svc))
}

#[cfg(not(feature = "mcp"))]
fn mount_mcp(_state: &AppState) -> Option<Router<AppState>> {
    None
}

/// How long in-flight requests get to finish after SIGTERM/SIGINT. A stream
/// that never ends on its own (a handshake-era MCP session's SSE `GET`) would
/// otherwise hold shutdown open for as long as its client stays connected.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

/// Bind and serve until SIGTERM/SIGINT, then shut down gracefully, giving
/// open connections [`SHUTDOWN_GRACE`] to finish. Startup policy (preflight
/// checks, warnings, exit codes) belongs to the caller.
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
    serve_with_grace(listener, app, shutdown_signal(), SHUTDOWN_GRACE)
        .await
        .context("server error")
}

/// Serve until `signal`, then drain for at most `grace` before returning.
/// Returning does not itself close connections still open at the deadline
/// (axum runs each on its own task): `appctl serve` returns from `main`
/// right after this, and the runtime's shutdown drops those tasks and their
/// sockets. An embedder that keeps the runtime alive must do the same.
async fn serve_with_grace(
    listener: tokio::net::TcpListener,
    app: Router,
    signal: impl std::future::Future<Output = ()> + Send + 'static,
    grace: Duration,
) -> std::io::Result<()> {
    use std::future::IntoFuture;
    let stopping = Arc::new(tokio::sync::Notify::new());
    let notify = stopping.clone();
    // Connect info gives the rate limiter a client IP when auth is off.
    let app = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    let server = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            signal.await;
            notify.notify_one();
        })
        .into_future();
    tokio::select! {
        r = server => r,
        () = async {
            stopping.notified().await;
            tokio::time::sleep(grace).await;
        } => {
            tracing::warn!(?grace, "connections still open after the shutdown grace period; exiting without them");
            Ok(())
        }
    }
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
#[cfg(all(test, feature = "oauth"))]
mod tests_oauth;
#[cfg(test)]
mod tests_rate_limit;
