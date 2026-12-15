//! MCP transport settings.

use serde::{Deserialize, Serialize};

/// MCP transport settings (`/mcp` on `appctl serve`, and `appctl mcp`).
#[derive(Deserialize, Serialize, Clone, Default)]
pub struct McpConfig {
    /// `Host` header values accepted on `/mcp` besides loopback (the
    /// DNS-rebinding guard). Add the public hostname when deploying.
    #[serde(default)]
    pub allowed_hosts: Vec<String>,
    /// Browser `Origin`s accepted on `/mcp`; empty disables Origin checks.
    #[serde(default)]
    pub allowed_origins: Vec<String>,
    /// `instructions` sent to MCP clients at initialization.
    #[serde(default)]
    pub instructions: Option<String>,
    /// Serve every tool headless (no elicitation, apps or extra content).
    #[serde(default)]
    pub disable_enhancers: bool,
    /// Keep enhancers but attach no `ui://` apps (for a host that renders
    /// them badly).
    #[serde(default)]
    pub disable_apps: bool,
    /// HMAC key (32+ bytes) sealing the `requestState` of 2026-07-28
    /// elicitation rounds. Unset = random per process, so a pending question
    /// does not survive a restart or move between replicas; set the same key
    /// on every replica. Secret: never serialized. `APP__MCP__REQUEST_STATE_KEY`.
    #[serde(default, skip_serializing)]
    pub request_state_key: Option<String>,
    /// How long the user has to answer a question asked in rounds (`None`
    /// = the MCP crate's default, 10 minutes).
    #[serde(default)]
    pub request_state_ttl_secs: Option<u64>,
}

impl McpConfig {
    /// The configured `requestState` key, or `None` when unset or blank.
    pub fn request_state_key(&self) -> Option<&[u8]> {
        self.request_state_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::as_bytes)
    }
}

// Manual Debug: the requestState key is a secret and must not reach logs.
impl std::fmt::Debug for McpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpConfig")
            .field("allowed_hosts", &self.allowed_hosts)
            .field("allowed_origins", &self.allowed_origins)
            .field("instructions", &self.instructions)
            .field("disable_enhancers", &self.disable_enhancers)
            .field("disable_apps", &self.disable_apps)
            .field(
                "request_state_key",
                &self.request_state_key.as_ref().map(|_| "<redacted>"),
            )
            .field("request_state_ttl_secs", &self.request_state_ttl_secs)
            .finish()
    }
}
