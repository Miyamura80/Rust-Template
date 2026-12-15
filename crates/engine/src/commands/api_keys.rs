//! `api_key_create` / `api_key_list` / `api_key_revoke`: operator key
//! management. CLI-only: whoever can run `appctl` on the server already owns
//! it, and these must never be reachable over the network.
//!
//! ```text
//! appctl call api_key_create --args '{"user_id":"ada","scopes":["standard"]}'
//! ```

use crate::auth::{validate_scopes, ApiKeyInfo, ApiKeyStore, NewKey};
use crate::commands::{Command, CommandError, Expose, Risk};
use crate::context::Ctx;
use crate::register_command;
use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

fn db_err(e: sqlx::Error) -> CommandError {
    CommandError::internal("the api_keys table could not be accessed", e)
}

// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ApiKeyCreate;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ApiKeyCreateInput {
    /// The principal the key acts as (becomes `Identity.subject`).
    pub user_id: String,
    /// Label to recognise the key by.
    #[serde(default = "default_name")]
    pub name: String,
    /// Scopes or templates (`read_only`, `standard`, `admin`). Omit for an
    /// unrestricted key.
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    /// Expire the key after this many days.
    #[serde(default)]
    pub expires_in_days: Option<u32>,
}

fn default_name() -> String {
    "Default".into()
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ApiKeyCreateOutput {
    /// The raw key. Shown only now: store it, it cannot be recovered.
    pub api_key: String,
    pub key: ApiKeyInfo,
}

#[async_trait]
impl Command for ApiKeyCreate {
    type Input = ApiKeyCreateInput;
    type Output = ApiKeyCreateOutput;
    fn name(&self) -> &'static str {
        "api_key_create"
    }
    fn description(&self) -> &'static str {
        "Create an API key for a user (the raw key is shown once)"
    }
    fn expose(&self) -> Expose {
        Expose::cli_only()
    }
    fn risk(&self) -> Risk {
        Risk::Write
    }
    async fn run(
        &self,
        i: ApiKeyCreateInput,
        cx: &Ctx<'_>,
    ) -> Result<ApiKeyCreateOutput, CommandError> {
        if i.user_id.trim().is_empty() {
            return Err(CommandError::InvalidInput(
                "user_id must not be empty".into(),
            ));
        }
        let scopes = i
            .scopes
            .map(|s| validate_scopes(&s))
            .transpose()
            .map_err(CommandError::InvalidInput)?;
        let (api_key, key) = ApiKeyStore::new(cx.db()?)
            .create(NewKey {
                user_id: i.user_id.trim(),
                name: &i.name,
                scopes,
                expires_in_days: i.expires_in_days,
            })
            .await
            .map_err(db_err)?;
        Ok(ApiKeyCreateOutput { api_key, key })
    }
}

register_command!(ApiKeyCreate);

// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ApiKeyList;

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ApiKeyListInput {
    /// Only this user's keys; omit for all users.
    #[serde(default)]
    pub user_id: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ApiKeyListOutput {
    pub keys: Vec<ApiKeyInfo>,
}

#[async_trait]
impl Command for ApiKeyList {
    type Input = ApiKeyListInput;
    type Output = ApiKeyListOutput;
    fn name(&self) -> &'static str {
        "api_key_list"
    }
    fn description(&self) -> &'static str {
        "List active API keys, newest first"
    }
    fn expose(&self) -> Expose {
        Expose::cli_only()
    }
    async fn run(
        &self,
        i: ApiKeyListInput,
        cx: &Ctx<'_>,
    ) -> Result<ApiKeyListOutput, CommandError> {
        let keys = ApiKeyStore::new(cx.db()?)
            .list(i.user_id.as_deref())
            .await
            .map_err(db_err)?;
        Ok(ApiKeyListOutput { keys })
    }
}

register_command!(ApiKeyList);

// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct ApiKeyRevoke;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ApiKeyRevokeInput {
    /// The key's `id`, or its display prefix (`sk_1234abcd`).
    pub key: String,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct ApiKeyRevokeOutput {
    pub revoked: u64,
}

#[async_trait]
impl Command for ApiKeyRevoke {
    type Input = ApiKeyRevokeInput;
    type Output = ApiKeyRevokeOutput;
    fn name(&self) -> &'static str {
        "api_key_revoke"
    }
    fn description(&self) -> &'static str {
        "Revoke an API key by id or display prefix"
    }
    fn expose(&self) -> Expose {
        Expose::cli_only()
    }
    fn risk(&self) -> Risk {
        Risk::Dangerous
    }
    async fn run(
        &self,
        i: ApiKeyRevokeInput,
        cx: &Ctx<'_>,
    ) -> Result<ApiKeyRevokeOutput, CommandError> {
        let store = ApiKeyStore::new(cx.db()?);
        let matches = store.matching(i.key.trim()).await.map_err(db_err)?;
        if matches.len() > 1 {
            return Err(CommandError::InvalidInput(format!(
                "{:?} matches {} active keys; pass the full key id from api_key_list",
                i.key,
                matches.len()
            )));
        }
        let revoked = store.revoke(i.key.trim()).await.map_err(db_err)?;
        if revoked == 0 {
            return Err(CommandError::NotFound(format!(
                "no active key {:?}; run api_key_list",
                i.key
            )));
        }
        Ok(ApiKeyRevokeOutput { revoked })
    }
}

register_command!(ApiKeyRevoke);
