//! `greet`: the hello-world command. Copy it as the starting point for a new
//! one (or run `make new name=<command>`).

use crate::commands::{Command, CommandError};
use crate::context::Ctx;
use crate::register_command;
use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Default)]
pub struct Greet;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct GreetInput {
    /// Who to greet.
    pub name: String,
    /// Upper-case the greeting.
    #[serde(default)]
    pub shout: bool,
    /// How many times the caller wants it repeated (echoed back).
    #[serde(default = "one")]
    pub times: u32,
}

fn one() -> u32 {
    1
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct GreetOutput {
    pub message: String,
    pub times: u32,
}

#[async_trait]
impl Command for Greet {
    type Input = GreetInput;
    type Output = GreetOutput;

    fn name(&self) -> &'static str {
        "greet"
    }

    fn description(&self) -> &'static str {
        "Greet a user by name"
    }

    async fn run(&self, input: GreetInput, _cx: &Ctx<'_>) -> Result<GreetOutput, CommandError> {
        if input.name.trim().is_empty() {
            return Err(CommandError::InvalidInput(
                "name must not be empty; pass the person's name".into(),
            ));
        }
        let mut message = format!("Hello, {}!", input.name);
        if input.shout {
            message = message.to_uppercase();
        }
        Ok(GreetOutput {
            message,
            times: input.times,
        })
    }
}

register_command!(Greet);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::AppContext;

    async fn greet(input: GreetInput) -> Result<GreetOutput, CommandError> {
        let caps = AppContext::default();
        Greet.run(input, &Ctx::new(&caps)).await
    }

    #[tokio::test]
    async fn greets_and_shouts() {
        let out = greet(GreetInput {
            name: "Ada".into(),
            shout: true,
            times: 2,
        })
        .await
        .unwrap();
        assert_eq!(out.message, "HELLO, ADA!");
        assert_eq!(out.times, 2);
    }

    #[tokio::test]
    async fn empty_name_is_invalid() {
        let err = greet(GreetInput {
            name: " ".into(),
            shout: false,
            times: 1,
        })
        .await
        .unwrap_err();
        assert!(matches!(err, CommandError::InvalidInput(_)));
    }
}
