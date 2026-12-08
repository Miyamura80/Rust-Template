//! Error bodies and `x-run-id` plumbing shared by the handlers.

use axum::{
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use engine::types::ErrorCode;
use engine::CommandError;
use serde_json::json;

pub(crate) fn incoming_run_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-run-id")
        .or_else(|| headers.get("x-request-id"))
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

pub(crate) fn insert_run_id(headers: &mut HeaderMap, run_id: &str) {
    if let Ok(v) = HeaderValue::from_str(run_id) {
        headers.insert("x-run-id", v);
    }
}

/// Map a command error onto an HTTP status.
pub(crate) fn status_for(err: &CommandError) -> StatusCode {
    match err.error_code() {
        ErrorCode::InvalidInput => StatusCode::BAD_REQUEST,
        ErrorCode::NotFound => StatusCode::NOT_FOUND,
        ErrorCode::Unauthorized => StatusCode::UNAUTHORIZED,
        ErrorCode::PermissionDenied => StatusCode::FORBIDDEN,
        ErrorCode::Conflict => StatusCode::CONFLICT,
        ErrorCode::Unsupported => StatusCode::UNPROCESSABLE_ENTITY,
        ErrorCode::DependencyMissing => StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::NetworkError => StatusCode::BAD_GATEWAY,
        ErrorCode::Timeout => StatusCode::GATEWAY_TIMEOUT,
        ErrorCode::Unimplemented => StatusCode::NOT_IMPLEMENTED,
        ErrorCode::IoError | ErrorCode::InternalError => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// A small RFC-7807-ish problem body: `{ "error": { "code", "message" } }`.
pub(crate) fn problem(
    status: StatusCode,
    code: ErrorCode,
    message: String,
    run_id: Option<&str>,
) -> Response {
    let body = Json(json!({ "error": { "code": code.to_string(), "message": message } }));
    let mut resp = (status, body).into_response();
    if let Some(id) = run_id {
        insert_run_id(resp.headers_mut(), id);
    }
    resp
}
