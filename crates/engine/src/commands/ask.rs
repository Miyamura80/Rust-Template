//! `ask`: one prompt to the configured LLM. The example of a command that
//! uses a capability ([`Ctx::llm`]) instead of talking to a provider: it
//! runs unchanged against the real client and against `FakeLlm` in tests.

use crate::commands::{Command, CommandError};
use crate::context::Ctx;
use crate::llm::{LlmRequest, Provider};
use crate::register_command;
use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Longest prompt accepted, in characters.
const MAX_PROMPT_CHARS: usize = 20_000;

#[derive(Default)]
pub struct Ask;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct AskInput {
    /// The question or instruction.
    pub prompt: String,
    /// Optional system prompt.
    #[serde(default)]
    pub system: Option<String>,
    /// `provider/model` to use instead of `default_llm.default_model`.
    #[serde(default)]
    pub model: Option<String>,
    /// Upper bound on the answer's length, in tokens.
    #[serde(default)]
    pub max_tokens: Option<u32>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct AskOutput {
    pub answer: String,
    /// The `provider/model` that answered (the fallback, if one was used).
    pub model: String,
}

#[async_trait]
impl Command for Ask {
    type Input = AskInput;
    type Output = AskOutput;

    fn name(&self) -> &'static str {
        "ask"
    }

    fn description(&self) -> &'static str {
        "Ask the configured LLM a single question and return its answer"
    }

    async fn run(&self, input: AskInput, cx: &Ctx<'_>) -> Result<AskOutput, CommandError> {
        let prompt = input.prompt.trim();
        if prompt.is_empty() {
            return Err(CommandError::InvalidInput(
                "prompt must not be empty".into(),
            ));
        }
        if prompt.chars().count() > MAX_PROMPT_CHARS {
            return Err(CommandError::InvalidInput(format!(
                "prompt is longer than {MAX_PROMPT_CHARS} characters"
            )));
        }
        if input.max_tokens == Some(0) {
            return Err(CommandError::InvalidInput(
                "max_tokens must be at least 1".into(),
            ));
        }
        // A bad caller-supplied model is the caller's mistake; a bad
        // configured model surfaces later as a dependency problem.
        if let Some(model) = &input.model {
            Provider::parse(model).map_err(|e| CommandError::InvalidInput(e.to_string()))?;
        }
        if let Some(system) = &input.system {
            if system.chars().count() > MAX_PROMPT_CHARS {
                return Err(CommandError::InvalidInput(format!(
                    "system is longer than {MAX_PROMPT_CHARS} characters"
                )));
            }
        }
        let request = LlmRequest {
            prompt: prompt.to_string(),
            system: input.system.filter(|s| !s.trim().is_empty()),
            model: input.model,
            max_tokens: input.max_tokens,
            temperature: None,
        };
        let out = cx.llm()?.complete(request).await?;
        Ok(AskOutput {
            answer: out.text,
            model: out.model,
        })
    }
}

register_command!(Ask);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::{FakeLlm, LlmError};
    use crate::{AppContext, CommandRegistry, Surface};
    use serde_json::json;
    use std::sync::Arc;

    fn caps(fake: FakeLlm) -> (AppContext, Arc<FakeLlm>) {
        let fake = Arc::new(fake);
        (AppContext::default().with_llm(fake.clone()), fake)
    }

    #[tokio::test]
    async fn passes_prompt_and_system_through() {
        let (caps, fake) = caps(FakeLlm::new().answer(Ok("42")));
        let cx = Ctx::new(&caps);
        let out = CommandRegistry::new()
            .call(
                Surface::Cli,
                "ask",
                json!({"prompt": " meaning? ", "system": "terse"}),
                &cx,
            )
            .await
            .unwrap();
        assert_eq!(out["answer"], "42");
        let seen = &fake.requests()[0];
        assert_eq!(seen.prompt, "meaning?");
        assert_eq!(seen.system.as_deref(), Some("terse"));
    }

    #[tokio::test]
    async fn validates_before_calling_the_model() {
        let (caps, fake) = caps(FakeLlm::new());
        let cx = Ctx::new(&caps);
        let reg = CommandRegistry::new();
        for bad in [
            json!({"prompt": "  "}),
            json!({"prompt": "x", "max_tokens": 0}),
            json!({"prompt": "x", "model": "nope/model"}),
            json!({"prompt": "x", "system": "s".repeat(MAX_PROMPT_CHARS + 1)}),
        ] {
            let e = reg.call(Surface::Cli, "ask", bad, &cx).await.unwrap_err();
            assert!(matches!(e, CommandError::InvalidInput(_)), "{e}");
        }
        assert!(fake.requests().is_empty());
    }

    #[tokio::test]
    async fn provider_errors_become_command_errors() {
        let (caps, _) = caps(FakeLlm::new().answer(Err(LlmError::Timeout)));
        let e = CommandRegistry::new()
            .call(
                Surface::Cli,
                "ask",
                json!({"prompt": "x"}),
                &Ctx::new(&caps),
            )
            .await
            .unwrap_err();
        assert!(matches!(e, CommandError::Timeout));
    }

    #[tokio::test]
    async fn no_llm_configured_is_dependency_missing() {
        let caps = AppContext::default();
        let e = CommandRegistry::new()
            .call(
                Surface::Cli,
                "ask",
                json!({"prompt": "x"}),
                &Ctx::new(&caps),
            )
            .await
            .unwrap_err();
        assert!(matches!(e, CommandError::DependencyMissing(_)));
    }
}
