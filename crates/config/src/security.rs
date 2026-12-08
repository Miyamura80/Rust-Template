//! Request-guard settings for `appctl serve`. None of them is a secret, but
//! none is part of [`crate::FrontendConfig`] either.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// In-memory GCRA rate limiting on `/api/v1/commands*` and `/mcp`
/// (override via `APP__RATE_LIMIT__*`).
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct RateLimitConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Sustained rate per subject (API-key owner, OAuth `sub`, or client IP
    /// when auth is off).
    #[serde(default = "default_rpm")]
    pub requests_per_minute: u32,
    /// Requests a fresh subject may send back to back before the sustained
    /// rate applies.
    #[serde(default = "default_burst")]
    pub burst: u32,
    /// Upper bound on tracked subjects; idle buckets are evicted first.
    #[serde(default = "default_max_tracked")]
    pub max_tracked: usize,
    /// Key anonymous traffic by the first `X-Forwarded-For` hop instead of
    /// the socket peer. Only enable behind a proxy that overwrites it.
    #[serde(default)]
    pub trust_forwarded_for: bool,
}

fn default_true() -> bool {
    true
}
fn default_rpm() -> u32 {
    600
}
fn default_burst() -> u32 {
    60
}
fn default_max_tracked() -> usize {
    100_000
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            requests_per_minute: default_rpm(),
            burst: default_burst(),
            max_tracked: default_max_tracked(),
            trust_forwarded_for: false,
        }
    }
}

/// OAuth 2.1 resource-server mode for `/mcp` (MCP authorization spec,
/// RFC 9728). The template validates tokens; it never issues them.
/// Override via `APP__OAUTH__*`.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct OAuthConfig {
    #[serde(default)]
    pub enabled: bool,
    /// The authorization server's issuer identifier; JWT `iss` must equal it.
    #[serde(default)]
    pub issuer: String,
    /// Canonical URI of this MCP server (e.g. `https://api.example.com/mcp`).
    /// JWT `aud` must contain it; it is the metadata document's `resource`.
    #[serde(default)]
    pub resource: String,
    /// JWKS endpoint. Unset = discovered from the issuer's RFC 8414 / OIDC
    /// metadata.
    #[serde(default)]
    pub jwks_url: Option<String>,
    /// Advertised in the metadata document; empty = `[issuer]`.
    #[serde(default)]
    pub authorization_servers: Vec<String>,
    /// Advertised `scopes_supported`.
    #[serde(default = "default_scopes")]
    pub scopes_supported: Vec<String>,
    /// Authorization-server scope -> template scope (`services:read`,
    /// `services:execute`). Template scopes in a token map to themselves.
    #[serde(default)]
    pub scope_map: HashMap<String, String>,
    /// Keep accepting `sk_` API keys on `/mcp` next to JWTs.
    #[serde(default = "default_true")]
    pub allow_sk_keys: bool,
    /// How long a fetched JWKS is trusted before it is refetched.
    #[serde(default = "default_jwks_cache")]
    pub jwks_cache_secs: u64,
    /// Clock skew allowed on `exp` / `nbf`.
    #[serde(default = "default_leeway")]
    pub leeway_secs: u64,
}

fn default_scopes() -> Vec<String> {
    vec!["services:read".into(), "services:execute".into()]
}
fn default_jwks_cache() -> u64 {
    600
}
fn default_leeway() -> u64 {
    30
}

impl Default for OAuthConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            issuer: String::new(),
            resource: String::new(),
            jwks_url: None,
            authorization_servers: Vec::new(),
            scopes_supported: default_scopes(),
            scope_map: HashMap::new(),
            allow_sk_keys: true,
            jwks_cache_secs: default_jwks_cache(),
            leeway_secs: default_leeway(),
        }
    }
}
