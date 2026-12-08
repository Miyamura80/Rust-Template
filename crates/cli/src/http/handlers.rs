//! Route handlers for `/healthz` and `/api/v1`.

use super::problem::{incoming_run_id, insert_run_id, problem, status_for};
use super::AppState;
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use engine::types::ErrorCode;
use engine::Ctx;
use serde_json::{json, Value};

pub(super) async fn healthz() -> impl IntoResponse {
    Json(json!({ "status": "ok" }))
}

/// List commands exposed to the API, with their JSON Schemas (introspection).
pub(super) async fn list_commands(State(st): State<AppState>) -> impl IntoResponse {
    let schemas: Vec<_> = st
        .registry
        .schemas()
        .into_iter()
        .filter(|s| s.expose.api)
        .collect();
    Json(schemas)
}

/// Run a command. Body = `Input` JSON; response = bare `Output`.
pub(super) async fn run_command(
    State(st): State<AppState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Only API-exposed commands are reachable over HTTP; anything else - unknown
    // or CLI-only - is a 404 with no distinction (don't leak the CLI surface).
    if !matches!(st.registry.schema(&name), Some(s) if s.expose.api) {
        return problem(
            StatusCode::NOT_FOUND,
            ErrorCode::InvalidInput,
            format!("unknown command: {name}"),
            None,
        );
    }

    let args: Value = if body.is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice(&body) {
            Ok(v) => v,
            Err(e) => {
                return problem(
                    StatusCode::BAD_REQUEST,
                    ErrorCode::InvalidInput,
                    format!("invalid JSON body: {e}"),
                    None,
                )
            }
        }
    };

    // Honor an inbound run/trace id if provided, else mint a fresh one.
    let mut cx = Ctx::new(&st.caps);
    if let Some(id) = incoming_run_id(&headers) {
        cx = cx.with_request_id(id);
    }
    let run_id = cx.request_id.clone();

    match st.registry.call(&name, args, &cx).await {
        Ok(value) => {
            let mut resp = Json(value).into_response();
            insert_run_id(resp.headers_mut(), &run_id);
            resp
        }
        Err(e) => {
            let code = e.error_code();
            problem(status_for(&e), code, e.to_string(), Some(&run_id))
        }
    }
}

/// Sanitized configuration for the frontend. Security boundary: `FrontendConfig`
/// never carries secrets (enforced + tested in `app-config`).
pub(super) async fn get_config() -> impl IntoResponse {
    Json(app_config::get_frontend_config())
}
