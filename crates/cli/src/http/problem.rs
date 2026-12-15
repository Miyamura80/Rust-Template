//! Responses shared by the handlers: [`ApiError`], [`ok_json`] and the
//! `x-run-id` plumbing.
//!
//! Every failure is a [`CommandError`], so its HTTP status comes from one
//! function ([`status_for`]). The only exceptions are statuses a spec fixes
//! regardless of the error class (the idempotency contract's 422s, the rate
//! limiter's 429), set with [`ApiError::with_status`].

use axum::{
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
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
    /// Replaces the body's `code` when no `ErrorCode` fits (`RATE_LIMITED`).
    code: Option<&'static str>,
    /// Set after the defaults, so they win (e.g. a richer `WWW-Authenticate`).
    headers: Vec<(HeaderName, HeaderValue)>,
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

    pub(crate) fn with_header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.headers.push((name, value));
        self
    }

    /// `429 RATE_LIMITED` with `Retry-After` in whole seconds (at least 1).
    pub(crate) fn rate_limited(retry_after_secs: u64) -> Self {
        let secs = retry_after_secs.max(1);
        let mut e = Self::from(CommandError::Conflict(format!(
            "rate limit exceeded; retry after {secs}s"
        )))
        .with_status(StatusCode::TOO_MANY_REQUESTS)
        .with_header(header::RETRY_AFTER, HeaderValue::from(secs));
        e.code = Some("RATE_LIMITED");
        e
    }
}

impl From<CommandError> for ApiError {
    fn from(err: CommandError) -> Self {
        Self {
            status: status_for(&err),
            err,
            run_id: None,
            code: None,
            headers: Vec::new(),
        }
    }
}

impl ApiError {
    pub(crate) fn status(&self) -> StatusCode {
        self.status
    }

    /// The JSON body this error is sent with.
    pub(crate) fn body(&self) -> Value {
        let code = self.err.error_code();
        let message = match self.code {
            // The variant's prefix ("conflict: ") would contradict the code.
            Some(_) => self
                .err
                .to_string()
                .split_once(": ")
                .map_or_else(|| self.err.to_string(), |(_, rest)| rest.to_owned()),
            None => self.err.to_string(),
        };
        json!({ "error": { "code": self.code.unwrap_or(code.as_str()), "message": message } })
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let code = self.err.error_code();
        let mut resp = problem_json(self.status, self.body());
        if let Some(id) = &self.run_id {
            insert_run_id(resp.headers_mut(), id);
        }
        if code == ErrorCode::Unauthorized {
            resp.headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        for (name, value) in self.headers {
            resp.headers_mut().insert(name, value);
        }
        resp
    }
}

/// An error body as `application/problem+json`.
pub(crate) fn problem_json(status: StatusCode, body: Value) -> Response {
    let mut resp = (status, Json(body)).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    resp
}

/// A command's bare output, with `x-run-id`.
pub(crate) fn ok_json(status: StatusCode, value: Value, run_id: &str) -> Response {
    let mut resp = (status, Json(value)).into_response();
    insert_run_id(resp.headers_mut(), run_id);
    resp
}
