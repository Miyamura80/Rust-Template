//! `Idempotency-Key` enforcement for mutating commands on the REST API.
//!
//! Policy (MCP-Template's `execute_idempotent`): the key is required (422 when
//! missing or too long); a completed retry with the same payload replays the
//! cached body (`idempotent-replayed: true`); the same key with another
//! payload is 422; a request still in flight is 409. Input the command
//! rejects before running (`Command::validate`) never claims the key, so a
//! corrected request can reuse it; a failure while running is stored and
//! replayed like a success, so the command never runs twice for one key.
//! The CLI and MCP transports are unaffected. Persistence lives in
//! `engine::idempotency`.

use super::problem::{insert_run_id, ok_json, problem_json, ApiError};
use super::AppState;
use axum::{
    http::{HeaderMap, HeaderValue, StatusCode},
    response::Response,
};
use engine::idempotency::{request_hash, validate_key, Claim, IdempotencyStore};
use engine::{CommandError, Ctx, Db, Surface};
use serde_json::Value;
use std::time::Duration;

/// How often [`spawn_sweeper`] deletes expired keys.
const SWEEP_EVERY: Duration = Duration::from_secs(60 * 60);

fn store_unavailable(e: sqlx::Error) -> CommandError {
    tracing::error!(error = %e, "idempotency store failed");
    CommandError::DependencyMissing(
        "the idempotency store is unavailable; retry the request".into(),
    )
}

/// Run `name` at most once per `Idempotency-Key`.
pub(super) async fn run_idempotent(
    st: &AppState,
    name: &str,
    args: Value,
    cx: &Ctx<'_>,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let run_id = cx.request_id.as_str();
    let fail = |e: ApiError| e.run_id(run_id);
    // The idempotency contract answers key problems with 422, not 400.
    let unprocessable = |msg: String| {
        fail(
            ApiError::from(CommandError::InvalidInput(msg))
                .with_status(StatusCode::UNPROCESSABLE_ENTITY),
        )
    };

    // Authorize before the store: a replay never reaches `registry.call`, so a
    // key without `services:execute` could otherwise read a cached write made
    // by another key of the same owner.
    st.registry
        .authorize(Surface::Api, name, cx)
        .map_err(|e| fail(e.into()))?;
    let key = validate_key(headers.get("idempotency-key").and_then(|v| v.to_str().ok()))
        .map_err(unprocessable)?;
    let store = IdempotencyStore::new(cx.db().map_err(|e| fail(e.into()))?);
    let user = cx.subject();
    let hash = request_hash(&args);
    let unavailable = |e| fail(store_unavailable(e).into());

    // A key already in use answers first (replay, 422 mismatch, 409), so an
    // invalid body cannot hide that the key names another request. For a
    // free key, input the command would refuse is rejected before claiming
    // it, so fixing the body and retrying with the same key works.
    let claim = match store
        .peek(user, name, &key, &hash)
        .await
        .map_err(unavailable)?
    {
        Some(taken) => taken,
        None => {
            st.registry
                .check_input(Surface::Api, name, &args)
                .map_err(|e| fail(e.into()))?;
            store
                .claim(user, name, &key, &hash)
                .await
                .map_err(unavailable)?
        }
    };
    match claim {
        Claim::Acquired => {}
        Claim::Replay { status, body } => {
            let status = StatusCode::from_u16(status).unwrap_or(StatusCode::OK);
            let mut resp = if status.is_success() {
                ok_json(status, body, run_id)
            } else {
                let mut r = problem_json(status, body);
                insert_run_id(r.headers_mut(), run_id);
                r
            };
            resp.headers_mut()
                .insert("idempotent-replayed", HeaderValue::from_static("true"));
            return Ok(resp);
        }
        Claim::PayloadMismatch => {
            return Err(unprocessable(
                "Idempotency-Key was already used with a different request payload".into(),
            ))
        }
        Claim::InFlight => {
            return Err(fail(
                CommandError::Conflict(
                    "a request with this Idempotency-Key is still in progress".into(),
                )
                .into(),
            ))
        }
    }

    // We hold the claim: run the side effect exactly once. If the process dies
    // between the side effect and `complete`, the row stays in flight and
    // retries get 409 until the TTL sweep; inherent to idempotency over
    // external effects, bounded rather than prevented.
    match st.registry.call(Surface::Api, name, args, cx).await {
        Ok(value) => {
            if let Err(e) = store.complete(user, name, &key, 200, &value).await {
                // The side effect happened; report success but log loudly: a
                // retry will now see an in-flight row (409), never a re-run.
                tracing::error!(error = %e, "idempotency: caching the response failed");
            }
            Ok(ok_json(StatusCode::OK, value, run_id))
        }
        Err(e) => {
            // The command ran and may have had a side effect before it
            // failed, so the failure is the key's outcome: a retry with the
            // same key replays it and never runs the command again.
            let err = fail(e.into());
            if let Err(se) = store
                .complete(user, name, &key, err.status().as_u16(), &err.body())
                .await
            {
                tracing::error!(error = %se, "idempotency: caching the error failed");
            }
            Err(err)
        }
    }
}

/// Delete expired idempotency keys every [`SWEEP_EVERY`] for the life of the
/// server. Off the request path; a deploy with its own scheduler can call
/// `IdempotencyStore::cleanup_expired` from there instead.
pub(crate) fn spawn_sweeper(db: Db) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SWEEP_EVERY);
        loop {
            tick.tick().await;
            match IdempotencyStore::new(&db).cleanup_expired().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(deleted = n, "idempotency: expired keys removed"),
                Err(e) => tracing::warn!(error = %e, "idempotency: cleanup failed"),
            }
        }
    });
}
