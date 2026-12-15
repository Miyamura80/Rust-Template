//! API-key middleware for `/api/v1/commands*` and `/mcp`.
//!
//! Accepts `X-API-KEY: sk_...` or `Authorization: Bearer sk_...` (what MCP
//! clients send). A valid key's [`engine::Identity`] goes into the request
//! extensions: REST handlers read it with `Extension<Identity>`, and the MCP
//! service reads it from the forwarded `http::request::Parts`. Scope checks
//! happen in `CommandRegistry::call`, the same for both transports.
//!
//! With `oauth.enabled`, `/mcp` uses [`require_mcp_auth`] instead: bearer
//! JWTs from the authorization server are accepted next to (or, with
//! `oauth.allow_sk_keys: false`, instead of) API keys, 401s carry the RFC
//! 9728 `resource_metadata` challenge, and a JWT whose scopes cannot run the
//! request is refused up front with 403 `insufficient_scope`.

use super::problem::ApiError;
use super::AppState;
use axum::{
    extract::{Request, State},
    http::{header, HeaderMap},
    middleware::Next,
    response::Response,
};
use engine::auth::ApiKeyStore;
use engine::{CommandError, Identity};
#[cfg(feature = "oauth")]
use {
    super::oauth::{ResourceServer, TokenError},
    axum::{body::Body, http::StatusCode},
    engine::auth::{has_scope, required_scope, KEY_PREFIX, SERVICES_READ},
    engine::Surface,
    std::sync::Arc,
};

#[cfg(feature = "oauth")]
/// Largest `/mcp` body buffered for the JWT scope pre-check.
const MAX_MCP_BODY: usize = 16 * 1024 * 1024;

fn presented_key(headers: &HeaderMap) -> Option<&str> {
    // An empty x-api-key is treated as absent, so it cannot mask a bearer.
    if let Some(k) = x_api_key(headers) {
        return Some(k);
    }
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .map(|(_, key)| key.trim())
}

fn x_api_key(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|k| !k.is_empty())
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
    let identity = api_key_identity(&st, raw)
        .await?
        .ok_or_else(|| unauthorized(BAD_KEY))?;
    tracing::debug!(subject = %identity.subject, "authenticated");
    req.extensions_mut().insert(identity);
    Ok(next.run(req).await)
}

const BAD_KEY: &str = "invalid, revoked or expired API key";

/// Resolve an API key; `Ok(None)` when it is unknown, revoked or expired.
async fn api_key_identity(st: &AppState, raw: &str) -> Result<Option<Identity>, ApiError> {
    let db = st.caps.db().ok_or_else(|| {
        CommandError::DependencyMissing("auth is enabled but no database is configured".into())
    })?;
    Ok(ApiKeyStore::new(db).validate(raw).await.map_err(|e| {
        tracing::error!(error = %e, "api key lookup failed");
        CommandError::DependencyMissing("the key store is unavailable; retry the request".into())
    })?)
}

/// State for [`require_mcp_auth`].
#[cfg(feature = "oauth")]
#[derive(Clone)]
pub(super) struct McpGate {
    pub st: AppState,
    pub oauth: Arc<ResourceServer>,
}

/// `/mcp` authentication in OAuth resource-server mode.
#[cfg(feature = "oauth")]
pub(super) async fn require_mcp_auth(
    State(g): State<McpGate>,
    mut req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let rs = &g.oauth;
    let challenge = |invalid: Option<&str>, msg: &str| {
        ApiError::from(CommandError::Unauthorized(msg.to_owned()))
            .with_header(header::WWW_AUTHENTICATE, rs.challenge_401(invalid))
    };
    let from_header = x_api_key(req.headers()).is_some();
    let Some(raw) = presented_key(req.headers())
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
    else {
        return Err(challenge(
            None,
            "authentication required: send Authorization: Bearer <access token>",
        ));
    };

    let identity = if from_header || raw.starts_with(KEY_PREFIX) {
        if !rs.allow_sk_keys() {
            return Err(challenge(
                Some("API keys are not accepted here"),
                "API keys are not accepted on /mcp; use an OAuth access token",
            ));
        }
        let id = api_key_identity(&g.st, &raw).await?;
        id.ok_or_else(|| challenge(Some(BAD_KEY), BAD_KEY))?
    } else {
        let id = rs.validate(&raw).await.map_err(|e| match e {
            TokenError::Invalid(why) => challenge(Some(why), why),
            TokenError::Unavailable => ApiError::from(CommandError::DependencyMissing(
                "the authorization server's keys are unavailable; retry the request".into(),
            )),
        })?;
        // Spec: insufficient scope is an HTTP 403 with a step-up challenge,
        // so check before rmcp turns it into a tool error.
        let (rebuilt, need) = needed_scope(&g.st, req).await?;
        req = rebuilt;
        if !has_scope(need, &id.scopes) {
            let desc = format!("this request needs the {need} scope");
            return Err(ApiError::from(CommandError::PermissionDenied(desc.clone()))
                .with_header(header::WWW_AUTHENTICATE, rs.challenge_403(need, &desc)));
        }
        id
    };
    tracing::debug!(subject = %identity.subject, "authenticated");
    req.extensions_mut().insert(identity);
    Ok(next.run(req).await)
}

/// The scope an MCP request needs: a `tools/call` of a mutating command
/// needs `services:execute`; anything else `services:read`. The body is
/// buffered and put back.
#[cfg(feature = "oauth")]
async fn needed_scope(st: &AppState, req: Request) -> Result<(Request, &'static str), ApiError> {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_MCP_BODY)
        .await
        .map_err(|_| {
            ApiError::from(CommandError::InvalidInput("request body too large".into()))
                .with_status(StatusCode::PAYLOAD_TOO_LARGE)
        })?;
    let mut need = SERVICES_READ;
    if let Ok(msg) = serde_json::from_slice::<serde_json::Value>(&bytes) {
        if msg["method"] == "tools/call" {
            if let Some(schema) = msg["params"]["name"]
                .as_str()
                .and_then(|n| st.registry.lookup(Surface::Mcp, n).ok())
            {
                need = required_scope(schema);
            }
        }
    }
    Ok((Request::from_parts(parts, Body::from(bytes)), need))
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
