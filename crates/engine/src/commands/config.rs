//! `config_show` / `config_get` / `config_set`: read and override the app
//! configuration.
//!
//! The read commands serialize [`app_config::AppConfig`], whose secret fields
//! are `skip_serializing`, so API keys can never be read back through them.
//! `config_set` writes the git-ignored `.global_config.yaml` override layer and
//! reloads. It is **CLI-only**: over HTTP or MCP it would let any caller
//! rewrite server settings (auth, CORS, database URL).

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
    async fn run(
        &self,
        input: ConfigSetInput,
        _: &Ctx<'_>,
    ) -> Result<ConfigSetOutput, CommandError> {
        let parts: Vec<&str> = input.key.split('.').collect();
        if parts.iter().any(|p| p.is_empty()) {
            return Err(CommandError::InvalidInput(format!(
                "key {:?} has an empty segment; use dot-separated names like server.port",
                input.key
            )));
        }
        // One writer at a time in this process, so two sets cannot both read
        // the same base file and drop each other's key.
        let _guard = CONFIG_SET_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let path = app_config::local_override_path();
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
        if let Err(e) = app_config::validate_local_override(&candidate) {
            let _ = std::fs::remove_file(&candidate);
            // The value may be a credential and the parse error can quote it,
            // so neither reaches the caller; the log keeps the detail.
            tracing::warn!(key = %input.key, error = %e, "config_set rejected a value");
            return Err(CommandError::InvalidInput(format!(
                "{} was rejected and not saved: the value does not fit that setting's type \
                 (see the server log for details)",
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

/// Write `bytes` to `candidate` with the live file's permissions, or
/// owner-only (0600) when there is no live file yet: the override can hold
/// secrets, and the rename must never widen who can read them.
/// `write_private` could not give the candidate the live file's owner.
#[derive(Debug, thiserror::Error)]
#[error("the override file is owned by {uid}:{gid}; run config_set as that user")]
struct OwnerNotKept {
    uid: u32,
    gid: u32,
}

fn write_private(
    candidate: &std::path::Path,
    live: &std::path::Path,
    bytes: &[u8],
) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    // create_new is O_CREAT|O_EXCL: it never follows a symlink planted at the
    // candidate path. A leftover candidate (crash) is unlinked, not opened.
    opts.write(true).create_new(true);
    if std::fs::symlink_metadata(candidate).is_ok() {
        std::fs::remove_file(candidate)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
        let existing = std::fs::metadata(live).ok();
        let mode = existing
            .as_ref()
            .map(|m| m.permissions().mode() & 0o777)
            .unwrap_or(0o600);
        opts.mode(mode);
        let mut f = opts.open(candidate)?;
        // The rename replaces the file, so keep its owner and group too: an
        // operator editing as root must not leave the service unable to read
        // its own override. If that is not possible, fail before replacing it.
        if let Some(m) = existing {
            let mine = f.metadata()?;
            if (mine.uid(), mine.gid()) != (m.uid(), m.gid()) {
                if let Err(e) = std::os::unix::fs::fchown(&f, Some(m.uid()), Some(m.gid())) {
                    let _ = std::fs::remove_file(candidate);
                    tracing::warn!(error = %e, "config_set could not keep the override's owner");
                    return Err(std::io::Error::other(OwnerNotKept {
                        uid: m.uid(),
                        gid: m.gid(),
                    }));
                }
            }
        }
        // `mode` is filtered by the umask; set it explicitly as well.
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.write_all(bytes)
    }
    #[cfg(not(unix))]
    {
        let _ = live;
        opts.open(candidate)?.write_all(bytes)
    }
}

static CONFIG_SET_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

#[cfg(all(test, unix))]
mod perm_tests {
    use super::write_private;
    use std::os::unix::fs::PermissionsExt;

    fn mode(p: &std::path::Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn new_override_is_owner_only_and_existing_mode_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join(".global_config.yaml");
        let cand = dir.path().join("cand.yaml");
        write_private(&cand, &live, b"a: 1\n").unwrap();
        assert_eq!(mode(&cand), 0o600);

        std::fs::write(&live, "a: 1\n").unwrap();
        std::fs::set_permissions(&live, std::fs::Permissions::from_mode(0o640)).unwrap();
        let cand2 = dir.path().join("cand2.yaml");
        write_private(&cand2, &live, b"a: 2\n").unwrap();
        assert_eq!(mode(&cand2), 0o640);
    }

    #[test]
    fn a_symlink_at_the_candidate_path_is_replaced_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join(".global_config.yaml");
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "untouched").unwrap();
        let cand = dir.path().join("cand.yaml");
        std::os::unix::fs::symlink(&victim, &cand).unwrap();
        write_private(&cand, &live, b"a: 1\n").unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "untouched");
        assert!(!std::fs::symlink_metadata(&cand)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    #[test]
    fn replacement_keeps_the_live_files_owner() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join(".global_config.yaml");
        std::fs::write(&live, "a: 1\n").unwrap();
        let me = std::fs::metadata(&live).unwrap();
        // Only root can hand a file to another user; elsewhere this checks
        // that an unchanged owner is left alone.
        let (uid, gid) = if me.uid() == 0 {
            (65534, 65534)
        } else {
            (me.uid(), me.gid())
        };
        std::os::unix::fs::chown(&live, Some(uid), Some(gid)).unwrap();
        let cand = dir.path().join("cand.yaml");
        write_private(&cand, &live, b"a: 2\n").unwrap();
        let got = std::fs::metadata(&cand).unwrap();
        assert_eq!((got.uid(), got.gid()), (uid, gid));
    }
}
