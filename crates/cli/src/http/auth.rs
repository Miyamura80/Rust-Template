//! API-key middleware for `/api/v1/commands*` and `/mcp`.
//!
//! Accepts `X-API-KEY: sk_...` or `Authorization: Bearer sk_...` (what MCP
//! clients send). A valid key's [`engine::Identity`] goes into the request
//! extensions: REST handlers read it with `Extension<Identity>`, and the MCP
//! service reads it from the forwarded `http::request::Parts`. Scope checks
//! happen in `CommandRegistry::call`, the same for both transports.

use super::problem::ApiError;
use super::AppState;
use axum::{
    extract::{Request, State},
    http::{header, HeaderMap},
    middleware::Next,
    response::Response,
};
use engine::auth::ApiKeyStore;
use engine::CommandError;

fn presented_key(headers: &HeaderMap) -> Option<&str> {
    if let Some(k) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        return Some(k.trim());
    }
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, key)| key.trim())
}

fn unauthorized(message: &str) -> ApiError {
    CommandError::Unauthorized(message.into()).into()
}

pub(super) async fn require_api_key(
    State(st): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    if !st.auth_required {
        return Ok(next.run(req).await);
    }
    let Some(raw) = presented_key(req.headers()).filter(|k| !k.is_empty()) else {
        return Err(unauthorized(
            "authentication required: send X-API-KEY or Authorization: Bearer",
        ));
    };
    let db = st.caps.db().ok_or_else(|| {
        CommandError::DependencyMissing("auth is enabled but no database is configured".into())
    })?;
    let identity = ApiKeyStore::new(db)
        .validate(raw)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "api key lookup failed");
            CommandError::DependencyMissing(
                "the key store is unavailable; retry the request".into(),
            )
        })?
        .ok_or_else(|| unauthorized("invalid, revoked or expired API key"))?;
    tracing::debug!(subject = %identity.subject, "authenticated");
    req.extensions_mut().insert(identity);
    Ok(next.run(req).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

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
