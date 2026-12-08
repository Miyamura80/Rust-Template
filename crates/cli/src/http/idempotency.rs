//! `Idempotency-Key` enforcement for mutating commands on the REST API.
//!
//! Policy (MCP-Template's `execute_idempotent`): the key is required (422 when
//! missing or too long); a completed retry with the same payload replays the
//! cached body (`idempotent-replayed: true`); the same key with another
//! payload is 422; a request still in flight is 409. A client error releases
//! the claim so the same key can be retried; an ambiguous failure keeps it.
//! The CLI and MCP transports are unaffected. Persistence lives in
//! `engine::idempotency`.

use super::problem::{insert_run_id, problem, status_for};
use super::AppState;
use axum::{
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use engine::idempotency::{request_hash, validate_key, Claim, IdempotencyStore};
use engine::types::ErrorCode;
use engine::Ctx;
use serde_json::Value;

/// Principal namespace for unauthenticated callers (auth disabled).
const ANONYMOUS: &str = "anonymous";

fn storage_error(run_id: &str, e: sqlx::Error) -> Response {
    tracing::error!(error = %e, "idempotency store failed");
    problem(
        StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::DependencyMissing,
        "the idempotency store is unavailable; retry the request".into(),
        Some(run_id),
    )
}

/// Run `name` at most once per `Idempotency-Key`.
pub(super) async fn run_idempotent(
    st: &AppState,
    name: &str,
    args: Value,
    cx: &Ctx<'_>,
    headers: &HeaderMap,
) -> Response {
    let run_id = cx.request_id.as_str();
    let key = match validate_key(headers.get("idempotency-key").and_then(|v| v.to_str().ok())) {
        Ok(k) => k,
        Err(msg) => {
            return problem(
                StatusCode::UNPROCESSABLE_ENTITY,
                ErrorCode::InvalidInput,
                msg,
                Some(run_id),
            )
        }
    };
    let db = match cx.db() {
        Ok(db) => db,
        Err(e) => return problem(status_for(&e), e.error_code(), e.to_string(), Some(run_id)),
    };
    let store = IdempotencyStore::new(db);
    let user = cx
        .identity
        .as_ref()
        .map_or(ANONYMOUS, |i| i.subject.as_str());
    let hash = request_hash(&args);

    match store.claim(user, name, &key, &hash).await {
        Err(e) => return storage_error(run_id, e),
        Ok(Claim::Acquired) => {}
        Ok(Claim::Replay { status, body }) => {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
            let mut resp = (status, Json(body)).into_response();
            insert_run_id(resp.headers_mut(), run_id);
            resp.headers_mut()
                .insert("idempotent-replayed", HeaderValue::from_static("true"));
            return resp;
        }
        Ok(Claim::PayloadMismatch) => {
            return problem(
                StatusCode::UNPROCESSABLE_ENTITY,
                ErrorCode::InvalidInput,
                "Idempotency-Key was already used with a different request payload".into(),
                Some(run_id),
            )
        }
        Ok(Claim::InFlight) => {
            return problem(
                StatusCode::CONFLICT,
                ErrorCode::Conflict,
                "a request with this Idempotency-Key is still in progress".into(),
                Some(run_id),
            )
        }
    }

    // We hold the claim: run the side effect exactly once. If the process dies
    // between the side effect and `complete`, the row stays in flight and
    // retries get 409 until the TTL sweep; inherent to idempotency over
    // external effects, bounded rather than prevented.
    let result = st.registry.call(name, args, cx).await;
    let resp = match result {
        Ok(value) => {
            if let Err(e) = store.complete(user, name, &key, 200, &value).await {
                // The side effect happened; report success but log loudly: a
                // retry will now see an in-flight row (409), never a re-run.
                tracing::error!(error = %e, "idempotency: caching the response failed");
            }
            let mut resp = Json(value).into_response();
            insert_run_id(resp.headers_mut(), run_id);
            resp
        }
        Err(e) => {
            if e.is_client_error() {
                if let Err(re) = store.release(user, name, &key).await {
                    tracing::error!(error = %re, "idempotency: releasing the claim failed");
                }
            }
            return problem(status_for(&e), e.error_code(), e.to_string(), Some(run_id));
        }
    };

    // Opportunistic TTL sweep on ~1% of successful claims (no scheduler ships
    // with the template); call `cleanup_expired` from a cron job instead if
    // you have one.
    if uuid::Uuid::new_v4().as_bytes()[0] < 3 {
        if let Err(e) = store.cleanup_expired().await {
            tracing::warn!(error = %e, "idempotency: cleanup failed");
        }
    }
    resp
}
