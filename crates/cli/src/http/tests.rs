//! In-process integration tests via `tower::ServiceExt::oneshot` (no socket).

use super::*;
use crate::http::problem::status_for;
use axum::body::Body;
use axum::http::Request;
use axum::response::Response;
use engine::{AppContext, CommandError, CommandRegistry};
use serde_json::{json, Value};
use tower::ServiceExt; // for `oneshot`

fn test_app() -> Router {
    build_app(
        AppState {
            caps: Arc::new(AppContext::default()),
            registry: Arc::new(CommandRegistry::new()),
            auth_required: false,
        },
        &ServeSettings::default(),
    )
}

async fn body_json(resp: Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    }
}

fn get(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

fn post(uri: &str, json_body: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(json_body.to_owned()))
        .unwrap()
}

#[tokio::test]
async fn healthz_ok() {
    let resp = test_app().oneshot(get("/healthz")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await["status"], "ok");
}

#[tokio::test]
async fn commands_introspection_lists_ping_with_schema() {
    let resp = test_app().oneshot(get("/api/v1/commands")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let arr = body.as_array().unwrap();
    let ping = arr
        .iter()
        .find(|c| c["name"] == "ping")
        .expect("ping present");
    assert!(ping["input_schema"].is_object());
    assert!(ping["output_schema"].is_object());
}

#[tokio::test]
async fn run_ping_returns_bare_output_and_run_id_header() {
    let resp = test_app()
        .oneshot(post("/api/v1/commands/ping", "{}"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().contains_key("x-run-id"));
    // Bare Output, not the CommandResult envelope.
    let body = body_json(resp).await;
    assert_eq!(body, json!({ "pong": true }));
}

#[tokio::test]
async fn empty_body_is_treated_as_empty_object() {
    let resp = test_app()
        .oneshot(post("/api/v1/commands/ping", ""))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn honors_inbound_run_id() {
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/commands/ping")
        .header("content-type", "application/json")
        .header("x-run-id", "trace-123")
        .body(Body::from("{}"))
        .unwrap();
    let resp = test_app().oneshot(req).await.unwrap();
    assert_eq!(resp.headers()["x-run-id"], "trace-123");
}

#[tokio::test]
async fn cli_only_command_is_not_exposed_over_http() {
    // config_set is `Expose::cli_only()` (it rewrites server settings). The
    // HTTP surface must 404 it - not dispatch, and not leak that it exists -
    // same as an unknown command.
    for name in ["config_set"] {
        let resp = test_app()
            .oneshot(post(&format!("/api/v1/commands/{name}"), "{}"))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{name} must be 404");
    }
}

#[test]
fn status_for_maps_command_error_codes() {
    assert_eq!(
        status_for(&CommandError::InvalidInput("x".into())),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        status_for(&CommandError::DependencyMissing("x".into())),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn unknown_command_maps_to_404() {
    let resp = test_app()
        .oneshot(post("/api/v1/commands/nope", "{}"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn invalid_json_body_maps_to_400() {
    let resp = test_app()
        .oneshot(post("/api/v1/commands/ping", "{not json"))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn config_endpoint_never_serializes_secrets() {
    let resp = test_app().oneshot(get("/api/v1/config")).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(!text.contains("api_key"), "config leaked a secret: {text}");
}

#[cfg(feature = "mcp")]
#[tokio::test]
async fn mcp_is_mounted_on_the_same_app() {
    let req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#,
        ))
        .unwrap();
    let resp = test_app().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(resp.headers().contains_key("mcp-session-id"));
}

#[tokio::test]
async fn greet_validation_error_maps_to_400() {
    let resp = test_app()
        .oneshot(post("/api/v1/commands/greet", r#"{"name":" "}"#))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(resp).await["error"]["code"], "INVALID_INPUT");
}

#[tokio::test]
async fn an_origin_allowlist_exposes_the_auth_challenge_and_retry_after() {
    let app = build_app(
        AppState {
            caps: Arc::new(AppContext::default()),
            registry: Arc::new(CommandRegistry::new()),
            auth_required: false,
        },
        &ServeSettings {
            cors_allow_origins: vec!["https://app.example.com".into()],
            ..ServeSettings::default()
        },
    );
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .header("origin", "https://app.example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let exposed = resp.headers()["access-control-expose-headers"]
        .to_str()
        .unwrap()
        .to_ascii_lowercase();
    assert!(exposed.contains("www-authenticate"), "{exposed}");
    assert!(exposed.contains("retry-after"), "{exposed}");
}

/// Without the `oauth` feature, `oauth.enabled` cannot be honoured, so `serve`
/// refuses to start rather than leave `/mcp` on API keys only.
#[cfg(not(feature = "oauth"))]
#[test]
fn oauth_enabled_without_the_feature_is_a_startup_error() {
    let mut cfg = app_config::get_config().clone();
    cfg.oauth.enabled = true;
    let err = super::ServeSettings::from_config(&cfg)
        .err()
        .expect("refused");
    assert!(err.contains("`oauth` cargo feature"), "{err}");
}

#[tokio::test]
async fn shutdown_does_not_wait_forever_for_an_open_stream() {
    use tokio::io::AsyncWriteExt;
    // A request that never completes, like an MCP session's SSE GET. It
    // reports when the server has dispatched it, so the test never races
    // the accept loop.
    let entered = Arc::new(tokio::sync::Notify::new());
    let on_entry = entered.clone();
    let app = Router::new().route(
        "/hang",
        axum::routing::get(move || {
            let on_entry = on_entry.clone();
            async move {
                on_entry.notify_one();
                std::future::pending::<&str>().await
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let grace = Duration::from_secs(1);
    let server = tokio::spawn(serve_with_grace(
        listener,
        app,
        async move {
            let _ = stopped.await;
        },
        grace,
    ));
    let mut conn = tokio::net::TcpStream::connect(addr).await.unwrap();
    conn.write_all(b"GET /hang HTTP/1.1\r\nhost: x\r\n\r\n")
        .await
        .unwrap();
    entered.notified().await;
    stop.send(()).unwrap();
    // Still draining after the signal: the request never ends, so only the
    // grace period can stop the server.
    tokio::task::yield_now().await;
    assert!(!server.is_finished(), "returned before the grace period");
    // ...and gone soon after the grace period, though the client never left.
    tokio::time::timeout(grace + Duration::from_secs(2), server)
        .await
        .expect("server still running after its grace period")
        .unwrap()
        .unwrap();
    drop(conn);
}
