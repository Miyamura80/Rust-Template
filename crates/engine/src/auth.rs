//! API keys and scopes, ported from MCP-Template's `api_server/auth/`.
//!
//! - Keys look like `sk_<64 hex>`; only the SHA-256 hash is stored, plus a
//!   short display prefix (`sk_1234abcd`).
//! - Scopes: `services:read` runs read-risk commands; `services:execute` runs
//!   mutating ones. `*` and `services:*` are wildcards. A key with no scope
//!   list (NULL) is unrestricted, like MCP-Template's legacy keys.
//! - [`authorize`] is the one scope check; [`CommandRegistry::call`] applies
//!   it whenever the [`Ctx`] carries an identity, so HTTP and MCP enforce the
//!   same rule. The CLI runs with no identity (local operator, full access).
//!
//! [`CommandRegistry::call`]: crate::CommandRegistry::call
//! [`Ctx`]: crate::Ctx

use crate::commands::CommandSchema;
use crate::context::Identity;
use crate::db::{now_ms, Db};
use crate::error::CommandError;
use serde::Serialize;
use sha2::{Digest, Sha256};

pub const KEY_PREFIX: &str = "sk_";
pub const SERVICES_READ: &str = "services:read";
pub const SERVICES_EXECUTE: &str = "services:execute";
pub const ALL_SCOPES: [&str; 2] = [SERVICES_READ, SERVICES_EXECUTE];

/// Named scope bundles accepted wherever a scope list is.
pub fn scope_template(name: &str) -> Option<Vec<&'static str>> {
    match name {
        "read_only" => Some(vec![SERVICES_READ]),
        "standard" => Some(vec![SERVICES_READ, SERVICES_EXECUTE]),
        "admin" => Some(vec!["*"]),
        _ => None,
    }
}

/// Expand templates and reject unknown scopes. Returns a sorted, deduped list.
pub fn validate_scopes(scopes: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for s in scopes {
        if let Some(t) = scope_template(s) {
            out.extend(t.into_iter().map(String::from));
        } else if s == "*" || s == "services:*" || ALL_SCOPES.contains(&s.as_str()) {
            out.push(s.clone());
        } else {
            return Err(format!(
                "unknown scope {s:?}; use {}, services:*, *, or a template (read_only, standard, admin)",
                ALL_SCOPES.join(", ")
            ));
        }
    }
    out.sort();
    out.dedup();
    Ok(out)
}

/// Does `granted` satisfy `required`? Granted wildcards (`*`, `resource:*`)
/// cover concrete scopes; not the other way round.
pub fn has_scope(required: &str, granted: &[String]) -> bool {
    let resource = required.split(':').next().unwrap_or_default();
    granted
        .iter()
        .any(|g| g == "*" || g == required || *g == format!("{resource}:*"))
}

/// The scope a command needs: `services:execute` for mutating commands,
/// `services:read` otherwise.
pub fn required_scope(schema: &CommandSchema) -> &'static str {
    if schema.mutating {
        SERVICES_EXECUTE
    } else {
        SERVICES_READ
    }
}

/// Check `identity` may run `schema`. `None` (CLI, auth disabled) passes.
pub fn authorize(identity: Option<&Identity>, schema: &CommandSchema) -> Result<(), CommandError> {
    let Some(id) = identity else { return Ok(()) };
    let need = required_scope(schema);
    if has_scope(need, &id.scopes) {
        Ok(())
    } else {
        Err(CommandError::PermissionDenied(format!(
            "{} needs the {need} scope; this key has [{}]",
            schema.name,
            id.scopes.join(", ")
        )))
    }
}

fn hash_key(raw: &str) -> String {
    crate::hex(&Sha256::digest(raw.as_bytes()))
}

/// An API key as listed (never includes the raw key or its hash).
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct ApiKeyInfo {
    pub id: String,
    pub user_id: String,
    /// First characters of the key, for recognising it (`sk_1234abcd`).
    pub key_prefix: String,
    pub name: String,
    /// `null` = unrestricted.
    pub scopes: Option<Vec<String>>,
    pub expires_at: Option<i64>,
    pub last_used_at: Option<i64>,
    pub created_at: i64,
}

/// Options for [`ApiKeyStore::create`].
pub struct NewKey<'a> {
    pub user_id: &'a str,
    pub name: &'a str,
    /// Already validated (see [`validate_scopes`]); `None` = unrestricted.
    pub scopes: Option<Vec<String>>,
    pub expires_in_days: Option<u32>,
}

type KeyRow = (
    String,
    String,
    String,
    String,
    Option<String>,
    Option<i64>,
    Option<i64>,
    i64,
);

fn info_of(r: KeyRow) -> ApiKeyInfo {
    let (id, user_id, key_prefix, name, scopes, expires_at, last_used_at, created_at) = r;
    ApiKeyInfo {
        id,
        user_id,
        key_prefix,
        name,
        scopes: scopes.and_then(|s| serde_json::from_str(&s).ok()),
        expires_at,
        last_used_at,
        created_at,
    }
}

pub struct ApiKeyStore<'a> {
    db: &'a Db,
}

impl<'a> ApiKeyStore<'a> {
    pub fn new(db: &'a Db) -> Self {
        Self { db }
    }

    /// Create a key; returns the raw key (shown once) and its listing.
    pub async fn create(&self, new: NewKey<'_>) -> Result<(String, ApiKeyInfo), sqlx::Error> {
        let mut bytes = [0u8; 32];
        getrandom::fill(&mut bytes).map_err(|e| sqlx::Error::Protocol(e.to_string()))?;
        let raw = format!("{KEY_PREFIX}{}", crate::hex(&bytes));
        let info = ApiKeyInfo {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: new.user_id.to_string(),
            key_prefix: raw[..KEY_PREFIX.len() + 8].to_string(),
            name: new.name.to_string(),
            scopes: new.scopes,
            expires_at: new
                .expires_in_days
                .map(|d| now_ms() + i64::from(d) * 86_400_000),
            last_used_at: None,
            created_at: now_ms(),
        };
        sqlx::query(
            "INSERT INTO api_keys (id, user_id, key_hash, key_prefix, name, scopes, expires_at, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(&info.id)
        .bind(&info.user_id)
        .bind(hash_key(&raw))
        .bind(&info.key_prefix)
        .bind(&info.name)
        .bind(info.scopes.as_ref().map(|s| serde_json::to_string(s).unwrap_or_default()))
        .bind(info.expires_at)
        .bind(info.created_at)
        .execute(self.db.pool())
        .await?;
        Ok((raw, info))
    }

    /// Resolve a raw key to an [`Identity`]; `None` when unknown, revoked or
    /// expired. Records `last_used_at`.
    pub async fn validate(&self, raw: &str) -> Result<Option<Identity>, sqlx::Error> {
        if !raw.starts_with(KEY_PREFIX) {
            return Ok(None);
        }
        let hash = hash_key(raw);
        let now = now_ms();
        let row: Option<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT id, user_id, scopes FROM api_keys \
             WHERE key_hash = $1 AND revoked = 0 AND (expires_at IS NULL OR expires_at > $2)",
        )
        .bind(&hash)
        .bind(now)
        .fetch_optional(self.db.pool())
        .await?;
        let Some((id, user_id, scopes)) = row else {
            return Ok(None);
        };
        sqlx::query("UPDATE api_keys SET last_used_at = $1 WHERE id = $2")
            .bind(now)
            .bind(&id)
            .execute(self.db.pool())
            .await?;
        // NULL means unrestricted; a stored value that does not decode is
        // corrupt, and a corrupt key must fail closed, not become `*`.
        let scopes = match scopes {
            None => vec!["*".into()],
            Some(s) => match serde_json::from_str::<Vec<String>>(&s) {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!(key_id = %id, error = %e, "api key has unreadable scopes; rejecting");
                    return Ok(None);
                }
            },
        };
        Ok(Some(Identity {
            subject: user_id,
            scopes,
        }))
    }

    /// Active (non-revoked, unexpired) keys, newest first; all users when `user_id` is None.
    pub async fn list(&self, user_id: Option<&str>) -> Result<Vec<ApiKeyInfo>, sqlx::Error> {
        let rows: Vec<KeyRow> = sqlx::query_as(
            "SELECT id, user_id, key_prefix, name, scopes, expires_at, last_used_at, created_at \
             FROM api_keys WHERE revoked = 0 AND ($1 IS NULL OR user_id = $1) \
             AND (expires_at IS NULL OR expires_at > $2) \
             ORDER BY created_at DESC, id DESC",
        )
        .bind(user_id)
        .bind(now_ms())
        .fetch_all(self.db.pool())
        .await?;
        Ok(rows.into_iter().map(info_of).collect())
    }

    /// Ids of active (non-revoked, unexpired) keys whose id or display prefix is `id_or_prefix`.
    pub async fn matching(&self, id_or_prefix: &str) -> Result<Vec<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT id FROM api_keys WHERE (id = $1 OR key_prefix = $1) AND revoked = 0 \
             AND (expires_at IS NULL OR expires_at > $2)",
        )
        .bind(id_or_prefix)
        .bind(now_ms())
        .fetch_all(self.db.pool())
        .await
    }

    /// Revoke by id or display prefix; returns how many keys were revoked.
    /// Callers that take a prefix should check [`Self::matching`] first: a
    /// prefix is short enough to be shared.
    pub async fn revoke(&self, id_or_prefix: &str) -> Result<u64, sqlx::Error> {
        sqlx::query(
            "UPDATE api_keys SET revoked = 1 WHERE (id = $1 OR key_prefix = $1) AND revoked = 0",
        )
        .bind(id_or_prefix)
        .execute(self.db.pool())
        .await
        .map(|r| r.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::{Expose, Risk};
    use serde_json::Value;

    fn schema(mutating: bool) -> CommandSchema {
        CommandSchema {
            name: "x".into(),
            description: "x".into(),
            expose: Expose::all(),
            mutating,
            risk: if mutating { Risk::Write } else { Risk::Read },
            input_schema: Value::Null,
            output_schema: Value::Null,
        }
    }

    fn id(scopes: &[&str]) -> Identity {
        Identity {
            subject: "u".into(),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn scope_rules() {
        assert!(authorize(None, &schema(true)).is_ok());
        assert!(authorize(Some(&id(&["services:read"])), &schema(false)).is_ok());
        assert!(authorize(Some(&id(&["services:read"])), &schema(true)).is_err());
        assert!(authorize(Some(&id(&["services:*"])), &schema(true)).is_ok());
        assert!(authorize(Some(&id(&["*"])), &schema(true)).is_ok());
        assert!(authorize(Some(&id(&[])), &schema(false)).is_err());
    }

    #[test]
    fn templates_expand_and_unknown_scopes_fail() {
        assert_eq!(
            validate_scopes(&["standard".into(), "services:read".into()]).unwrap(),
            vec!["services:execute", "services:read"]
        );
        assert!(validate_scopes(&["billing:write".into()]).is_err());
    }

    #[tokio::test]
    async fn create_validate_list_revoke() {
        let db = Db::in_memory().await.unwrap();
        let store = ApiKeyStore::new(&db);
        let (raw, info) = store
            .create(NewKey {
                user_id: "ada",
                name: "ci",
                scopes: Some(vec![SERVICES_READ.into()]),
                expires_in_days: None,
            })
            .await
            .unwrap();
        assert!(raw.starts_with("sk_") && raw.len() == 67);
        assert!(raw.starts_with(&info.key_prefix));

        let who = store.validate(&raw).await.unwrap().unwrap();
        assert_eq!(who.subject, "ada");
        assert_eq!(who.scopes, vec![SERVICES_READ]);
        assert!(store.validate("sk_nope").await.unwrap().is_none());
        assert!(store.validate("not-a-key").await.unwrap().is_none());

        let listed = store.list(Some("ada")).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].last_used_at.is_some());
        assert!(store.list(Some("bob")).await.unwrap().is_empty());

        assert_eq!(store.revoke(&info.key_prefix).await.unwrap(), 1);
        assert!(store.validate(&raw).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn unrestricted_and_expired_keys() {
        let db = Db::in_memory().await.unwrap();
        let store = ApiKeyStore::new(&db);
        let (raw, _) = store
            .create(NewKey {
                user_id: "u",
                name: "n",
                scopes: None,
                expires_in_days: None,
            })
            .await
            .unwrap();
        assert_eq!(
            store.validate(&raw).await.unwrap().unwrap().scopes,
            vec!["*"]
        );

        let (raw, info) = store
            .create(NewKey {
                user_id: "u",
                name: "old",
                scopes: None,
                expires_in_days: Some(1),
            })
            .await
            .unwrap();
        sqlx::query("UPDATE api_keys SET expires_at = $1 WHERE id = $2")
            .bind(now_ms() - 1)
            .bind(&info.id)
            .execute(db.pool())
            .await
            .unwrap();
        assert!(store.validate(&raw).await.unwrap().is_none());
        // Expired keys are not listed as active either.
        assert_eq!(store.list(Some("u")).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn unreadable_scopes_fail_closed() {
        let db = Db::in_memory().await.unwrap();
        let store = ApiKeyStore::new(&db);
        let (raw, info) = store
            .create(NewKey {
                user_id: "u",
                name: "n",
                scopes: Some(vec![SERVICES_READ.into()]),
                expires_in_days: None,
            })
            .await
            .unwrap();
        sqlx::query("UPDATE api_keys SET scopes = $1 WHERE id = $2")
            .bind("not json")
            .bind(&info.id)
            .execute(db.pool())
            .await
            .unwrap();
        assert!(store.validate(&raw).await.unwrap().is_none());
    }
}
