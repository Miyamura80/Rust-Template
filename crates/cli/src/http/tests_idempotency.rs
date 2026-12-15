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
async fn rejected_input_does_not_claim_the_key() {
    let app = app_with_db().await;
    // `validate` refuses an empty body before the command runs ...
    let bad = app
        .clone()
        .oneshot(create(Some("k"), json!({"body": ""})))
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    // ... and so does deserialization (missing field).
    let bad = app
        .clone()
        .oneshot(create(Some("k"), json!({})))
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    // The key was never claimed, so a corrected payload can use it.
    let ok = app
        .oneshot(create(Some("k"), json!({"body": "fixed"})))
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
}

fn delete(key: &str, id: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/api/v1/commands/note_delete")
        .header("content-type", "application/json")
        .header("idempotency-key", key)
        .body(Body::from(json!({ "id": id }).to_string()))
        .unwrap()
}

#[tokio::test]
async fn a_failure_while_running_is_stored_and_replayed() {
    // A failure from `run` may follow a side effect, so the key keeps it:
    // a retry replays the error instead of running the command again.
    let app = app_with_db().await;
    let first = app.clone().oneshot(delete("d", "missing")).await.unwrap();
    assert_eq!(first.status(), StatusCode::NOT_FOUND);
    let first_body = json_of(first).await;

    let again = app.oneshot(delete("d", "missing")).await.unwrap();
    assert_eq!(again.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        again.headers()["idempotent-replayed"],
        "true",
        "the stored failure is replayed"
    );
    assert_eq!(again.headers()["content-type"], "application/problem+json");
    assert_eq!(json_of(again).await, first_body);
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
