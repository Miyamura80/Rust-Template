//! API-key middleware for `/api/v1/commands*` and `/mcp`.
//!
//! Accepts `X-API-KEY: sk_...` or `Authorization: Bearer sk_...` (what MCP
//! clients send). A valid key's [`engine::Identity`] goes into the request
//! extensions: REST handlers read it with `Extension<Identity>`, and the MCP
//! service reads it from the forwarded `http::request::Parts`. Scope checks
//! happen in `CommandRegistry::call`, the same for both transports.

use super::problem::problem;
use super::AppState;
use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::Next,
    response::Response,
};
use engine::auth::ApiKeyStore;
use engine::types::ErrorCode;

fn presented_key(headers: &HeaderMap) -> Option<&str> {
    if let Some(k) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        return Some(k.trim());
    }
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
}

fn unauthorized(message: &str) -> Response {
    let mut resp = problem(
        StatusCode::UNAUTHORIZED,
        ErrorCode::Unauthorized,
        message.into(),
        None,
    );
    resp.headers_mut()
        .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    resp
}

pub(super) async fn require_api_key(
    State(st): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    if !st.auth_required {
        return next.run(req).await;
    }
    let Some(raw) = presented_key(req.headers()).filter(|k| !k.is_empty()) else {
        return unauthorized("authentication required: send X-API-KEY or Authorization: Bearer");
    };
    let Some(db) = st.caps.db() else {
        return problem(
            StatusCode::SERVICE_UNAVAILABLE,
            ErrorCode::DependencyMissing,
            "auth is enabled but no database is configured".into(),
            None,
        );
    };
    match ApiKeyStore::new(db).validate(raw).await {
        Ok(Some(identity)) => {
            tracing::debug!(subject = %identity.subject, "authenticated");
            req.extensions_mut().insert(identity);
            next.run(req).await
        }
        Ok(None) => unauthorized("invalid, revoked or expired API key"),
        Err(e) => {
            tracing::error!(error = %e, "api key lookup failed");
            problem(
                StatusCode::SERVICE_UNAVAILABLE,
                ErrorCode::DependencyMissing,
                "the key store is unavailable; retry the request".into(),
                None,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_both_header_styles() {
        let mut h = HeaderMap::new();
        h.insert("x-api-key", HeaderValue::from_static("sk_a"));
        assert_eq!(presented_key(&h), Some("sk_a"));
        let mut h = HeaderMap::new();
        h.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer sk_b"),
        );
        assert_eq!(presented_key(&h), Some("sk_b"));
        assert_eq!(presented_key(&HeaderMap::new()), None);
    }
}
