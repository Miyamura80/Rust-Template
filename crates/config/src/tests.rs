//! Unit tests for config loading, env-override precedence, type coercion,
//! and the `FrontendConfig` sanitization security boundary. Split out of
//! `lib.rs` to keep that file under the file-length cap; `use super::*` still
//! reaches the crate-private loader/reset helpers.

use super::*;
use serial_test::serial;
use std::env;
struct EnvGuard(&'static str);
impl EnvGuard {
    fn new(key: &'static str, val: &str) -> Self {
        reset_config();
        env::set_var(key, val);
        Self(key)
    }
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        env::remove_var(self.0);
        reset_config();
    }
}

#[test]
#[serial]
fn test_load_config() {
    // Ensure the config loads without error
    let config = load_config();
    assert!(config.is_ok(), "Failed to load config: {:?}", config.err());

    let config = config.unwrap();
    // Verify some default values from global_config.yaml
    assert_eq!(
        config.default_llm.default_model,
        "gemini/gemini-3-flash-preview"
    );
    assert_eq!(config.llm_config.retry.max_attempts, 3);
}

#[test]
#[serial]
fn test_env_var_override_precedence() {
    // YAML value is "gemini/gemini-3-flash-preview"
    let _guard = EnvGuard::new("APP__MODEL_NAME", "override-model");

    let config = load_config().expect("Should load config");
    assert_eq!(config.model_name, "override-model");
}

#[test]
#[serial]
fn test_type_coercion_boolean() {
    {
        let _guard = EnvGuard::new("APP__LLM_CONFIG__CACHE_ENABLED", "true");
        let config = load_config().expect("Should load config");
        assert!(config.llm_config.cache_enabled);
    }

    {
        let _guard = EnvGuard::new("APP__LLM_CONFIG__CACHE_ENABLED", "false");
        let config = load_config().expect("Should load config");
        assert!(!config.llm_config.cache_enabled);
    }

    // Test boolean coercion from '1' and '0' (porting from Python tests)
    {
        let _guard = EnvGuard::new("APP__LOGGING__FORMAT__LOCATION__ENABLED", "1");
        let config = load_config().expect("Should load config");
        assert!(config.logging.format.location.enabled);
    }

    {
        let _guard = EnvGuard::new("APP__LOGGING__FORMAT__LOCATION__ENABLED", "0");
        let config = load_config().expect("Should load config");
        assert!(!config.logging.format.location.enabled);
    }
}

#[test]
#[serial]
fn test_type_coercion_numeric() {
    let _guard1 = EnvGuard::new("APP__DEFAULT_LLM__DEFAULT_TEMPERATURE", "0.95");
    let _guard2 = EnvGuard::new("APP__LLM_CONFIG__RETRY__MAX_ATTEMPTS", "10");

    let config = load_config().expect("Should load config");
    assert_eq!(config.default_llm.default_temperature, 0.95);
    assert_eq!(config.llm_config.retry.max_attempts, 10);

    // Test float-to-int coercion if applicable (usually handled by serde)
    // Here we test string-to-numeric coercion specifically.
    let _guard3 = EnvGuard::new("APP__LLM_CONFIG__RETRY__MAX_ATTEMPTS", "5");
    let config = load_config().expect("Should load config");
    assert_eq!(config.llm_config.retry.max_attempts, 5);
}

#[test]
#[serial]
fn test_dev_env_override() {
    // Field name is lowercase `dev_env`
    let _guard = EnvGuard::new("APP__DEV_ENV", "production");
    let config = load_config().expect("Should load config");
    assert_eq!(config.dev_env, "production");
}

#[test]
#[serial]
fn test_api_key_loading() {
    // Test that API keys are loaded from environment variables (APP__ prefix)
    let _guard1 = EnvGuard::new("APP__OPENAI_API_KEY", "test-openai-key");
    let _guard2 = EnvGuard::new("APP__ANTHROPIC_API_KEY", "test-anthropic-key");

    let config = load_config().expect("Should load config");
    assert_eq!(config.openai_api_key(), Some("test-openai-key"));
    assert_eq!(config.anthropic_api_key(), Some("test-anthropic-key"));
}

#[test]
#[serial]
fn test_frontend_config_sanitization() {
    let config = AppConfig {
        model_name: "gpt-4".to_string(),
        dot_global_config_health_check: true,
        dev_env: "dev".to_string(),
        example_parent: ExampleParent {
            example_child: "val".to_string(),
        },
        default_llm: DefaultLlm {
            default_model: "gpt-4".to_string(),
            fallback_model: None,
            default_temperature: 0.7,
            default_max_tokens: 100,
        },
        llm_config: LlmConfig {
            cache_enabled: true,
            retry: RetryConfig {
                max_attempts: 1,
                min_wait_seconds: 1,
                max_wait_seconds: 1,
            },
        },
        logging: LoggingConfig {
            verbose: true,
            format: LoggingFormatConfig {
                show_time: true,
                show_session_id: true,
                location: LoggingLocationConfig {
                    enabled: true,
                    show_file: true,
                    show_function: true,
                    show_line: true,
                    show_for_info: true,
                    show_for_debug: true,
                    show_for_warning: true,
                    show_for_error: true,
                },
            },
            levels: LoggingLevelsConfig {
                debug: true,
                info: true,
                warning: true,
                error: true,
                critical: true,
            },
            redaction: RedactionConfig::default(),
        },
        server: ServerConfig::default(),
        mcp: McpConfig::default(),
        database: DatabaseConfig {
            url: Some("postgres://user:hunter2@db/app".into()),
            max_connections: 5,
        },
        auth: AuthConfig::default(),
        rate_limit: RateLimitConfig::default(),
        oauth: OAuthConfig::default(),
        features: HashMap::new(),
        openai_api_key: Some("secret-key".to_string()),
        anthropic_api_key: None,
        groq_api_key: None,
        perplexity_api_key: None,
        gemini_api_key: None,
    };

    // The sanitized projection must not leak the secret value or its key.
    let frontend_config = FrontendConfig::from(&config);
    let json = serde_json::to_string(&frontend_config).unwrap();

    assert!(!json.contains("secret-key"));
    assert!(!json.contains("openai_api_key"));

    // Security boundary: even serializing the *full* AppConfig (e.g. by
    // accident in a log line or debug endpoint) must never emit a secret.
    let mut config = config;
    config.openai_api_key = Some("secret-openai".into());
    config.anthropic_api_key = Some("secret-anthropic".into());
    config.groq_api_key = Some("secret-groq".into());
    config.perplexity_api_key = Some("secret-perplexity".into());
    config.gemini_api_key = Some("secret-gemini".into());
    config.mcp.request_state_key = Some("secret-request-state-key".into());
    assert!(!format!("{:?}", config.mcp).contains("secret-request-state-key"));

    let full_json = serde_json::to_string(&config).unwrap();
    for leaked in [
        "secret-openai",
        "secret-anthropic",
        "secret-groq",
        "secret-perplexity",
        "secret-gemini",
        "api_key",
        "hunter2",
        "secret-request-state-key",
        "request_state_key",
    ] {
        assert!(
            !full_json.contains(leaked),
            "AppConfig serialization leaked `{leaked}`: {full_json}"
        );
    }
}

#[test]
#[serial]
fn test_logging_verbose_default_is_false() {
    let config = load_config().expect("Should load config");
    assert!(
        !config.logging.verbose,
        "Logging verbose should be false by default"
    );
}

#[test]
#[serial]
fn auth_defaults_on_outside_dev() {
    let mut cfg = load_config().expect("Should load config");
    cfg.auth.enabled = None;
    cfg.dev_env = "dev".into();
    assert!(!cfg.auth_enabled());
    cfg.dev_env = "prod".into();
    assert!(cfg.auth_enabled());
    cfg.auth.enabled = Some(false);
    assert!(!cfg.auth_enabled());
}

#[test]
fn list_env_values_split_on_commas() {
    assert_eq!(
        super::split_list(" a.com, b.com ,,"),
        vec!["a.com".to_string(), "b.com".to_string()]
    );
    assert!(super::split_list("").is_empty());
}

#[test]
fn database_debug_redacts_the_url() {
    let db = crate::DatabaseConfig {
        url: Some("postgres://app:hunter2@db/app".into()),
        max_connections: 5,
    };
    let shown = format!("{db:?}");
    assert!(!shown.contains("hunter2"), "{shown}");
    assert!(shown.contains("<redacted>"), "{shown}");
}

#[test]
#[serial]
fn rate_limit_defaults_and_env_overrides() {
    let cfg = load_config().expect("Should load config");
    assert!(cfg.rate_limit.enabled);
    assert_eq!(cfg.rate_limit.requests_per_minute, 600);
    let _off = EnvGuard::new("APP__RATE_LIMIT__ENABLED", "false");
    let _rpm = EnvGuard::new("APP__RATE_LIMIT__REQUESTS_PER_MINUTE", "5");
    let mut cfg = load_config().expect("Should load config");
    assert!(!cfg.rate_limit.enabled);
    assert_eq!(cfg.rate_limit.requests_per_minute, 5);
    cfg.dev_env = "prod".into();
    assert!(cfg
        .production_warnings()
        .iter()
        .any(|w| w.contains("rate limiting")));
    // Enabled but with a zero rate is just as off, and says so.
    cfg.rate_limit.enabled = true;
    cfg.rate_limit.requests_per_minute = 0;
    assert!(cfg
        .production_warnings()
        .iter()
        .any(|w| w.contains("requests_per_minute is 0")));
}

#[test]
#[serial]
fn oauth_is_off_by_default_and_env_configurable() {
    let cfg = load_config().expect("Should load config");
    assert!(!cfg.oauth.enabled);
    assert!(cfg.oauth.allow_sk_keys);
    assert_eq!(
        cfg.oauth.scopes_supported,
        vec!["services:read", "services:execute"]
    );
    let _on = EnvGuard::new("APP__OAUTH__ENABLED", "true");
    let _iss = EnvGuard::new("APP__OAUTH__ISSUER", "https://auth.example.com");
    let _aud = EnvGuard::new("APP__OAUTH__RESOURCE", "https://api.example.com/mcp");
    let _scopes = EnvGuard::new("APP__OAUTH__SCOPES_SUPPORTED", "a:read, a:write");
    let cfg = load_config().expect("Should load config");
    assert!(cfg.oauth.enabled);
    assert_eq!(cfg.oauth.issuer, "https://auth.example.com");
    assert_eq!(cfg.oauth.resource, "https://api.example.com/mcp");
    assert_eq!(cfg.oauth.scopes_supported, vec!["a:read", "a:write"]);
}

#[test]
#[serial]
fn mcp_request_state_key_from_env() {
    let cfg = load_config().expect("Should load config");
    assert!(cfg.mcp.request_state_key().is_none());
    assert!(cfg.mcp.request_state_ttl_secs.is_none());
    let _k = EnvGuard::new(
        "APP__MCP__REQUEST_STATE_KEY",
        "0123456789abcdef0123456789abcdef",
    );
    let _t = EnvGuard::new("APP__MCP__REQUEST_STATE_TTL_SECS", "120");
    let mut cfg = load_config().expect("Should load config");
    assert_eq!(cfg.mcp.request_state_key().map(<[u8]>::len), Some(32));
    assert_eq!(cfg.mcp.request_state_ttl_secs, Some(120));
    cfg.dev_env = "prod".into();
    cfg.mcp.request_state_key = Some("short".into());
    assert!(cfg
        .production_warnings()
        .iter()
        .any(|w| w.contains("request_state_key")));
}

#[test]
#[serial]
fn validate_local_override_reports_keys_no_setting_reads() {
    let dir = tempfile_dir();
    let candidate = dir.join("candidate.yaml");
    std::fs::write(
        &candidate,
        "sever:\n  port: 9\nserver:\n  prot: 1\nfeatures:\n  new_ui: true\n",
    )
    .unwrap();
    let ignored = validate_local_override(&candidate).unwrap();
    assert!(ignored.iter().any(|p| p == "sever"), "{ignored:?}");
    assert!(ignored.iter().any(|p| p == "server.prot"), "{ignored:?}");
    // `features` is a map: any name is a valid key.
    assert!(
        !ignored.iter().any(|p| p.starts_with("features")),
        "{ignored:?}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

fn tempfile_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("app-config-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
