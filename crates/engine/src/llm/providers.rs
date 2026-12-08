//! Wire formats. Every provider except Anthropic is called through its
//! OpenAI-compatible Chat Completions endpoint; Anthropic through the
//! Messages API (Rust has no official Anthropic SDK, so this is raw HTTP).

use super::{LlmError, LlmRequest};
use serde_json::{json, Value};

/// Messages API version header (Anthropic).
const ANTHROPIC_VERSION: &str = "2026-10-21";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provider {
    OpenAi,
    Anthropic,
    Gemini,
    Groq,
    Perplexity,
}

impl Provider {
    pub const ALL: [Provider; 5] = [
        Provider::OpenAi,
        Provider::Anthropic,
        Provider::Gemini,
        Provider::Groq,
        Provider::Perplexity,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Provider::OpenAi => "openai",
            Provider::Anthropic => "anthropic",
            Provider::Gemini => "gemini",
            Provider::Groq => "groq",
            Provider::Perplexity => "perplexity",
        }
    }

    /// The env override for this provider's key.
    pub fn key_env(self) -> &'static str {
        match self {
            Provider::OpenAi => "APP__OPENAI_API_KEY",
            Provider::Anthropic => "APP__ANTHROPIC_API_KEY",
            Provider::Gemini => "APP__GEMINI_API_KEY",
            Provider::Groq => "APP__GROQ_API_KEY",
            Provider::Perplexity => "APP__PERPLEXITY_API_KEY",
        }
    }

    pub fn key(self, cfg: &app_config::AppConfig) -> Option<&str> {
        match self {
            Provider::OpenAi => cfg.openai_api_key(),
            Provider::Anthropic => cfg.anthropic_api_key(),
            Provider::Gemini => cfg.gemini_api_key(),
            Provider::Groq => cfg.groq_api_key(),
            Provider::Perplexity => cfg.perplexity_api_key(),
        }
        .filter(|k| !k.is_empty())
    }

    pub fn default_base_url(self) -> &'static str {
        match self {
            Provider::OpenAi => "https://api.openai.com/v1",
            Provider::Anthropic => "https://api.anthropic.com/v1",
            Provider::Gemini => "https://generativelanguage.googleapis.com/v1beta/openai",
            Provider::Groq => "https://api.groq.com/openai/v1",
            Provider::Perplexity => "https://api.perplexity.ai",
        }
    }

    /// Split `provider/model`. A bare `claude-*` id is Anthropic.
    pub fn parse(model: &str) -> Result<(Provider, &str), LlmError> {
        if let Some((p, id)) = model.split_once('/') {
            let provider = Provider::ALL
                .into_iter()
                .find(|x| x.name() == p)
                .ok_or_else(|| LlmError::UnknownModel(model.into()))?;
            if id.is_empty() {
                return Err(LlmError::UnknownModel(model.into()));
            }
            return Ok((provider, id));
        }
        if model.starts_with("claude-") {
            return Ok((Provider::Anthropic, model));
        }
        Err(LlmError::UnknownModel(model.into()))
    }
}

/// One HTTP call, no retries.
pub(super) async fn send(
    http: &reqwest::Client,
    provider: Provider,
    base_url: &str,
    key: &str,
    model_id: &str,
    req: &LlmRequest,
    max_tokens: u32,
) -> Result<String, LlmError> {
    let base = base_url.trim_end_matches('/');
    let builder = match provider {
        Provider::Anthropic => {
            // Current Claude models reject sampling parameters, so no
            // temperature here.
            let mut body = json!({
                "model": model_id,
                "max_tokens": max_tokens,
                "messages": [{ "role": "user", "content": req.prompt }],
            });
            if let Some(s) = &req.system {
                body["system"] = json!(s);
            }
            http.post(format!("{base}/messages"))
                .header("x-api-key", key)
                .header("anthropic-version", ANTHROPIC_VERSION)
                .json(&body)
        }
        _ => {
            let mut messages = Vec::new();
            if let Some(s) = &req.system {
                messages.push(json!({ "role": "system", "content": s }));
            }
            messages.push(json!({ "role": "user", "content": req.prompt }));
            let mut body = json!({
                "model": model_id,
                "max_tokens": max_tokens,
                "messages": messages,
            });
            if let Some(t) = req.temperature {
                body["temperature"] = json!(t);
            }
            http.post(format!("{base}/chat/completions"))
                .bearer_auth(key)
                .json(&body)
        }
    };

    let resp = builder.send().await.map_err(|e| {
        if e.is_timeout() {
            LlmError::Timeout
        } else {
            LlmError::Network(e.without_url().to_string())
        }
    })?;
    let status = resp.status();
    let body: Value = resp
        .json()
        .await
        .map_err(|e| LlmError::BadResponse(e.without_url().to_string()))?;
    if !status.is_success() {
        let message = body["error"]["message"]
            .as_str()
            .unwrap_or("no error message")
            .chars()
            .take(300)
            .collect();
        return Err(LlmError::Http {
            provider: provider.name(),
            status: status.as_u16(),
            message,
        });
    }
    match provider {
        Provider::Anthropic => anthropic_text(&body),
        _ => body["choices"][0]["message"]["content"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| LlmError::BadResponse("no choices[0].message.content".into())),
    }
}

/// Concatenated text blocks of a Messages API response. A `refusal` stop
/// reason is an error, not an empty answer.
fn anthropic_text(body: &Value) -> Result<String, LlmError> {
    if body["stop_reason"] == "refusal" {
        let category = body["stop_details"]["category"]
            .as_str()
            .map(str::to_string);
        return Err(LlmError::Refusal(category));
    }
    let blocks = body["content"]
        .as_array()
        .ok_or_else(|| LlmError::BadResponse("no content array".into()))?;
    Ok(blocks
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join(""))
}
