//! Route handlers for `/healthz` and `/api/v1`.

use super::idempotency::run_idempotent;
use super::problem::{incoming_run_id, ok_json, ApiError};
use super::AppState;
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use engine::{CommandError, CommandSchema, Ctx, Identity, Surface};
use serde_json::{json, Value};

pub(super) async fn healthz() -> impl IntoResponse {
    Json(json!({ "status": "ok" }))
}

/// List commands exposed to the API, with their JSON Schemas (introspection).
pub(super) async fn list_commands(State(st): State<AppState>) -> impl IntoResponse {
    let schemas: Vec<CommandSchema> = st.registry.visible(Surface::Api).cloned().collect();
    Json(schemas)
}

/// Run a command. Body = `Input` JSON; response = bare `Output`. Mutating
/// commands go through the `Idempotency-Key` path.
pub(super) async fn run_command(
    State(st): State<AppState>,
    Path(name): Path<String>,
    identity: Option<Extension<Identity>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    // Unknown and CLI-only commands are the same 404 (don't leak the CLI
    // surface).
    let schema = st.registry.lookup(Surface::Api, &name)?;
    let args: Value = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| CommandError::InvalidInput(format!("invalid JSON body: {e}")))?
    };

    // Honor an inbound run/trace id if provided, else mint a fresh one.
    let mut cx = Ctx::new(&st.caps).with_identity(identity.map(|Extension(i)| i));
    if let Some(id) = incoming_run_id(&headers) {
        cx = cx.with_request_id(id);
    }
    if schema.mutating {
        return run_idempotent(&st, &name, args, &cx, &headers).await;
    }
    let run_id = cx.request_id.as_str();
    match st.registry.call(Surface::Api, &name, args, &cx).await {
        Ok(value) => Ok(ok_json(StatusCode::OK, value, run_id)),
        Err(e) => Err(ApiError::from(e).run_id(run_id)),
    }
}

/// Sanitized configuration for the frontend. Security boundary: `FrontendConfig`
/// never carries secrets (enforced + tested in `app-config`).
pub(super) async fn get_config() -> impl IntoResponse {
    Json(app_config::get_frontend_config())
}
