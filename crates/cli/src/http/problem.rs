//! Responses shared by the handlers: [`ApiError`], [`ok_json`] and the
//! `x-run-id` plumbing.
//!
//! Every failure is a [`CommandError`], so its HTTP status comes from one
//! function ([`status_for`]). The only exceptions are statuses a spec fixes
//! regardless of the error class (the idempotency contract's 422s), set with
//! [`ApiError::with_status`].

use axum::{
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use engine::{CommandError, ErrorCode};
use serde_json::{json, Value};

pub(crate) fn incoming_run_id(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-run-id")
        .or_else(|| headers.get("x-request-id"))
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

fn insert_run_id(headers: &mut HeaderMap, run_id: &str) {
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
        ErrorCode::DependencyMissing => StatusCode::SERVICE_UNAVAILABLE,
        ErrorCode::NetworkError => StatusCode::BAD_GATEWAY,
        ErrorCode::Timeout => StatusCode::GATEWAY_TIMEOUT,
        ErrorCode::InternalError => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

/// An error response: `{ "error": { "code", "message" } }`, plus `x-run-id`
/// when known and a `WWW-Authenticate` challenge on 401.
#[derive(Debug)]
pub(crate) struct ApiError {
    err: CommandError,
    status: StatusCode,
    run_id: Option<String>,
}

impl ApiError {
    /// Override the status [`status_for`] picked. Only for statuses a spec
    /// mandates; anything else should be a different `CommandError`.
    pub(crate) fn with_status(mut self, status: StatusCode) -> Self {
        self.status = status;
        self
    }

    pub(crate) fn run_id(mut self, run_id: &str) -> Self {
        self.run_id = Some(run_id.to_owned());
        self
    }
}

impl From<CommandError> for ApiError {
    fn from(err: CommandError) -> Self {
        Self {
            status: status_for(&err),
            err,
            run_id: None,
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let code = self.err.error_code();
        let body = json!({ "error": { "code": code.as_str(), "message": self.err.to_string() } });
        let mut resp = (self.status, Json(body)).into_response();
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        if let Some(id) = &self.run_id {
            insert_run_id(resp.headers_mut(), id);
        }
        if code == ErrorCode::Unauthorized {
            resp.headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        resp
    }
}

/// A command's bare output, with `x-run-id`.
pub(crate) fn ok_json(status: StatusCode, value: Value, run_id: &str) -> Response {
    let mut resp = (status, Json(value)).into_response();
    insert_run_id(resp.headers_mut(), run_id);
    resp
}
