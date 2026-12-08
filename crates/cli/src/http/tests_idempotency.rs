//! `Idempotency-Key` behaviour on mutating commands (`note_create`).

use super::*;
use axum::body::Body;
use axum::http::Request;
use axum::response::Response;
use engine::{AppContext, CommandRegistry, Db};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn app_with_db() -> Router {
    build_app(
        AppState {
            caps: Arc::new(AppContext::default().with_db(Db::in_memory().await.unwrap())),
            registry: Arc::new(CommandRegistry::new()),
            auth_required: false,
        },
        &ServeSettings::default(),
    )
}

fn create(key: Option<&str>, body: Value) -> Request<Body> {
    let mut b = Request::builder()
        .method("POST")
        .uri("/api/v1/commands/note_create")
        .header("content-type", "application/json");
    if let Some(k) = key {
        b = b.header("idempotency-key", k);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

async fn json_of(resp: Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn missing_key_is_422() {
    let resp = app_with_db()
        .await
        .oneshot(create(None, json!({"body": "x"})))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn retry_replays_the_first_response() {
    let app = app_with_db().await;
    let first = app
        .clone()
        .oneshot(create(Some("k1"), json!({"body": "hello"})))
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    assert!(!first.headers().contains_key("idempotent-replayed"));
    let first = json_of(first).await;

    let retry = app
        .clone()
        .oneshot(create(Some("k1"), json!({"body": "hello"})))
        .await
        .unwrap();
    assert_eq!(retry.status(), StatusCode::OK);
    assert_eq!(retry.headers()["idempotent-replayed"], "true");
    assert_eq!(json_of(retry).await, first, "replay must be byte-identical");

    // Exactly one note was created.
    let list = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/commands/note_list")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(json_of(list).await["notes"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn same_key_different_payload_is_422() {
    let app = app_with_db().await;
    let ok = app
        .clone()
        .oneshot(create(Some("k"), json!({"body": "a"})))
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    let resp = app
        .oneshot(create(Some("k"), json!({"body": "b"})))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn client_error_releases_the_claim() {
    let app = app_with_db().await;
    let bad = app
        .clone()
        .oneshot(create(Some("k"), json!({"body": ""})))
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    // The key is free again, even with a different (corrected) payload.
    let ok = app
        .oneshot(create(Some("k"), json!({"body": "fixed"})))
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
}

#[tokio::test]
async fn no_database_is_503() {
    let app = build_app(
        AppState {
            caps: Arc::new(AppContext::default()),
            registry: Arc::new(CommandRegistry::new()),
            auth_required: false,
        },
        &ServeSettings::default(),
    );
    let resp = app
        .oneshot(create(Some("k"), json!({"body": "x"})))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
}
