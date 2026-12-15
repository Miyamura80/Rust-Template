//! Rate limiting over the real router: per-key buckets, 429 shape, public
//! routes exempt, idempotent replays counted.

use super::*;
use axum::body::Body;
use axum::http::Request;
use engine::auth::{ApiKeyStore, NewKey};
use engine::{AppContext, CommandRegistry, Db};
use serde_json::Value;
use tower::ServiceExt;

fn settings(burst: u32) -> ServeSettings {
    ServeSettings {
        rate_limit: Some(app_config::RateLimitConfig {
            // One request a minute: nothing refills during a test.
            requests_per_minute: 1,
            burst,
            ..app_config::RateLimitConfig::default()
        }),
        ..ServeSettings::default()
    }
}

async fn app_with_keys(burst: u32) -> (Router, String, String) {
    let db = Db::in_memory().await.unwrap();
    let store = ApiKeyStore::new(&db);
    let mut keys = Vec::new();
    for user in ["alice", "bob"] {
        let (raw, _) = store
            .create(NewKey {
                user_id: user,
                name: "t",
                scopes: None,
                expires_in_days: None,
            })
            .await
            .unwrap();
        keys.push(raw);
    }
    let app = build_app(
        AppState {
            caps: Arc::new(AppContext::default().with_db(db)),
            registry: Arc::new(CommandRegistry::new()),
            auth_required: true,
        },
        &settings(burst),
    );
    let bob = keys.pop().unwrap();
    (app, keys.pop().unwrap(), bob)
}

fn list(key: &str) -> Request<Body> {
    Request::builder()
        .uri("/api/v1/commands")
        .header("x-api-key", key)
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
async fn over_the_limit_is_429_with_retry_after_and_other_keys_are_unaffected() {
    let (app, alice, bob) = app_with_keys(2).await;
    for _ in 0..2 {
        let r = app.clone().oneshot(list(&alice)).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
    }
    let r = app.clone().oneshot(list(&alice)).await.unwrap();
    assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry: u64 = r.headers()["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    // One request a minute, so the wait is at most a minute; wall-clock
    // time between requests can shave a second or so off it.
    assert!((1..=60).contains(&retry), "retry-after {retry}");
    let bytes = axum::body::to_bytes(r.into_body(), usize::MAX)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["error"]["code"], "RATE_LIMITED", "{body}");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .starts_with("rate limit exceeded"));

    // Bob has his own bucket.
    let r = app.clone().oneshot(list(&bob)).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    // Public routes are never limited.
    let r = app
        .oneshot(Request::get("/healthz").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
}

#[tokio::test]
async fn bad_keys_are_401_and_do_not_spend_a_bucket() {
    let (app, alice, _) = app_with_keys(1).await;
    for _ in 0..3 {
        let r = app.clone().oneshot(list("sk_wrong")).await.unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let r = app.oneshot(list(&alice)).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
}

#[tokio::test]
async fn idempotent_replays_count() {
    let (app, alice, _) = app_with_keys(2).await;
    let create = || {
        Request::builder()
            .method("POST")
            .uri("/api/v1/commands/note_create")
            .header("x-api-key", &alice)
            .header("idempotency-key", "same")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"body":"x"}"#))
            .unwrap()
    };
    assert_eq!(
        app.clone().oneshot(create()).await.unwrap().status(),
        StatusCode::OK
    );
    let replay = app.clone().oneshot(create()).await.unwrap();
    assert_eq!(replay.headers()["idempotent-replayed"], "true");
    assert_eq!(
        app.oneshot(create()).await.unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn anonymous_dev_traffic_shares_one_bucket_without_connect_info() {
    let app = build_app(
        AppState {
            caps: Arc::new(AppContext::default()),
            registry: Arc::new(CommandRegistry::new()),
            auth_required: false,
        },
        &settings(1),
    );
    let get = || {
        Request::get("/api/v1/commands")
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        app.clone().oneshot(get()).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        app.oneshot(get()).await.unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );
}

#[tokio::test]
async fn connect_info_keys_anonymous_traffic_by_ip() {
    use axum::extract::ConnectInfo;
    use std::net::SocketAddr;
    let app = build_app(
        AppState {
            caps: Arc::new(AppContext::default()),
            registry: Arc::new(CommandRegistry::new()),
            auth_required: false,
        },
        &settings(1),
    );
    let from = |ip: &str| {
        let mut r = Request::get("/api/v1/commands")
            .body(Body::empty())
            .unwrap();
        let addr: SocketAddr = format!("{ip}:1234").parse().unwrap();
        r.extensions_mut().insert(ConnectInfo(addr));
        r
    };
    let status = |r: axum::response::Response| r.status();
    assert_eq!(
        status(app.clone().oneshot(from("10.0.0.1")).await.unwrap()),
        StatusCode::OK
    );
    assert_eq!(
        status(app.clone().oneshot(from("10.0.0.1")).await.unwrap()),
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        status(app.oneshot(from("10.0.0.2")).await.unwrap()),
        StatusCode::OK
    );
}

#[cfg(feature = "mcp")]
fn mcp_list(key: &str) -> Request<Body> {
    let body = serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/list",
        "params": { "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientInfo": { "name": "t", "version": "0" },
            "io.modelcontextprotocol/clientCapabilities": {}
        } }
    });
    Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", "tools/list")
        .header("authorization", format!("Bearer {key}"))
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[cfg(feature = "mcp")]
#[tokio::test]
async fn mcp_shares_the_subjects_bucket_and_returns_429() {
    let (app, alice, bob) = app_with_keys(2).await;
    // REST and /mcp draw on one bucket per subject.
    let r = app.clone().oneshot(list(&alice)).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let r = app.clone().oneshot(mcp_list(&alice)).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let r = app.clone().oneshot(mcp_list(&alice)).await.unwrap();
    assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(r.headers().contains_key("retry-after"));
    let r = app.oneshot(mcp_list(&bob)).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
}
