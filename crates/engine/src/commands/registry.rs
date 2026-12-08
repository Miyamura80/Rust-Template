//! [`CommandRegistry`]: every registered command, validated once at startup.

use super::{CommandRegistration, ErasedCommand, Expose, Risk};
use crate::context::Ctx;
use crate::error::CommandError;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// A command's public contract, consumed by `GET /api/v1/commands`, MCP
/// `tools/list` and the generated tool docs.
#[derive(Debug, Clone, Serialize)]
pub struct CommandSchema {
    pub name: String,
    pub description: String,
    pub expose: Expose,
    /// Effective flag: `true` when the command declared `mutating()` or
    /// `risk() == Dangerous`.
    pub mutating: bool,
    pub risk: Risk,
    pub input_schema: Value,
    pub output_schema: Value,
}

pub struct CommandRegistry {
    commands: BTreeMap<&'static str, Box<dyn ErasedCommand>>,
}

impl CommandRegistry {
    /// Build the registry from every `register_command!`-registered command.
    ///
    /// # Panics
    ///
    /// On a scaffolding mistake: a duplicate or non-snake_case name, an empty
    /// description, or a `mutating` command that claims `risk() == Read`.
    /// These fail at startup (and in `cargo test`) rather than surface as a
    /// tool an MCP host can't call or a side effect advertised as read-only.
    pub fn new() -> Self {
        Self::from_commands(
            inventory::iter::<CommandRegistration>
                .into_iter()
                .map(|r| (r.make)()),
        )
    }

    /// Build a registry from explicit commands (tests, embedding).
    pub fn from_commands(cmds: impl IntoIterator<Item = Box<dyn ErasedCommand>>) -> Self {
        let mut commands: BTreeMap<&'static str, Box<dyn ErasedCommand>> = BTreeMap::new();
        for cmd in cmds {
            validate(cmd.as_ref());
            let name = cmd.name();
            if commands.insert(name, cmd).is_some() {
                panic!("duplicate command registered: {name}");
            }
        }
        Self { commands }
    }

    /// All registered command names, sorted.
    pub fn list(&self) -> Vec<&'static str> {
        self.commands.keys().copied().collect()
    }

    fn get(&self, name: &str) -> Option<&dyn ErasedCommand> {
        self.commands.get(name).map(|b| b.as_ref())
    }

    /// The schema for a single command, if present.
    pub fn schema(&self, name: &str) -> Option<CommandSchema> {
        self.get(name).map(|c| CommandSchema {
            name: c.name().to_string(),
            description: c.description().to_string(),
            expose: c.expose(),
            mutating: c.mutating() || c.risk() == Risk::Dangerous,
            risk: c.risk(),
            input_schema: c.input_schema(),
            output_schema: c.output_schema(),
        })
    }

    /// Schemas for every command, sorted by name.
    pub fn schemas(&self) -> Vec<CommandSchema> {
        self.list()
            .into_iter()
            .filter_map(|n| self.schema(n))
            .collect()
    }

    /// Deserialize `args`, run, serialize the typed `Output`.
    ///
    /// When `cx` carries an identity, its scopes are checked first
    /// ([`crate::auth::authorize`]), so every authenticated transport enforces
    /// the same rule. Transports check [`CommandSchema::expose`] themselves.
    pub async fn call(&self, name: &str, args: Value, cx: &Ctx<'_>) -> Result<Value, CommandError> {
        let Some(schema) = self.schema(name) else {
            return Err(CommandError::NotFound(format!("unknown command: {name}")));
        };
        crate::auth::authorize(cx.identity.as_ref(), &schema)?;
        match self.get(name) {
            Some(cmd) => cmd.run_json(args, cx).await,
            None => Err(CommandError::NotFound(format!("unknown command: {name}"))),
        }
    }
}

impl Default for CommandRegistry {
    fn default() -> Self {
        Self::new()
    }
}

fn validate(cmd: &dyn ErasedCommand) {
    let name = cmd.name();
    let valid_name = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    assert!(
        valid_name,
        "command name {name:?} must match [a-z0-9_]+ (MCP hosts rewrite other characters)"
    );
    assert!(
        !cmd.description().trim().is_empty(),
        "command {name:?} has an empty description; MCP clients show it to the model"
    );
    assert!(
        !(cmd.mutating() && cmd.risk() == Risk::Read),
        "command {name:?} is mutating, so its risk cannot be 'read'"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::Command;
    use crate::context::AppContext;
    use async_trait::async_trait;

    #[derive(Default)]
    struct BadRisk;

    #[async_trait]
    impl Command for BadRisk {
        type Input = serde_json::Map<String, Value>;
        type Output = bool;
        fn name(&self) -> &'static str {
            "bad_risk"
        }
        fn description(&self) -> &'static str {
            "test"
        }
        fn mutating(&self) -> bool {
            true
        }
        fn risk(&self) -> Risk {
            Risk::Read
        }
        async fn run(&self, _: Self::Input, _: &Ctx<'_>) -> Result<bool, CommandError> {
            Ok(true)
        }
    }

    #[test]
    #[should_panic(expected = "cannot be 'read'")]
    fn mutating_read_is_rejected() {
        CommandRegistry::from_commands([Box::new(BadRisk) as Box<dyn ErasedCommand>]);
    }

    #[test]
    fn builtin_registry_is_valid_and_sorted() {
        let reg = CommandRegistry::new();
        let names = reg.list();
        let mut sorted = names.clone();
        sorted.sort();
        assert_eq!(names, sorted);
        for expected in [
            "ping",
            "greet",
            "config_show",
            "config_get",
            "config_set",
            "doctor",
        ] {
            assert!(names.contains(&expected), "missing command: {expected}");
        }
    }

    #[test]
    fn schemas_carry_contract_metadata() {
        let reg = CommandRegistry::new();
        let set = reg.schema("config_set").unwrap();
        assert!(set.mutating);
        assert_eq!(set.risk, Risk::Write);
        let greet = reg.schema("greet").unwrap();
        assert!(!greet.mutating);
        assert_eq!(greet.risk, Risk::Read);
        let s = greet.input_schema.to_string();
        assert!(s.contains("\"name\""), "greet schema missing name: {s}");
    }

    #[tokio::test]
    async fn unknown_command_is_not_found() {
        let caps = AppContext::default();
        let err = CommandRegistry::new()
            .call("nope", Value::Null, &Ctx::new(&caps))
            .await
            .unwrap_err();
        assert!(matches!(err, CommandError::NotFound(_)));
    }

    #[tokio::test]
    async fn bad_input_is_invalid_input() {
        let caps = AppContext::default();
        let err = CommandRegistry::new()
            .call("greet", serde_json::json!({}), &Ctx::new(&caps))
            .await
            .unwrap_err();
        assert!(matches!(err, CommandError::InvalidInput(_)));
    }

    #[tokio::test]
    async fn identity_scopes_are_enforced() {
        let caps = AppContext::default();
        let read_only = Ctx::new(&caps).with_identity(Some(crate::Identity {
            subject: "u".into(),
            scopes: vec!["services:read".into()],
        }));
        let reg = CommandRegistry::new();
        assert!(reg.call("ping", Value::Null, &read_only).await.is_ok());
        let err = reg
            .call("note_create", serde_json::json!({"body": "x"}), &read_only)
            .await
            .unwrap_err();
        assert!(matches!(err, CommandError::PermissionDenied(_)), "{err}");
    }

    #[tokio::test]
    async fn null_args_mean_empty_object() {
        let caps = AppContext::default();
        let out = CommandRegistry::new()
            .call("ping", Value::Null, &Ctx::new(&caps))
            .await
            .unwrap();
        assert_eq!(out, serde_json::json!({ "pong": true }));
    }
}
