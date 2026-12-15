//! [`LlmClient`]: the real [`LlmOps`] over HTTP, with retries and fallback.

use super::providers::{send, Provider, Target};
use super::{LlmError, LlmOps, LlmRequest, LlmResponse};
use async_trait::async_trait;
use std::collections::HashMap;
use std::time::Duration;

/// Non-streaming requests stay well under HTTP timeouts at this size.
const MAX_TOKENS_CAP: u32 = 16_000;

#[derive(Debug, Clone)]
pub struct RetryPolicy {
    /// Total tries per model, including the first.
    pub max_attempts: u32,
    pub min_wait: Duration,
    pub max_wait: Duration,
}

impl RetryPolicy {
    fn wait(&self, attempt: u32) -> Duration {
        let factor = 2u32.saturating_pow(attempt.saturating_sub(1));
        self.min_wait.saturating_mul(factor).min(self.max_wait)
    }
}

/// reqwest is built with `rustls-no-provider` and panics without a process
/// crypto provider; install ring once (a no-op if one is already set).
fn http_client(timeout: Duration) -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .expect("reqwest client with a rustls provider")
}

pub struct LlmClient {
    http: reqwest::Client,
    keys: HashMap<Provider, String>,
    base_urls: HashMap<Provider, String>,
    default_model: String,
    fallback_model: Option<String>,
    default_max_tokens: u32,
    retry: RetryPolicy,
}

impl LlmClient {
    /// Build from `default_llm`, `llm_config.retry`, the provider keys and
    /// `features.enable_llm_fallback`. Never fails: a missing key surfaces
    /// on the first call that needs it.
    pub fn from_config(cfg: &app_config::AppConfig) -> Self {
        let keys = Provider::ALL
            .into_iter()
            .filter_map(|p| p.key(cfg).map(|k| (p, k.to_string())))
            .collect();
        let fallback_enabled = cfg
            .features
            .get("enable_llm_fallback")
            .copied()
            .unwrap_or(true);
        let r = &cfg.llm_config.retry;
        let secs = |s: i32| Duration::from_secs(s.max(0) as u64);
        Self {
            keys,
            fallback_model: cfg
                .default_llm
                .fallback_model
                .clone()
                .filter(|m| fallback_enabled && !m.is_empty()),
            default_max_tokens: u32::try_from(cfg.default_llm.default_max_tokens)
                .unwrap_or(MAX_TOKENS_CAP)
                .clamp(1, MAX_TOKENS_CAP),
            retry: RetryPolicy {
                max_attempts: u32::try_from(r.max_attempts).unwrap_or(1).max(1),
                min_wait: secs(r.min_wait_seconds),
                max_wait: secs(r.max_wait_seconds),
            },
            ..Self::bare(&cfg.default_llm.default_model, Duration::from_secs(120))
        }
    }

    /// A client with no keys, for tests: add them with [`with_key`](Self::with_key).
    pub fn new(default_model: impl Into<String>) -> Self {
        Self::bare(&default_model.into(), Duration::from_secs(30))
    }

    /// No keys, no fallback, one attempt: the base both constructors extend.
    fn bare(default_model: &str, timeout: Duration) -> Self {
        Self {
            http: http_client(timeout),
            keys: HashMap::new(),
            base_urls: HashMap::new(),
            default_model: default_model.to_string(),
            fallback_model: None,
            default_max_tokens: 1024,
            retry: RetryPolicy {
                max_attempts: 1,
                min_wait: Duration::ZERO,
                max_wait: Duration::ZERO,
            },
        }
    }

    pub fn with_key(mut self, provider: Provider, key: impl Into<String>) -> Self {
        self.keys.insert(provider, key.into());
        self
    }

    /// Point a provider at another endpoint (a proxy, a local mock).
    pub fn with_base_url(mut self, provider: Provider, url: impl Into<String>) -> Self {
        self.base_urls.insert(provider, url.into());
        self
    }

    pub fn with_fallback(mut self, model: impl Into<String>) -> Self {
        self.fallback_model = Some(model.into());
        self
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    async fn try_model(&self, model: &str, req: &LlmRequest) -> Result<String, LlmError> {
        let (provider, id) = Provider::parse(model)?;
        let key = self.keys.get(&provider).ok_or(LlmError::MissingKey {
            provider: provider.name(),
            env: provider.key_env(),
        })?;
        let target = Target {
            provider,
            base_url: self
                .base_urls
                .get(&provider)
                .map_or(provider.default_base_url(), String::as_str),
            key,
            model_id: id,
        };
        let max_tokens = req
            .max_tokens
            .unwrap_or(self.default_max_tokens)
            .clamp(1, MAX_TOKENS_CAP);
        let mut attempt = 1;
        loop {
            match send(&self.http, &target, req, max_tokens).await {
                Err(e) if e.is_transient() && attempt < self.retry.max_attempts => {
                    let wait = self.retry.wait(attempt);
                    tracing::warn!(model, attempt, error = %e, ?wait, "llm call failed; retrying");
                    tokio::time::sleep(wait).await;
                    attempt += 1;
                }
                other => return other,
            }
        }
    }
}

#[async_trait]
impl LlmOps for LlmClient {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let primary = request
            .model
            .clone()
            .unwrap_or_else(|| self.default_model.clone());
        let err = match self.try_model(&primary, &request).await {
            Ok(text) => {
                return Ok(LlmResponse {
                    text,
                    model: primary,
                })
            }
            Err(e) => e,
        };
        match &self.fallback_model {
            Some(fb) if *fb != primary && err.allows_fallback() => {
                tracing::warn!(model = %primary, fallback = %fb, error = %err, "llm falling back");
                let text = self.try_model(fb, &request).await?;
                Ok(LlmResponse {
                    text,
                    model: fb.clone(),
                })
            }
            _ => Err(err),
        }
    }
}
