//! Persistence for `Idempotency-Key` handling (Stripe /
//! draft-ietf-httpapi-idempotency-key-header), ported from MCP-Template's
//! `api_server/idempotency.py`.
//!
//! The transport owns the policy (which routes, which status codes); this
//! module owns the table. Flow:
//!
//! 1. [`IdempotencyStore::claim`] inserts an in-flight row, unique on
//!    `(user_id, route, key)`. Losing the insert means the key is taken, and
//!    the result says whether to replay, reject a payload mismatch, or report
//!    an in-flight request.
//! 2. The command runs once. On success, [`IdempotencyStore::complete`] caches
//!    the response. On a client error (raised before any side effect),
//!    [`IdempotencyStore::release`] deletes the claim so the same key can be
//!    retried. On an ambiguous failure the claim is kept: a retry gets 409
//!    rather than repeating an irreversible side effect, until the TTL sweep
//!    clears the row.

use crate::db::{now_ms, Db};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Matches Stripe's key-length guidance.
pub const KEY_MAX_LEN: usize = 255;
/// Stripe's 24h window: a retry after this re-executes.
pub const RETENTION_MS: i64 = 24 * 60 * 60 * 1000;

/// Outcome of trying to claim a key.
#[derive(Debug, Clone, PartialEq)]
pub enum Claim {
    /// The caller holds the key and must run the command.
    Acquired,
    /// A completed earlier request with the same payload: replay it. The
    /// status is stored rather than assumed, so a transport that answers a
    /// command with something other than 200 (a 201, say) replays it as sent.
    Replay { status: u16, body: Value },
    /// The key was used with a different payload (422).
    PayloadMismatch,
    /// An earlier request with this key has not finished (409).
    InFlight,
}

/// Check a client-supplied key; the error text is client-facing.
pub fn validate_key(raw: Option<&str>) -> Result<String, String> {
    let key = raw.map(str::trim).unwrap_or_default();
    if key.is_empty() {
        return Err("Idempotency-Key header is required for this request".into());
    }
    if key.len() > KEY_MAX_LEN {
        return Err(format!(
            "Idempotency-Key must not exceed {KEY_MAX_LEN} characters"
        ));
    }
    Ok(key.to_string())
}

/// Write `v` as JSON with object keys sorted at every level, so the hash does
/// not depend on key order (serde_json may preserve insertion order).
fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String((*k).clone()).to_string());
                out.push(':');
                write_canonical(&m[*k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(x, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// Stable SHA-256 of a request payload, independent of key order.
pub fn request_hash(payload: &Value) -> String {
    let mut s = String::new();
    write_canonical(payload, &mut s);
    crate::hex(&Sha256::digest(s.as_bytes()))
}

/// `(request_hash, status_code, response_body, completed_at)`.
type StoredRow = (String, Option<i64>, Option<String>, Option<i64>);

pub struct IdempotencyStore<'a> {
    db: &'a Db,
}

impl<'a> IdempotencyStore<'a> {
    pub fn new(db: &'a Db) -> Self {
        Self { db }
    }

    pub async fn claim(
        &self,
        user_id: &str,
        route: &str,
        key: &str,
        hash: &str,
    ) -> Result<Claim, sqlx::Error> {
        let inserted = sqlx::query(
            "INSERT INTO idempotency_keys (user_id, route, idempotency_key, request_hash, created_at) \
             VALUES ($1, $2, $3, $4, $5) ON CONFLICT DO NOTHING",
        )
        .bind(user_id)
        .bind(route)
        .bind(key)
        .bind(hash)
        .bind(now_ms())
        .execute(self.db.pool())
        .await?
        .rows_affected();
        if inserted == 1 {
            return Ok(Claim::Acquired);
        }
        let row: Option<StoredRow> = sqlx::query_as(
            "SELECT request_hash, status_code, response_body, completed_at FROM idempotency_keys \
             WHERE user_id = $1 AND route = $2 AND idempotency_key = $3",
        )
        .bind(user_id)
        .bind(route)
        .bind(key)
        .fetch_optional(self.db.pool())
        .await?;
        Ok(match row {
            // The competing claim was released between our insert and read:
            // transient, the client may retry.
            None => Claim::InFlight,
            Some((h, _, _, _)) if h != hash => Claim::PayloadMismatch,
            Some((_, _, _, None)) => Claim::InFlight,
            Some((_, status, body, Some(_))) => Claim::Replay {
                status: status.and_then(|s| u16::try_from(s).ok()).unwrap_or(200),
                body: body
                    .and_then(|b| serde_json::from_str(&b).ok())
                    .unwrap_or(Value::Null),
            },
        })
    }

    pub async fn complete(
        &self,
        user_id: &str,
        route: &str,
        key: &str,
        status: u16,
        body: &Value,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE idempotency_keys SET status_code = $1, response_body = $2, completed_at = $3 \
             WHERE user_id = $4 AND route = $5 AND idempotency_key = $6",
        )
        .bind(i64::from(status))
        .bind(body.to_string())
        .bind(now_ms())
        .bind(user_id)
        .bind(route)
        .bind(key)
        .execute(self.db.pool())
        .await
        .map(|_| ())
    }

    pub async fn release(&self, user_id: &str, route: &str, key: &str) -> Result<(), sqlx::Error> {
        sqlx::query(
            "DELETE FROM idempotency_keys WHERE user_id = $1 AND route = $2 AND idempotency_key = $3",
        )
        .bind(user_id)
        .bind(route)
        .bind(key)
        .execute(self.db.pool())
        .await
        .map(|_| ())
    }

    /// Delete rows older than [`RETENTION_MS`]. Returns the count removed.
    /// Safe to schedule; the HTTP layer also runs it on ~1% of requests.
    pub async fn cleanup_expired(&self) -> Result<u64, sqlx::Error> {
        sqlx::query("DELETE FROM idempotency_keys WHERE created_at < $1")
            .bind(now_ms() - RETENTION_MS)
            .execute(self.db.pool())
            .await
            .map(|r| r.rows_affected())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn hash_ignores_key_order() {
        assert_eq!(
            request_hash(&json!({"a": 1, "b": {"y": 2, "x": [1, {"q": 0, "p": 1}]}})),
            request_hash(&json!({"b": {"x": [1, {"p": 1, "q": 0}], "y": 2}, "a": 1}))
        );
        assert_ne!(
            request_hash(&json!({"a": 1})),
            request_hash(&json!({"a": 2}))
        );
    }

    #[test]
    fn key_validation() {
        assert!(validate_key(None).is_err());
        assert!(validate_key(Some("  ")).is_err());
        assert!(validate_key(Some(&"k".repeat(256))).is_err());
        assert_eq!(validate_key(Some(" abc ")).unwrap(), "abc");
    }

    #[tokio::test]
    async fn claim_complete_replay_mismatch_release() {
        claim_flow(&Db::in_memory().await.unwrap()).await;
    }

    /// The same flow against a real server when `TEST_DATABASE_URL` is set
    /// (e.g. `postgres://postgres@127.0.0.1:55432/apptest`); skipped otherwise.
    #[tokio::test]
    async fn claim_flow_on_test_database_url() {
        let Ok(url) = std::env::var("TEST_DATABASE_URL") else {
            return;
        };
        let db = Db::connect(&url, 2).await.unwrap();
        sqlx::query("DELETE FROM idempotency_keys")
            .execute(db.pool())
            .await
            .unwrap();
        claim_flow(&db).await;
    }

    async fn claim_flow(db: &Db) {
        let store = IdempotencyStore::new(db);
        let h1 = request_hash(&json!({"x": 1}));
        let h2 = request_hash(&json!({"x": 2}));

        assert_eq!(
            store.claim("u", "r", "k", &h1).await.unwrap(),
            Claim::Acquired
        );
        assert_eq!(
            store.claim("u", "r", "k", &h1).await.unwrap(),
            Claim::InFlight
        );
        // Same key, other user or route: independent namespaces.
        assert_eq!(
            store.claim("v", "r", "k", &h1).await.unwrap(),
            Claim::Acquired
        );
        assert_eq!(
            store.claim("u", "r2", "k", &h1).await.unwrap(),
            Claim::Acquired
        );

        store
            .complete("u", "r", "k", 200, &json!({"ok": true}))
            .await
            .unwrap();
        assert_eq!(
            store.claim("u", "r", "k", &h1).await.unwrap(),
            Claim::Replay {
                status: 200,
                body: json!({"ok": true})
            }
        );
        assert_eq!(
            store.claim("u", "r", "k", &h2).await.unwrap(),
            Claim::PayloadMismatch
        );

        store.release("u", "r", "k").await.unwrap();
        assert_eq!(
            store.claim("u", "r", "k", &h2).await.unwrap(),
            Claim::Acquired
        );
    }

    #[tokio::test]
    async fn cleanup_removes_only_expired_rows() {
        let db = Db::in_memory().await.unwrap();
        let store = IdempotencyStore::new(&db);
        store.claim("u", "r", "fresh", "h").await.unwrap();
        sqlx::query(
            "INSERT INTO idempotency_keys (user_id, route, idempotency_key, request_hash, created_at) \
             VALUES ('u', 'r', 'old', 'h', $1)",
        )
        .bind(now_ms() - RETENTION_MS - 1)
        .execute(db.pool())
        .await
        .unwrap();
        assert_eq!(store.cleanup_expired().await.unwrap(), 1);
        assert_eq!(
            store.claim("u", "r", "fresh", "h").await.unwrap(),
            Claim::InFlight
        );
    }
}
