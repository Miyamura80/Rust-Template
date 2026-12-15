//! `config_show` / `config_get` / `config_set`: read and override the app
//! configuration.
//!
//! The read commands serialize [`app_config::AppConfig`], whose secret fields
//! are `skip_serializing`, so API keys can never be read back through them.
//! `config_set` writes the git-ignored `.global_config.yaml` override layer and
//! reloads. It is **CLI-only**: over HTTP or MCP it would let any caller
//! rewrite server settings (auth, CORS, database URL).

use super::config_file::{lock_override, same_setting, write_private, OwnerNotKept, LOCK_WAIT};
use crate::commands::{Command, CommandError, Expose, Risk};
use crate::context::Ctx;
use crate::register_command;
use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

fn config_json() -> Result<Value, CommandError> {
    let cfg = app_config::try_get_config()
        .map_err(|e| CommandError::internal("configuration failed to load", e))?;
    serde_json::to_value(cfg).map_err(|e| CommandError::internal("serializing config", e))
}

// ---------------------------------------------------------------------------
// config_show
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ConfigShow;

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ConfigShowInput {}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConfigShowOutput {
    /// The effective configuration, secrets excluded.
    pub config: Value,
}

#[async_trait]
impl Command for ConfigShow {
    type Input = ConfigShowInput;
    type Output = ConfigShowOutput;
    fn name(&self) -> &'static str {
        "config_show"
    }
    fn description(&self) -> &'static str {
        "Show the effective configuration (secrets excluded)"
    }
    async fn run(&self, _: ConfigShowInput, _: &Ctx<'_>) -> Result<ConfigShowOutput, CommandError> {
        Ok(ConfigShowOutput {
            config: config_json()?,
        })
    }
}

register_command!(ConfigShow);

// ---------------------------------------------------------------------------
// config_get
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ConfigGet;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConfigGetInput {
    /// Dot-separated key, e.g. `server.port` or `default_llm.default_model`.
    pub key: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConfigGetOutput {
    pub key: String,
    pub value: Value,
}

#[async_trait]
impl Command for ConfigGet {
    type Input = ConfigGetInput;
    type Output = ConfigGetOutput;
    fn name(&self) -> &'static str {
        "config_get"
    }
    fn description(&self) -> &'static str {
        "Get a configuration value by dot-separated key (secrets excluded)"
    }
    async fn run(
        &self,
        input: ConfigGetInput,
        _: &Ctx<'_>,
    ) -> Result<ConfigGetOutput, CommandError> {
        let mut obj = config_json()?;
        for part in input.key.split('.') {
            obj = match obj {
                Value::Object(mut m) if m.contains_key(part) => m.remove(part).unwrap_or_default(),
                _ => {
                    return Err(CommandError::NotFound(format!(
                        "config key {:?} not found; call config_show to list keys",
                        input.key
                    )))
                }
            };
        }
        Ok(ConfigGetOutput {
            key: input.key,
            value: obj,
        })
    }
}

register_command!(ConfigGet);

// ---------------------------------------------------------------------------
// config_set
// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ConfigSet;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ConfigSetInput {
    /// Dot-separated key, e.g. `features.new_ui`.
    pub key: String,
    /// Raw value; coerced to bool, null, integer or float when it parses as one.
    pub value: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ConfigSetOutput {
    pub key: String,
    pub coerced_value: Value,
    /// The override file that was written.
    pub path: String,
}

/// Coerce a CLI string the way MCP-Template's `config_set` does.
fn coerce(raw: &str) -> Value {
    match raw.to_ascii_lowercase().as_str() {
        "true" | "yes" => return Value::Bool(true),
        "false" | "no" => return Value::Bool(false),
        "null" => return Value::Null,
        _ => {}
    }
    if let Ok(i) = raw.parse::<i64>() {
        return Value::from(i);
    }
    if let Some(f) = raw
        .parse::<f64>()
        .ok()
        .and_then(serde_json::Number::from_f64)
    {
        return Value::Number(f);
    }
    Value::String(raw.to_string())
}

fn set_path(root: &mut Value, parts: &[&str], value: Value) {
    let mut cur = root;
    for part in &parts[..parts.len() - 1] {
        if !cur.get(*part).is_some_and(Value::is_object) {
            cur[*part] = Value::Object(Default::default());
        }
        cur = &mut cur[*part];
    }
    cur[parts[parts.len() - 1]] = value;
}

#[async_trait]
impl Command for ConfigSet {
    type Input = ConfigSetInput;
    type Output = ConfigSetOutput;
    fn name(&self) -> &'static str {
        "config_set"
    }
    fn description(&self) -> &'static str {
        "Set a configuration override in the local .global_config.yaml layer"
    }
    fn expose(&self) -> Expose {
        Expose::cli_only()
    }
    fn risk(&self) -> Risk {
        Risk::Write
    }
    fn validate(&self, input: &ConfigSetInput) -> Result<(), CommandError> {
        if input.key.split('.').any(str::is_empty) {
            return Err(CommandError::InvalidInput(format!(
                "key {:?} has an empty segment; use dot-separated names like server.port",
                input.key
            )));
        }
        Ok(())
    }
    async fn run(
        &self,
        input: ConfigSetInput,
        _: &Ctx<'_>,
    ) -> Result<ConfigSetOutput, CommandError> {
        let parts: Vec<&str> = input.key.split('.').collect();
        let path = app_config::local_override_path();
        // One writer at a time, across processes too (two `appctl call`s), so
        // two sets cannot both read the same base file and drop each other's
        // key. Held until the guard drops at the end of this call.
        let _guard = lock_override(&path, LOCK_WAIT).await?;
        let current = match std::fs::read_to_string(&path) {
            Ok(text) => Some(text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(CommandError::internal("reading the override file", e)),
        };
        let mut doc: Value = match current.as_deref() {
            Some(text) if !text.trim().is_empty() => serde_saphyr::from_str(text).map_err(|e| {
                CommandError::internal("the local override file is not valid YAML", e)
            })?,
            _ => Value::Object(Default::default()),
        };
        if !doc.is_object() {
            doc = Value::Object(Default::default());
        }
        let coerced = coerce(&input.value);
        set_path(&mut doc, &parts, coerced.clone());
        let yaml = serde_saphyr::to_string(&doc)
            .map_err(|e| CommandError::internal("serializing the override file", e))?;
        // Validate a candidate next to the live file, then rename it into
        // place: other processes only ever see the old or the new valid file.
        let candidate = path.with_file_name(format!(
            ".global_config.{}.candidate.yaml",
            std::process::id()
        ));
        write_private(&candidate, &path, yaml.as_bytes()).map_err(|e| {
            match e.get_ref().and_then(|i| i.downcast_ref::<OwnerNotKept>()) {
                Some(owner) => CommandError::PermissionDenied(owner.to_string()),
                None => CommandError::internal("writing the candidate override file", e),
            }
        })?;
        let ignored = match app_config::validate_local_override(&candidate) {
            Ok(ignored) => ignored,
            Err(e) => {
                let _ = std::fs::remove_file(&candidate);
                // The value may be a credential and the parse error can quote
                // it, so neither reaches the caller; the log keeps the detail.
                tracing::warn!(key = %input.key, error = %e, "config_set rejected a value");
                return Err(CommandError::InvalidInput(format!(
                    "{} was rejected and not saved: the value does not fit that setting's \
                     type (see the server log for details)",
                    input.key
                )));
            }
        };
        if ignored.iter().any(|p| same_setting(p, &input.key)) {
            let _ = std::fs::remove_file(&candidate);
            return Err(CommandError::InvalidInput(format!(
                "{} is not a setting and was not saved; check the spelling \
                 (config_show lists the settings; any features.<name> is allowed)",
                input.key
            )));
        }
        if let Err(e) = std::fs::rename(&candidate, &path) {
            let _ = std::fs::remove_file(&candidate);
            return Err(CommandError::internal("replacing the override file", e));
        }
        app_config::reload_config()
            .map_err(|e| CommandError::internal("reloading the saved configuration", e))?;
        Ok(ConfigSetOutput {
            key: input.key,
            coerced_value: coerced,
            path: path.display().to_string(),
        })
    }
}

register_command!(ConfigSet);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::AppContext;
    use serde_json::json;

    #[test]
    fn coerce_matches_reference_semantics() {
        assert_eq!(coerce("yes"), json!(true));
        assert_eq!(coerce("False"), json!(false));
        assert_eq!(coerce("null"), Value::Null);
        assert_eq!(coerce("42"), json!(42));
        assert_eq!(coerce("0.5"), json!(0.5));
        assert_eq!(coerce("hello"), json!("hello"));
    }

    #[test]
    fn set_path_creates_nested_objects() {
        let mut v = json!({ "a": 1 });
        set_path(&mut v, &["a", "b", "c"], json!(true));
        assert_eq!(v, json!({ "a": { "b": { "c": true } } }));
    }

    #[tokio::test]
    async fn get_reads_nested_key_and_show_hides_secrets() {
        let caps = AppContext::default();
        let cx = Ctx::new(&caps);
        let out = ConfigGet
            .run(
                ConfigGetInput {
                    key: "server.port".into(),
                },
                &cx,
            )
            .await
            .unwrap();
        assert!(out.value.is_u64());
        let shown = ConfigShow.run(ConfigShowInput {}, &cx).await.unwrap();
        assert!(!shown.config.to_string().contains("api_key"));
    }

    #[tokio::test]
    async fn get_missing_key_is_not_found() {
        let caps = AppContext::default();
        let err = ConfigGet
            .run(
                ConfigGetInput {
                    key: "nope.nada".into(),
                },
                &Ctx::new(&caps),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CommandError::NotFound(_)));
    }
}
