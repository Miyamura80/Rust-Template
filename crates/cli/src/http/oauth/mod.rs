//! OAuth 2.1 resource-server mode for `/mcp` (MCP authorization spec
//! 2025-11-25 and 2026-07-28; RFC 9728 Protected Resource Metadata; RFC 6750
//! challenges). Off unless `oauth.enabled`; the template never issues tokens.
//!
//! - Serves the metadata document at the path-suffixed well-known URI derived
//!   from `oauth.resource` (`/.well-known/oauth-protected-resource/mcp`) and
//!   at the root fallback MCP clients also probe.
//! - Validates bearer JWTs: signature against the authorization server's
//!   JWKS ([`jwks`]), `iss`, `aud` containing `oauth.resource`, `exp`/`nbf`,
//!   and maps token scopes onto `services:read` / `services:execute`.
//! - Builds the `WWW-Authenticate` challenges (401 with `resource_metadata`
//!   and `scope`; 403 `insufficient_scope`). The middleware that uses them is
//!   `super::auth::require_mcp_auth`.

mod jwks;

use app_config::OAuthConfig;
use axum::http::{HeaderValue, Uri};
use engine::auth::{SERVICES_EXECUTE, SERVICES_READ};
use engine::Identity;
use jsonwebtoken::{decode, decode_header, Algorithm, Validation};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::time::Duration;

pub(crate) const WELL_KNOWN: &str = "/.well-known/oauth-protected-resource";

/// Signature algorithms accepted from the authorization server. Asymmetric
/// only: an HMAC token would need a shared secret, and accepting one is the
/// classic algorithm-confusion hole.
const ALLOWED_ALGS: [Algorithm; 9] = [
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
    Algorithm::ES256,
    Algorithm::ES384,
    Algorithm::EdDSA,
];

/// Why a bearer token was refused.
#[derive(Debug)]
pub(crate) enum TokenError {
    /// 401 `invalid_token`; the text is safe to show (never upstream detail).
    Invalid(&'static str),
    /// 503: the JWKS could not be fetched.
    Unavailable,
}

pub(crate) struct ResourceServer {
    issuer: String,
    resource: String,
    metadata_url: String,
    /// Local paths the metadata document is served at.
    metadata_paths: Vec<String>,
    metadata: Value,
    scope_map: HashMap<String, String>,
    /// What the challenges ask for: an authorization-server scope that maps
    /// to `services:read` / `services:execute`, else the template name.
    read_scope: String,
    execute_scope: String,
    allow_sk_keys: bool,
    leeway: u64,
    jwks: jwks::JwksCache,
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    #[serde(default)]
    scope: Option<String>,
    /// Some servers (Entra, Okta) send `scp` as a list or string instead.
    #[serde(default)]
    scp: Option<Scp>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Scp {
    One(String),
    Many(Vec<String>),
}

impl ResourceServer {
    /// `Ok(None)` when OAuth is off; `Err` on a config that cannot work.
    pub(crate) fn from_config(cfg: &OAuthConfig) -> Result<Option<Self>, String> {
        if !cfg.enabled {
            return Ok(None);
        }
        if let Some(u) = cfg
            .jwks_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        {
            jwks::check_fetch_url("oauth.jwks_url", u)?;
        }
        let jwks = jwks::JwksCache::new(
            cfg.jwks_url.as_deref(),
            cfg.issuer.trim(),
            Duration::from_secs(cfg.jwks_cache_secs.max(1)),
        );
        Self::build(cfg, jwks).map(Some)
    }

    #[cfg(test)]
    pub(crate) fn with_jwks(
        cfg: &OAuthConfig,
        set: jsonwebtoken::jwk::JwkSet,
    ) -> Result<Self, String> {
        Self::build(cfg, jwks::JwksCache::fixed(set))
    }

    fn build(cfg: &OAuthConfig, jwks: jwks::JwksCache) -> Result<Self, String> {
        let issuer = cfg.issuer.trim().to_owned();
        check_url("oauth.issuer", &issuer)?;
        // The resource identifier stays exactly as configured: clients compare
        // it with the URL they called, and it is the JWT audience.
        let resource = cfg.resource.trim().to_owned();
        let uri = check_url("oauth.resource", &resource)?;
        let scheme = uri.scheme_str().unwrap_or("https");
        let authority = uri.authority().map(|a| a.as_str()).unwrap_or_default();
        // RFC 9728 section 3.1: insert the well-known segment between host and
        // path. Only a bare `/` path is dropped; a trailing slash on a longer
        // path is part of the identifier, so it stays.
        let path = match uri.path() {
            "/" => "",
            p => p,
        };
        let metadata_url = format!("{scheme}://{authority}{WELL_KNOWN}{path}");
        let mut metadata_paths = vec![format!("{WELL_KNOWN}{path}")];
        if !path.is_empty() {
            metadata_paths.push(WELL_KNOWN.to_owned());
        }
        // A scope_map target outside the template scopes (e.g. `*`) would
        // grant more than the two documented permissions.
        if let Some((from, to)) = cfg
            .scope_map
            .iter()
            .find(|(_, to)| ![SERVICES_READ, SERVICES_EXECUTE].contains(&to.as_str()))
        {
            return Err(format!(
                "oauth.scope_map: {from:?} maps to {to:?}; targets must be {SERVICES_READ} or {SERVICES_EXECUTE}"
            ));
        }
        let servers = if cfg.authorization_servers.is_empty() {
            vec![issuer.clone()]
        } else {
            cfg.authorization_servers.clone()
        };
        let metadata = json!({
            "resource": resource,
            "authorization_servers": servers,
            "scopes_supported": scopes_supported(cfg),
            "bearer_methods_supported": ["header"],
        });
        Ok(Self {
            issuer,
            resource,
            metadata_url,
            metadata_paths,
            metadata,
            scope_map: cfg.scope_map.clone(),
            read_scope: advertised(cfg, SERVICES_READ),
            execute_scope: advertised(cfg, SERVICES_EXECUTE),
            allow_sk_keys: cfg.allow_sk_keys,
            leeway: cfg.leeway_secs,
            jwks,
        })
    }

    pub(crate) fn metadata(&self) -> &Value {
        &self.metadata
    }

    pub(crate) fn metadata_paths(&self) -> &[String] {
        &self.metadata_paths
    }

    pub(crate) fn allow_sk_keys(&self) -> bool {
        self.allow_sk_keys
    }

    /// Validate a bearer JWT and map it to an [`Identity`] (`sub` + template
    /// scopes).
    pub(crate) async fn validate(&self, token: &str) -> Result<Identity, TokenError> {
        let header = decode_header(token).map_err(|_| TokenError::Invalid("malformed token"))?;
        if !ALLOWED_ALGS.contains(&header.alg) {
            return Err(TokenError::Invalid("unsupported token algorithm"));
        }
        let key = self
            .jwks
            .key_for(header.kid.as_deref(), header.alg)
            .await
            .map_err(|e| match e {
                jwks::KeyError::Unknown => TokenError::Invalid("unknown signing key"),
                jwks::KeyError::Unavailable => TokenError::Unavailable,
            })?;
        let mut v = Validation::new(header.alg);
        v.set_issuer(&[&self.issuer]);
        v.set_audience(&[&self.resource]);
        v.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        v.validate_nbf = true;
        v.leeway = self.leeway;
        let claims = decode::<Claims>(token, &key, &v)
            .map_err(|e| {
                use jsonwebtoken::errors::ErrorKind as K;
                TokenError::Invalid(match e.kind() {
                    K::ExpiredSignature => "token expired",
                    K::ImmatureSignature => "token not yet valid",
                    K::InvalidAudience => "token audience is not this resource",
                    K::InvalidIssuer => "token issuer is not trusted",
                    K::InvalidSignature => "bad token signature",
                    _ => "invalid token",
                })
            })?
            .claims;
        // An empty `sub` would make every such token the same caller.
        if claims.sub.trim().is_empty() {
            return Err(TokenError::Invalid("token has no subject"));
        }
        Ok(Identity {
            subject: claims.sub,
            scopes: self.map_scopes(&claims.scope, &claims.scp),
        })
    }

    /// Token scopes -> template scopes. Unmapped scopes are dropped (so an
    /// authorization server's `*` never becomes ours), and `services:execute`
    /// implies `services:read` (the spec's scope hierarchy rule).
    fn map_scopes(&self, scope: &Option<String>, scp: &Option<Scp>) -> Vec<String> {
        let raw: Vec<&str> = match (scope, scp) {
            (Some(s), _) => s.split_whitespace().collect(),
            (None, Some(Scp::One(s))) => s.split_whitespace().collect(),
            (None, Some(Scp::Many(v))) => v.iter().map(String::as_str).collect(),
            (None, None) => Vec::new(),
        };
        let mut out: Vec<String> = raw
            .into_iter()
            .filter_map(|s| match self.scope_map.get(s) {
                Some(m) => Some(m.clone()),
                None => [SERVICES_READ, SERVICES_EXECUTE, "services:*"]
                    .contains(&s)
                    .then(|| s.to_owned()),
            })
            .collect();
        if out.iter().any(|s| s == SERVICES_EXECUTE) {
            out.push(SERVICES_READ.to_owned());
        }
        out.sort();
        out.dedup();
        out
    }

    /// `WWW-Authenticate` for a 401: `resource_metadata` and the scope a
    /// first token needs; `error="invalid_token"` when one was presented.
    pub(crate) fn challenge_401(&self, invalid: Option<&str>) -> HeaderValue {
        let mut params = vec![
            ("resource_metadata", self.metadata_url.as_str()),
            ("scope", self.read_scope.as_str()),
        ];
        if let Some(desc) = invalid {
            params.push(("error", "invalid_token"));
            params.push(("error_description", desc));
        }
        bearer(&params)
    }

    /// `WWW-Authenticate` for a 403 `insufficient_scope`.
    /// `scope` is the template scope needed; the challenge names the
    /// authorization-server scope that grants it.
    pub(crate) fn challenge_403(&self, scope: &str, desc: &str) -> HeaderValue {
        let scope = match scope {
            SERVICES_READ => self.read_scope.as_str(),
            SERVICES_EXECUTE => self.execute_scope.as_str(),
            other => other,
        };
        bearer(&[
            ("error", "insufficient_scope"),
            ("scope", scope),
            ("resource_metadata", &self.metadata_url),
            ("error_description", desc),
        ])
    }
}

/// `scopes_supported` as configured, except that with the default (the
/// template names) each template scope a `scope_map` entry grants is replaced
/// by the keys that map to it: an issuer with its own scope names does not
/// grant the template ones. A template scope no entry grants stays, since
/// clients still request it by its own name.
fn scopes_supported(cfg: &OAuthConfig) -> Vec<String> {
    let default = OAuthConfig::default().scopes_supported;
    if cfg.scope_map.is_empty() || cfg.scopes_supported != default {
        return cfg.scopes_supported.clone();
    }
    let mapped = |t: &String| cfg.scope_map.values().any(|m| m == t);
    let mut keys: Vec<String> = cfg.scope_map.keys().cloned().collect();
    keys.sort();
    // A template name used as a key is already among the keys.
    let kept = default
        .into_iter()
        .filter(|t| !mapped(t) && !cfg.scope_map.contains_key(t));
    kept.chain(keys).collect()
}

/// The authorization-server scope a client should request for `template`.
/// A `scope_map` entry that maps to it wins (the advertised one first, else
/// the alphabetically first), since an issuer with its own scope names may not
/// know the template names; with no such entry, the template name itself.
fn advertised(cfg: &OAuthConfig, template: &str) -> String {
    let maps = |s: &String| cfg.scope_map.get(s).is_some_and(|m| m == template);
    if let Some(s) = cfg.scopes_supported.iter().find(|s| maps(s)) {
        return s.clone();
    }
    let mut mapped: Vec<&String> = cfg.scope_map.keys().filter(|s| maps(s)).collect();
    mapped.sort();
    mapped
        .first()
        .map_or_else(|| template.to_owned(), |s| (*s).clone())
}

/// `Bearer k="v", ...` with quoted-string values (RFC 6750 section 3).
fn bearer(params: &[(&str, &str)]) -> HeaderValue {
    let body: Vec<String> = params
        .iter()
        .map(|(k, v)| {
            let v: String = v
                .chars()
                .filter(|c| *c != '"' && *c != '\\' && !c.is_control())
                .collect();
            format!("{k}=\"{v}\"")
        })
        .collect();
    HeaderValue::from_str(&format!("Bearer {}", body.join(", ")))
        .unwrap_or_else(|_| HeaderValue::from_static("Bearer"))
}

/// An absolute `https` URL (plain `http` only for loopback) with no fragment
/// or query, as RFC 8707 / RFC 9728 require of resource and issuer ids.
fn check_url(key: &str, value: &str) -> Result<Uri, String> {
    let bad = |why: &str| Err(format!("{key} {why} (got {value:?})"));
    if value.is_empty() {
        return bad("must be set when oauth.enabled is true");
    }
    if value.contains('#') || value.contains('?') {
        return bad("must not have a query or fragment");
    }
    let Ok(uri) = value.parse::<Uri>() else {
        return bad("is not a URL");
    };
    let host = uri.host().unwrap_or_default();
    let loopback = matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1");
    match uri.scheme_str() {
        Some("https") => Ok(uri),
        Some("http") if loopback => Ok(uri),
        _ => bad("must be an https URL (http only for localhost)"),
    }
}

#[cfg(test)]
mod tests;
