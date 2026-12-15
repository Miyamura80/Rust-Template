//! LLM capability: one prompt in, text out, behind a trait so commands never
//! name a provider and tests never touch the network.
//!
//! The Rust counterpart of MCP-Template's `DSPYInference` + LiteLLM wrapper:
//! - models are `provider/model` strings (`gemini/gemini-3-flash-preview`,
//!   `anthropic/claude-opus-5-5`, `openai/...`, `groq/...`, `perplexity/...`);
//! - transient failures (408, 429, 5xx, network, timeout) are retried with
//!   exponential backoff (`llm_config.retry`);
//! - when the primary model still fails, `default_llm.fallback_model` is tried
//!   (`features.enable_llm_fallback`).
//!
//! Commands reach it through [`Ctx::llm`](crate::Ctx::llm); tests inject
//! [`FakeLlm`] with [`AppContext::with_llm`](crate::AppContext::with_llm).

mod client;
mod providers;
#[cfg(test)]
mod tests;

pub use client::{LlmClient, RetryPolicy};
pub use providers::Provider;

use async_trait::async_trait;
use serde::Serialize;
use std::sync::Mutex;

/// One single-turn completion.
#[derive(Debug, Clone, Default)]
pub struct LlmRequest {
    pub prompt: String,
    pub system: Option<String>,
    /// `provider/model`; `None` = `default_llm.default_model`.
    pub model: Option<String>,
    pub max_tokens: Option<u32>,
    /// Ignored by providers that no longer accept sampling parameters
    /// (current Claude models).
    pub temperature: Option<f32>,
}

impl LlmRequest {
    pub fn new(prompt: impl Into<String>) -> Self {
        Self {
            prompt: prompt.into(),
            ..Self::default()
        }
    }

    pub fn with_system(mut self, system: impl Into<String>) -> Self {
        self.system = Some(system.into());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LlmResponse {
    pub text: String,
    /// The `provider/model` that produced the text (the fallback, if used).
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum LlmError {
    #[error("no API key for {provider}; set {env}")]
    MissingKey {
        provider: &'static str,
        env: &'static str,
    },
    #[error("unknown LLM provider in model {0:?} (expected provider/model)")]
    UnknownModel(String),
    #[error("{provider} returned HTTP {status}: {message}")]
    Http {
        provider: &'static str,
        status: u16,
        message: String,
    },
    #[error("network error: {0}")]
    Network(String),
    #[error("the LLM request timed out")]
    Timeout,
    #[error("the model declined the request{}", .0.as_deref().map(|c| format!(" ({c})")).unwrap_or_default())]
    Refusal(Option<String>),
    #[error("unexpected LLM response: {0}")]
    BadResponse(String),
}

impl LlmError {
    /// Worth retrying the same model.
    pub fn is_transient(&self) -> bool {
        match self {
            LlmError::Network(_) | LlmError::Timeout => true,
            LlmError::Http { status, .. } => *status == 408 || *status == 429 || *status >= 500,
            _ => false,
        }
    }

    /// Worth trying the fallback model. Not for a refusal or a malformed
    /// request: another model would get the same input.
    pub fn allows_fallback(&self) -> bool {
        !matches!(
            self,
            LlmError::Refusal(_) | LlmError::Http { status: 400, .. }
        )
    }
}

impl From<LlmError> for crate::CommandError {
    /// Provider error bodies and transport errors stay in the log; the
    /// returned text is ours (see [`crate::error`]).
    fn from(e: LlmError) -> Self {
        use crate::CommandError as E;
        match e {
            // These texts are ours: a config key, the caller's model string.
            LlmError::MissingKey { .. } => E::DependencyMissing(e.to_string()),
            // Caller-supplied models are checked in `ask`; reaching here means
            // the configured default or fallback is wrong.
            LlmError::UnknownModel(_) => E::DependencyMissing(e.to_string()),
            // The refusal category comes from the provider: log it, don't echo it.
            LlmError::Refusal(_) => {
                tracing::info!(error = %e, "llm refused");
                E::InvalidInput("the model declined to answer this prompt".into())
            }
            LlmError::Http {
                provider, status, ..
            } => {
                tracing::warn!(error = %e, "llm request failed");
                match status {
                    400 => E::InvalidInput(format!(
                        "{provider} rejected the request (HTTP 400); check the prompt, model and max_tokens"
                    )),
                    401 | 403 => {
                        E::DependencyMissing(format!("{provider} rejected the configured API key"))
                    }
                    _ => E::NetworkError(format!("{provider} returned HTTP {status}")),
                }
            }
            LlmError::Network(_) => {
                tracing::warn!(error = %e, "llm request failed");
                E::NetworkError("could not reach the LLM provider".into())
            }
            LlmError::Timeout => E::Timeout,
            LlmError::BadResponse(_) => E::internal("the LLM returned an unexpected response", e),
        }
    }
}

/// The capability commands depend on.
#[async_trait]
pub trait LlmOps: Send + Sync {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError>;
}

/// Scripted [`LlmOps`] for tests: returns queued answers in order (or
/// echoes the prompt when the queue is empty) and records every request.
#[derive(Default)]
pub struct FakeLlm {
    answers: Mutex<Vec<Result<String, LlmError>>>,
    seen: Mutex<Vec<LlmRequest>>,
}

impl FakeLlm {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue the next answer.
    pub fn answer(self, result: Result<&str, LlmError>) -> Self {
        self.answers
            .lock()
            .unwrap()
            .push(result.map(str::to_string));
        self
    }

    pub fn requests(&self) -> Vec<LlmRequest> {
        self.seen.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmOps for FakeLlm {
    async fn complete(&self, request: LlmRequest) -> Result<LlmResponse, LlmError> {
        let model = request.model.clone().unwrap_or_else(|| "fake/echo".into());
        let echo = format!("echo: {}", request.prompt);
        self.seen.lock().unwrap().push(request);
        let mut q = self.answers.lock().unwrap();
        let text = if q.is_empty() { Ok(echo) } else { q.remove(0) }?;
        Ok(LlmResponse { text, model })
    }
}
