//! [`CommandRegistry`]: every registered command, validated once at startup.

use super::{CommandRegistration, ErasedCommand, Expose, Risk, Surface};
use crate::context::Ctx;
use crate::error::CommandError;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;

/// A command's public contract, consumed by `GET /api/v1/commands`, MCP
/// `tools/list` and the generated tool docs. Built once per command.
#[derive(Debug, Clone, Serialize)]
pub struct CommandSchema {
    pub name: String,
    pub description: String,
    pub expose: Expose,
    /// `risk.is_mutating()`, serialized for clients that only need the flag.
    pub mutating: bool,
    pub risk: Risk,
    pub input_schema: Value,
    pub output_schema: Value,
}

struct Entry {
    schema: CommandSchema,
    cmd: Box<dyn ErasedCommand>,
}

pub struct CommandRegistry {
    commands: BTreeMap<&'static str, Entry>,
}

impl CommandRegistry {
    /// Build the registry from every `register_command!`-registered command.
    ///
    /// # Panics
    ///
    /// On a scaffolding mistake: a duplicate or non-snake_case name, or an
    /// empty description. These fail at startup (and in `cargo test`) rather
    /// than surface as a tool an MCP host can't call.
    pub fn new() -> Self {
        Self::from_commands(
            inventory::iter::<CommandRegistration>
                .into_iter()
                .map(|r| (r.make)()),
        )
    }

    /// Build a registry from explicit commands (tests, embedding).
    pub fn from_commands(cmds: impl IntoIterator<Item = Box<dyn ErasedCommand>>) -> Self {
        let mut commands = BTreeMap::new();
        for cmd in cmds {
            validate(cmd.as_ref());
            let name = cmd.name();
            let schema = CommandSchema {
                name: name.to_string(),
                description: cmd.description().to_string(),
                expose: cmd.expose(),
                mutating: cmd.risk().is_mutating(),
                risk: cmd.risk(),
                input_schema: cmd.input_schema(),
                output_schema: cmd.output_schema(),
            };
            if commands.insert(name, Entry { schema, cmd }).is_some() {
                panic!("duplicate command registered: {name}");
            }
        }
        Self { commands }
    }

    /// All registered command names, sorted.
    pub fn list(&self) -> Vec<&'static str> {
        self.commands.keys().copied().collect()
    }

    /// The schema of any registered command, regardless of surface.
    pub fn schema(&self, name: &str) -> Option<&CommandSchema> {
        self.commands.get(name).map(|e| &e.schema)
    }

    /// Schemas of every command, sorted by name.
    pub fn schemas(&self) -> impl Iterator<Item = &CommandSchema> {
        self.commands.values().map(|e| &e.schema)
    }

    /// Schemas of the commands `surface` may see, sorted by name.
    pub fn visible(&self, surface: Surface) -> impl Iterator<Item = &CommandSchema> {
        self.schemas().filter(move |s| s.expose.allows(surface))
    }

    /// The schema of `name` as `surface` sees it: a command it does not
    /// expose is `NotFound`, exactly like an unknown one.
    pub fn lookup(&self, surface: Surface, name: &str) -> Result<&CommandSchema, CommandError> {
        self.entry(surface, name).map(|e| &e.schema)
    }

    fn entry(&self, surface: Surface, name: &str) -> Result<&Entry, CommandError> {
        self.commands
            .get(name)
            .filter(|e| e.schema.expose.allows(surface))
            .ok_or_else(|| CommandError::NotFound(format!("unknown command: {name}")))
    }

    /// Check that `name` is visible on `surface` and that the caller's scopes
    /// allow it, without running it. Transports that can answer without
    /// calling (an idempotent replay) must check this first.
    pub fn authorize(
        &self,
        surface: Surface,
        name: &str,
        cx: &Ctx<'_>,
    ) -> Result<(), CommandError> {
        let entry = self.entry(surface, name)?;
        crate::auth::authorize(cx.identity.as_ref(), &entry.schema)
    }

    /// Check that `args` deserialize as `name`'s input and pass
    /// `Command::validate`, without running it. Scopes are not checked: call
    /// `authorize` first. A transport that records the outcome of a call
    /// (idempotency) checks this first, so a request rejected before the
    /// command ran is not kept.
    pub fn check_input(
        &self,
        surface: Surface,
        name: &str,
        args: &Value,
    ) -> Result<(), CommandError> {
        self.entry(surface, name)?.cmd.check_input(args)
    }

    /// Look up, check exposure and scopes, deserialize `args`, run, and
    /// serialize the typed `Output`. Every transport goes through here, so the
    /// visibility and auth rules ([`crate::auth::authorize`]) are enforced once.
    pub async fn call(
        &self,
        surface: Surface,
        name: &str,
        args: Value,
        cx: &Ctx<'_>,
    ) -> Result<Value, CommandError> {
        self.authorize(surface, name, cx)?;
        self.entry(surface, name)?.cmd.run_json(args, cx).await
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::AppContext;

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
        let delete = reg.schema("note_delete").unwrap();
        assert!(delete.mutating, "dangerous implies mutating");
        let greet = reg.schema("greet").unwrap();
        assert!(!greet.mutating);
        assert_eq!(greet.risk, Risk::Read);
        let s = greet.input_schema.to_string();
        assert!(s.contains("\"name\""), "greet schema missing name: {s}");
    }

    #[test]
    fn surfaces_hide_unexposed_commands() {
        let reg = CommandRegistry::new();
        // api_key_create is CLI-only.
        assert!(reg.lookup(Surface::Cli, "api_key_create").is_ok());
        let err = reg.lookup(Surface::Mcp, "api_key_create").unwrap_err();
        assert!(matches!(err, CommandError::NotFound(_)));
        assert!(reg.visible(Surface::Api).all(|s| s.expose.api));
        assert!(reg
            .visible(Surface::Cli)
            .any(|s| s.name == "api_key_create"));
    }

    #[tokio::test]
    async fn unknown_command_is_not_found() {
        let caps = AppContext::default();
        let err = CommandRegistry::new()
            .call(Surface::Cli, "nope", Value::Null, &Ctx::new(&caps))
            .await
            .unwrap_err();
        assert!(matches!(err, CommandError::NotFound(_)));
    }

    #[tokio::test]
    async fn unexposed_command_cannot_be_called() {
        let caps = AppContext::default();
        let err = CommandRegistry::new()
            .call(
                Surface::Api,
                "api_key_create",
                Value::Null,
                &Ctx::new(&caps),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CommandError::NotFound(_)), "{err}");
    }

    #[tokio::test]
    async fn bad_input_is_invalid_input() {
        let caps = AppContext::default();
        let err = CommandRegistry::new()
            .call(
                Surface::Cli,
                "greet",
                serde_json::json!({}),
                &Ctx::new(&caps),
            )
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
        assert!(reg
            .call(Surface::Api, "ping", Value::Null, &read_only)
            .await
            .is_ok());
        let err = reg
            .call(
                Surface::Api,
                "note_create",
                serde_json::json!({"body": "x"}),
                &read_only,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CommandError::PermissionDenied(_)), "{err}");
    }

    #[tokio::test]
    async fn null_args_mean_empty_object() {
        let caps = AppContext::default();
        let out = CommandRegistry::new()
            .call(Surface::Cli, "ping", Value::Null, &Ctx::new(&caps))
            .await
            .unwrap();
        assert_eq!(out, serde_json::json!({ "pong": true }));
    }
}
