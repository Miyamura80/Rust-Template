//! `doctor`: report whether this deployment is configured correctly.
//!
//! Pure (checks only, no side effects), so it is safe to expose everywhere.
//! Add a check by writing an `async fn(&Ctx) -> Check` and listing it in
//! [`run_checks`].

use crate::commands::{Command, CommandError};
use crate::context::Ctx;
use crate::register_command;
use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Default)]
pub struct Doctor;

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DoctorInput {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CheckStatus {
    Pass,
    Warn,
    Fail,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Check {
    pub name: String,
    pub status: CheckStatus,
    pub message: String,
}

impl Check {
    fn new(name: &str, status: CheckStatus, message: impl Into<String>) -> Self {
        Self {
            name: name.to_string(),
            status,
            message: message.into(),
        }
    }
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct DoctorOutput {
    pub checks: Vec<Check>,
    pub has_failures: bool,
}

fn check_config() -> Check {
    match app_config::try_get_config() {
        Ok(c) => Check::new(
            "config",
            CheckStatus::Pass,
            format!(
                "loaded {} (dev_env={})",
                app_config::config_path().display(),
                c.dev_env
            ),
        ),
        Err(e) => Check::new("config", CheckStatus::Fail, format!("failed to load: {e}")),
    }
}

/// The provider prefix of a LiteLLM-style model id (`gemini/...` -> `gemini`).
fn provider_of(model: &str) -> &str {
    model.split('/').next().unwrap_or(model)
}

fn check_llm_key() -> Check {
    let Ok(cfg) = app_config::try_get_config() else {
        return Check::new("llm_api_key", CheckStatus::Fail, "config not loaded");
    };
    let model = &cfg.default_llm.default_model;
    let provider = provider_of(model);
    let key = match provider {
        "openai" => cfg.openai_api_key(),
        "anthropic" => cfg.anthropic_api_key(),
        "gemini" => cfg.gemini_api_key(),
        "groq" => cfg.groq_api_key(),
        "perplexity" => cfg.perplexity_api_key(),
        _ => {
            return Check::new(
                "llm_api_key",
                CheckStatus::Warn,
                format!("unknown provider {provider:?} for default model {model}"),
            )
        }
    };
    match key {
        Some(k) if !k.is_empty() => Check::new(
            "llm_api_key",
            CheckStatus::Pass,
            format!("{provider} key set for {model}"),
        ),
        _ => Check::new(
            "llm_api_key",
            CheckStatus::Warn,
            format!(
                "no {provider} key; set APP__{}_API_KEY to use {model}",
                provider.to_ascii_uppercase()
            ),
        ),
    }
}

fn check_production_safety() -> Check {
    let Ok(cfg) = app_config::try_get_config() else {
        return Check::new("production_safety", CheckStatus::Fail, "config not loaded");
    };
    if cfg.dev_env == "dev" {
        return Check::new("production_safety", CheckStatus::Pass, "dev environment");
    }
    if !cfg.auth_enabled() {
        return Check::new(
            "production_safety",
            CheckStatus::Warn,
            "API-key auth is disabled outside dev; unset auth.enabled",
        );
    }
    if cfg.server.cors_allow_origins.is_empty() {
        return Check::new(
            "production_safety",
            CheckStatus::Warn,
            "CORS is permissive; set server.cors_allow_origins",
        );
    }
    Check::new(
        "production_safety",
        CheckStatus::Pass,
        "auth on, CORS allowlist set",
    )
}

async fn check_database(cx: &Ctx<'_>) -> Check {
    let configured = app_config::try_get_config()
        .ok()
        .and_then(|c| c.database.url().map(|_| ()))
        .is_some();
    match (cx.caps().db(), configured) {
        (Some(db), _) => match db.ping().await {
            Ok(()) => Check::new("database", CheckStatus::Pass, "connected"),
            Err(e) => {
                tracing::warn!(error = %e, "doctor: database ping failed");
                Check::new(
                    "database",
                    CheckStatus::Fail,
                    "configured but not reachable",
                )
            }
        },
        (None, true) => Check::new(
            "database",
            CheckStatus::Warn,
            "database.url is set but this process has no connection",
        ),
        (None, false) => Check::new(
            "database",
            CheckStatus::Warn,
            "no database; set database.url (mutating HTTP calls need it for idempotency)",
        ),
    }
}

async fn run_checks(cx: &Ctx<'_>) -> Vec<Check> {
    vec![
        check_config(),
        check_database(cx).await,
        check_llm_key(),
        check_production_safety(),
    ]
}

#[async_trait]
impl Command for Doctor {
    type Input = DoctorInput;
    type Output = DoctorOutput;

    fn name(&self) -> &'static str {
        "doctor"
    }

    fn description(&self) -> &'static str {
        "Check that this deployment is configured correctly (config, database, API keys, production safety)"
    }

    async fn run(&self, _: DoctorInput, cx: &Ctx<'_>) -> Result<DoctorOutput, CommandError> {
        let checks = run_checks(cx).await;
        let has_failures = checks.iter().any(|c| c.status == CheckStatus::Fail);
        Ok(DoctorOutput {
            checks,
            has_failures,
        })
    }
}

register_command!(Doctor);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::AppContext;

    #[test]
    fn provider_prefix() {
        assert_eq!(provider_of("gemini/gemini-3-flash"), "gemini");
        assert_eq!(provider_of("gpt-4o"), "gpt-4o");
    }

    #[tokio::test]
    async fn doctor_reports_config_check() {
        let caps = AppContext::default();
        let out = Doctor.run(DoctorInput {}, &Ctx::new(&caps)).await.unwrap();
        let config = out.checks.iter().find(|c| c.name == "config").unwrap();
        assert_eq!(config.status, CheckStatus::Pass);
        assert!(!out.has_failures);
    }

    #[tokio::test]
    async fn doctor_pings_the_database() {
        let caps = AppContext::default().with_db(crate::Db::in_memory().await.unwrap());
        let out = Doctor.run(DoctorInput {}, &Ctx::new(&caps)).await.unwrap();
        let db = out.checks.iter().find(|c| c.name == "database").unwrap();
        assert_eq!(db.status, CheckStatus::Pass);
    }
}
