//! Request-guard settings for `appctl serve`. None of them is a secret, but
//! none is part of [`crate::FrontendConfig`] either.

use serde::{Deserialize, Serialize};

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
