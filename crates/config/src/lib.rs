//! Application configuration, shared across every transport (CLI, HTTP API,
//! and future MCP).
//!
//! [`AppConfig`] is the full config including secret credentials;
//! [`FrontendConfig`] is the sanitized projection safe to expose over HTTP. The
//! sanitizer is a **security boundary** - no secret field may ever cross it
//! (enforced by `#[serde(skip_serializing)]` and covered by tests here). Config
//! loads from `global_config.yaml` (next to this crate, or `APP_CONFIG_PATH`),
//! layered with optional `production_config.yaml` / `.global_config.yaml`, then
//! overridden by `APP__`-prefixed env vars.

use config::{Config, ConfigError, Environment, File};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::RwLock;

mod security;
pub use security::{OAuthConfig, RateLimitConfig};

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct AppConfig {
    pub model_name: String,
    pub dot_global_config_health_check: bool,
    #[serde(default = "default_dev_env")]
    pub dev_env: String,

    pub example_parent: ExampleParent,
    pub default_llm: DefaultLlm,
    pub llm_config: LlmConfig,
    pub logging: LoggingConfig,
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub mcp: McpConfig,
    #[serde(default)]
    pub database: DatabaseConfig,
    #[serde(default)]
    pub auth: AuthConfig,
    #[serde(default)]
    pub rate_limit: RateLimitConfig,
    #[serde(default)]
    pub oauth: OAuthConfig,
    #[serde(default)]
    pub features: HashMap<String, bool>,

    // Secret credentials - never serialized (`skip_serializing` = the security
    // boundary; see the sanitization test). Read via the accessors below.
    #[serde(skip_serializing)]
    pub openai_api_key: Option<String>,
    #[serde(skip_serializing)]
    pub anthropic_api_key: Option<String>,
    #[serde(skip_serializing)]
    pub groq_api_key: Option<String>,
    #[serde(skip_serializing)]
    pub perplexity_api_key: Option<String>,
    #[serde(skip_serializing)]
    pub gemini_api_key: Option<String>,
}

impl AppConfig {
    pub fn openai_api_key(&self) -> Option<&str> {
        self.openai_api_key.as_deref()
    }
    pub fn anthropic_api_key(&self) -> Option<&str> {
        self.anthropic_api_key.as_deref()
    }
    pub fn groq_api_key(&self) -> Option<&str> {
        self.groq_api_key.as_deref()
    }
    pub fn perplexity_api_key(&self) -> Option<&str> {
        self.perplexity_api_key.as_deref()
    }
    pub fn gemini_api_key(&self) -> Option<&str> {
        self.gemini_api_key.as_deref()
    }
}

/// A sanitized version of the configuration intended for exposure to the frontend.
/// This strictly excludes sensitive information like API keys.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct FrontendConfig {
    pub model_name: String,
    pub dot_global_config_health_check: bool,
    pub dev_env: String,
    pub example_parent: ExampleParent,
    pub default_llm: DefaultLlm,
    pub llm_config: LlmConfig,
    pub features: HashMap<String, bool>,
}

impl From<&AppConfig> for FrontendConfig {
    fn from(config: &AppConfig) -> Self {
        Self {
            model_name: config.model_name.clone(),
            dot_global_config_health_check: config.dot_global_config_health_check,
            dev_env: config.dev_env.clone(),
            example_parent: config.example_parent.clone(),
            default_llm: config.default_llm.clone(),
            llm_config: config.llm_config.clone(),
            features: config.features.clone(),
        }
    }
}

fn default_dev_env() -> String {
    "dev".to_string()
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ExampleParent {
    pub example_child: String,
}

/// HTTP server settings for `appctl serve` (override via `APP__SERVER__*`).
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    /// HTTP request timeout in seconds (`None` → 30s).
    #[serde(default)]
    pub request_timeout_secs: Option<u64>,
    /// Allowed CORS origins; empty = permissive dev default, else locks the API.
    #[serde(default)]
    pub cors_allow_origins: Vec<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 8080,
            request_timeout_secs: None,
            cors_allow_origins: Vec::new(),
        }
    }
}

/// API-key authentication on `/api/v1/commands` and `/mcp`.
#[derive(Debug, Deserialize, Serialize, Clone, Default)]
pub struct AuthConfig {
    /// `None` (unset) = required everywhere except `dev_env: dev`, so a
    /// production deploy is never open by accident.
    #[serde(default)]
    pub enabled: Option<bool>,
}

impl AppConfig {
    /// `dev_env: dev`: local development, where open defaults are fine.
    pub fn is_dev(&self) -> bool {
        self.dev_env == "dev"
    }

    /// Whether callers must present an API key.
    pub fn auth_enabled(&self) -> bool {
        self.auth.enabled.unwrap_or(!self.is_dev())
    }

    /// Settings that are fine in dev but unsafe in a deploy. `appctl serve`
    /// prints them at startup and `doctor` reports them; empty in dev.
    pub fn production_warnings(&self) -> Vec<&'static str> {
        if self.is_dev() {
            return Vec::new();
        }
        let mut warnings = Vec::new();
        if !self.auth_enabled() {
            warnings.push("API-key auth is disabled outside dev, so anyone can call /api/v1 and /mcp; unset auth.enabled");
        }
        if !self.rate_limit.enabled {
            warnings.push("rate limiting is disabled; unset rate_limit.enabled");
        } else if self.rate_limit.requests_per_minute == 0 {
            warnings.push("rate_limit.requests_per_minute is 0, which disables rate limiting");
        }
        if self.mcp.request_state_key().is_some_and(|k| k.len() < 32) {
            warnings.push("mcp.request_state_key is shorter than 32 bytes and will be ignored");
        }
        if self.server.cors_allow_origins.is_empty() {
            warnings.push("CORS is permissive (any origin); set server.cors_allow_origins");
        }
        warnings
    }
}

/// Database settings. SQLite or Postgres, picked by the URL scheme.
#[derive(Deserialize, Serialize, Clone)]
pub struct DatabaseConfig {
    /// `sqlite://data/app.db?mode=rwc`, `sqlite::memory:` or
    /// `postgres://user:pass@host/db`. Empty disables the database. Never
    /// serialized: a Postgres URL usually carries a password. Override with
    /// `APP__DATABASE__URL`.
    #[serde(default, skip_serializing)]
    pub url: Option<String>,
    #[serde(default = "default_max_connections")]
    pub max_connections: u32,
}

fn default_max_connections() -> u32 {
    5
}

// Hand-written so a Postgres password in `url` never reaches debug output.
impl std::fmt::Debug for DatabaseConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DatabaseConfig")
            .field("url", &self.url.as_ref().map(|_| "<redacted>"))
            .field("max_connections", &self.max_connections)
            .finish()
    }
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: None,
            max_connections: default_max_connections(),
        }
    }
}

impl DatabaseConfig {
    /// The configured URL, or `None` when unset or blank.
    pub fn url(&self) -> Option<&str> {
        self.url.as_deref().map(str::trim).filter(|u| !u.is_empty())
    }
}

/// MCP transport settings (`/mcp` on `appctl serve`, and `appctl mcp`).
#[derive(Debug, Deserialize, Serialize, Clone, Default)]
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

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct DefaultLlm {
    pub default_model: String,
    pub fallback_model: Option<String>,
    pub default_temperature: f32,
    pub default_max_tokens: i32,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct LlmConfig {
    pub cache_enabled: bool,
    pub retry: RetryConfig,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct RetryConfig {
    pub max_attempts: i32,
    pub min_wait_seconds: i32,
    pub max_wait_seconds: i32,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct LoggingConfig {
    pub verbose: bool,
    pub format: LoggingFormatConfig,
    pub levels: LoggingLevelsConfig,
    #[serde(default)]
    pub redaction: RedactionConfig,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct LoggingFormatConfig {
    pub show_time: bool,
    pub show_session_id: bool,
    pub location: LoggingLocationConfig,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct LoggingLocationConfig {
    pub enabled: bool,
    pub show_file: bool,
    pub show_function: bool,
    pub show_line: bool,
    pub show_for_info: bool,
    pub show_for_debug: bool,
    pub show_for_warning: bool,
    pub show_for_error: bool,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct LoggingLevelsConfig {
    pub debug: bool,
    pub info: bool,
    pub warning: bool,
    pub error: bool,
    pub critical: bool,
}

#[derive(Debug, Deserialize, Serialize, Default, Clone)]
pub struct RedactionConfig {
    #[serde(default = "true_default")]
    pub enabled: bool,
    #[serde(default = "true_default")]
    pub use_default_pii: bool,
    #[serde(default)]
    pub patterns: Vec<RedactionPattern>,
}

fn true_default() -> bool {
    true
}

#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct RedactionPattern {
    pub name: String,
    pub regex: String,
    pub placeholder: String,
}

#[derive(Clone, Copy)]
struct ConfigStorage {
    app: &'static AppConfig,
    frontend: &'static FrontendConfig,
}

static CONFIG_STORAGE: RwLock<Option<ConfigStorage>> = RwLock::new(None);

fn try_get_config_storage() -> Result<ConfigStorage, ConfigError> {
    if let Some(storage) = *CONFIG_STORAGE.read().unwrap() {
        return Ok(storage);
    }

    let mut write = CONFIG_STORAGE.write().unwrap();
    if let Some(storage) = *write {
        return Ok(storage);
    }

    let app_config = load_config()?;
    let frontend_config = FrontendConfig::from(&app_config);

    let app_cfg = Box::leak(Box::new(app_config));
    let frontend_cfg = Box::leak(Box::new(frontend_config));

    let storage = ConfigStorage {
        app: app_cfg,
        frontend: frontend_cfg,
    };
    *write = Some(storage);
    Ok(storage)
}

fn get_config_storage() -> ConfigStorage {
    try_get_config_storage().unwrap_or_else(|e| {
        panic!(
            "Failed to load configuration: {e}\n\
             Ensure `global_config.yaml` exists next to the `app-config` crate, \
             or set `APP_CONFIG_PATH` to point at your config file."
        )
    })
}

/// Fallible config accessor for callers that want to handle a missing/malformed
/// config file gracefully (e.g. print a friendly error and exit) instead of
/// panicking like [`get_config`]. Initialization is shared: the first successful
/// call caches the config for both accessors.
pub fn try_get_config() -> Result<&'static AppConfig, ConfigError> {
    Ok(try_get_config_storage()?.app)
}

pub fn get_config() -> &'static AppConfig {
    get_config_storage().app
}

pub fn get_frontend_config() -> &'static FrontendConfig {
    get_config_storage().frontend
}

#[cfg(test)]
pub fn reset_config() {
    let mut write = CONFIG_STORAGE.write().unwrap();
    *write = None;
}

/// Re-read every config layer and swap the cached config. Call after writing
/// the local override file (the `config_set` command does). The previous
/// config stays leaked, so `&'static` references held elsewhere stay valid;
/// reloads are rare operator actions, so the leak is bounded in practice.
pub fn reload_config() -> Result<&'static AppConfig, ConfigError> {
    let app_config = load_config()?;
    let frontend_config = FrontendConfig::from(&app_config);
    let storage = ConfigStorage {
        app: Box::leak(Box::new(app_config)),
        frontend: Box::leak(Box::new(frontend_config)),
    };
    *CONFIG_STORAGE.write().unwrap() = Some(storage);
    Ok(storage.app)
}

/// The primary config file: `APP_CONFIG_PATH`, else `global_config.yaml` next
/// to this crate.
pub fn config_path() -> std::path::PathBuf {
    std::env::var("APP_CONFIG_PATH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| config_base_dir().join("global_config.yaml"))
}

/// The git-ignored local override layer (`.global_config.yaml` next to
/// [`config_path`]). `config_set` writes here; it beats the YAML layers but
/// loses to `APP__` env vars.
pub fn local_override_path() -> std::path::PathBuf {
    config_path()
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join(".global_config.yaml")
}

/// Directory config files resolve against: this crate's dir
/// (`CARGO_MANIFEST_DIR`) for `cargo run`/`test`; a deployed binary should set
/// `APP_CONFIG_PATH` instead (sibling overrides resolve next to that file).
fn config_base_dir() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn load_config() -> Result<AppConfig, ConfigError> {
    load_config_with_local(&local_override_path())
}

/// Load every layer as usual, but read the local override layer from
/// `candidate` instead of the live file. `config_set` uses this to validate
/// a new override before it replaces the live one, so a rejected value is
/// never visible to other processes.
pub fn validate_local_override(candidate: &std::path::Path) -> Result<(), ConfigError> {
    load_config_with_local(candidate).map(|_| ())
}

fn load_config_with_local(local_config_path: &std::path::Path) -> Result<AppConfig, ConfigError> {
    // `APP_CONFIG_PATH` (full path to the primary YAML) overrides the default
    // location; production/local overrides are resolved next to it.
    let config_path = config_path();

    let config_dir = config_path
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."));

    let prod_config_path = config_dir.join("production_config.yaml");

    let builder = Config::builder()
        // Load default config (mandatory)
        .add_source(File::from(config_path).required(true))
        // Load production config if in prod
        .add_source(File::from(prod_config_path).required(false))
        // Load local override
        .add_source(File::from(local_config_path.to_path_buf()).required(false))
        // Load environment variables
        // Map nested env vars like APP__LOGGING__VERBOSE=true
        .add_source(Environment::with_prefix("APP").separator("__"));

    // List settings come from one comma-separated env var
    // (APP__MCP__ALLOWED_HOSTS=a.com,b.com). Overrides beat every source.
    let mut builder = builder;
    for key in LIST_ENV_KEYS {
        let var = format!("APP__{}", key.replace('.', "__").to_ascii_uppercase());
        if let Ok(raw) = std::env::var(&var) {
            builder = builder.set_override(*key, split_list(&raw))?;
        }
    }

    builder.build()?.try_deserialize()
}

/// Settings that are lists of strings, settable as `a,b,c` from the env.
const LIST_ENV_KEYS: &[&str] = &[
    "mcp.allowed_hosts",
    "mcp.allowed_origins",
    "oauth.authorization_servers",
    "oauth.scopes_supported",
    "server.cors_allow_origins",
];

fn split_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

#[cfg(test)]
mod tests;
