//! Elicitation without a back-channel: the 2026-07-28 multi round-trip
//! request pattern (MRTR, SEP-2322,
//! <https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/mrtr>).
//!
//! ```text
//!  client                                   server
//!    | tools/call {args}                      |
//!    |--------------------------------------->| enhancer runs, asks q0
//!    |   InputRequiredResult                  | command NOT run
//!    |   {inputRequests:{q0}, requestState}   |
//!    |<---------------------------------------|
//!    | tools/call {args, inputResponses:{q0}, |
//!    |            requestState (echoed)}      |
//!    |--------------------------------------->| verify state, re-run the
//!    |   CallToolResult                       | enhancer with q0 answered
//!    |<---------------------------------------|
//! ```
//!
//! The enhancer is re-run from the top on every round; `EnhancedTool::elicit`
//! answers from the round's verified answers and only goes "input required"
//! for the first unanswered question. `inputResponses` carries just the
//! latest round, so earlier answers ride in `requestState`.
//!
//! `requestState` is attacker-controlled input, so it is sealed with
//! HMAC-SHA256 (`rmcp::model::RequestStateCodec`) with a TTL, and bound
//! (associated data, not stored) to the principal, the tool and a digest of
//! the arguments: a client cannot forge an answer, replay the state for
//! another user, or reuse a confirmation on different arguments. Answers in
//! `inputResponses` count only for the questions the state says are pending.
//! Signed, not encrypted: never elicit secrets.
//!
//! Single use: a flow that ends in a mutating command claims its flow id
//! (server-side, in the idempotency table when a database is configured,
//! else in memory) right before the command runs, so replaying the final
//! retry is rejected instead of running the command twice.

use engine::idempotency::{request_hash, IdempotencyStore};
use engine::{AppContext, CommandError};
use rmcp::model::RequestStateCodec;
use rmcp::model::SealOptions;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::Duration;

/// Default lifetime of a `requestState` (time the user has to answer).
pub const DEFAULT_STATE_TTL: Duration = Duration::from_secs(10 * 60);

/// Rounds one call may take before the server gives up (rmcp's client
/// default is the same 10).
pub(crate) const MAX_ROUNDS: u32 = 10;

/// Client-facing text for every state that fails to open. One message for
/// all causes, as `RequestStateCodec::open_with` asks.
pub(crate) const BAD_STATE: &str =
    "invalid or expired requestState; call the tool again without it";

/// The sealed payload. Keep it small: it travels on every retry.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
pub(crate) struct State {
    /// Payload format version.
    pub v: u8,
    /// Flow id: the same across every round of one call; the single-use key.
    pub flow: String,
    /// Rounds issued so far (1 after the first `InputRequiredResult`).
    pub round: u32,
    /// Accepted answers from earlier rounds, by question key (`ElicitResult` JSON).
    pub answers: BTreeMap<String, Value>,
    /// Keys asked in the round this state was issued with.
    pub pending: Vec<String>,
    /// When the whole flow ends (unix ms), fixed on its first round. Every
    /// state of the flow expires by then, however many rounds it takes, and
    /// the single-use record outlives it, so a consumed flow cannot be
    /// resumed by a newer state.
    pub exp: i64,
}

/// Process-wide MRTR machinery, shared by every session of one server.
pub(crate) struct Mrtr {
    codec: RequestStateCodec,
    ttl: Duration,
    /// Flow ids already consumed, with their expiry (unix ms), when there is
    /// no database.
    used: Mutex<HashMap<String, i64>>,
}

impl std::fmt::Debug for Mrtr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mrtr").field("ttl", &self.ttl).finish()
    }
}

/// 32+ bytes from the OS RNG (two v4 UUIDs: 244 random bits).
fn random_key() -> Vec<u8> {
    format!("{}{}", engine::new_run_id(), engine::new_run_id()).into_bytes()
}

impl Mrtr {
    /// `key` must be at least 32 bytes; `None` (or a short key, which is
    /// logged) uses a random per-process key, so states do not survive a
    /// restart or move between replicas.
    pub(crate) fn new(key: Option<&[u8]>, ttl: Duration) -> Self {
        let codec = match key.map(RequestStateCodec::try_new) {
            Some(Ok(c)) => c,
            Some(Err(e)) => {
                tracing::error!(error = %e, "mcp request_state_key rejected; using a random per-process key");
                Self::random_codec()
            }
            None => Self::random_codec(),
        };
        // The DB single-use record lasts RETENTION_MS; a flow must not
        // outlive it.
        let max = Duration::from_millis(engine::idempotency::RETENTION_MS.unsigned_abs());
        Self {
            codec,
            ttl: ttl.min(max),
            used: Mutex::new(HashMap::new()),
        }
    }

    /// Deadline for a flow that starts now.
    pub(crate) fn flow_deadline(&self) -> i64 {
        let ttl_ms = i64::try_from(self.ttl.as_millis()).unwrap_or(i64::MAX);
        engine::db::now_ms().saturating_add(ttl_ms)
    }

    fn random_codec() -> RequestStateCodec {
        RequestStateCodec::try_new(random_key()).expect("random key is long enough")
    }

    pub(crate) fn seal(&self, state: &State, binding: &[u8]) -> Result<String, CommandError> {
        // A state never outlives its flow.
        let left = state.exp.saturating_sub(engine::db::now_ms()).max(1);
        let ttl = Duration::from_millis(left.unsigned_abs()).min(self.ttl);
        let opts = SealOptions::new().associated_data(binding).ttl(ttl);
        self.codec
            .seal_json_with(state, &opts)
            .map_err(|e| CommandError::internal("sealing requestState", e))
    }

    /// Open a client-echoed state. Every failure is the same `Err(())`; the
    /// cause is logged at debug only.
    pub(crate) fn open(&self, sealed: &str, binding: &[u8]) -> Result<State, ()> {
        match self.codec.open_json_with::<State>(sealed, binding) {
            Ok(s)
                if s.v == 1
                    && !s.flow.is_empty()
                    && s.round <= MAX_ROUNDS
                    && s.exp > engine::db::now_ms() =>
            {
                Ok(s)
            }
            Ok(_) => Err(()),
            Err(e) => {
                tracing::debug!(error = %e, "requestState rejected");
                Err(())
            }
        }
    }

    /// Claim `flow` for the one execution of a mutating command. Fails
    /// closed: a lost claim or a store error means the command does not run.
    pub(crate) async fn consume(
        &self,
        caps: &AppContext,
        subject: &str,
        tool: &str,
        flow: &str,
        flow_exp: i64,
        args: &Value,
    ) -> Result<(), CommandError> {
        // The state was valid when opened; the flow may have ended since.
        if flow_exp <= engine::db::now_ms() {
            return Err(CommandError::Conflict(
                "this confirmation has expired; call the tool again".into(),
            ));
        }
        let fresh = match caps.db() {
            Some(db) => {
                let route = format!("mcp/mrtr/{tool}");
                let claim = IdempotencyStore::new(db)
                    .claim(subject, &route, flow, &request_hash(args))
                    .await
                    .map_err(|e| CommandError::internal("claiming the confirmation", e))?;
                claim == engine::idempotency::Claim::Acquired
            }
            None => {
                let now = engine::db::now_ms();
                let mut used = self.used.lock().unwrap_or_else(|p| p.into_inner());
                used.retain(|_, exp| *exp > now);
                // Kept until the flow's own deadline: no state of it opens later.
                used.insert(flow.to_owned(), flow_exp).is_none()
            }
        };
        if fresh {
            Ok(())
        } else {
            Err(CommandError::Conflict(
                "this answer was already used to run the command; call the tool again".into(),
            ))
        }
    }
}

/// What a state is bound to: principal, tool and argument digest. Mixed into
/// the HMAC, never stored in the token.
pub(crate) fn binding(subject: &str, tool: &str, args: &Value) -> Vec<u8> {
    format!("appctl/mrtr/v1\n{subject}\n{tool}\n{}", request_hash(args)).into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn state() -> State {
        State {
            v: 1,
            flow: "f1".into(),
            round: 1,
            answers: BTreeMap::new(),
            pending: vec!["q0".into()],
            exp: engine::db::now_ms() + 60_000,
        }
    }

    #[test]
    fn sealed_state_round_trips_only_with_the_same_binding() {
        let m = Mrtr::new(None, DEFAULT_STATE_TTL);
        let b = binding("alice", "note_delete", &json!({"id": "1"}));
        let st = state();
        let sealed = m.seal(&st, &b).unwrap();
        assert_eq!(m.open(&sealed, &b).unwrap(), st);
        // Argument key order does not matter; values, tool and user do.
        let same = binding("alice", "note_delete", &json!({"id": "1"}));
        assert!(m.open(&sealed, &same).is_ok());
        for other in [
            binding("bob", "note_delete", &json!({"id": "1"})),
            binding("alice", "note_create", &json!({"id": "1"})),
            binding("alice", "note_delete", &json!({"id": "2"})),
        ] {
            assert!(m.open(&sealed, &other).is_err());
        }
    }

    #[test]
    fn tampered_foreign_and_expired_states_are_rejected() {
        let m = Mrtr::new(None, DEFAULT_STATE_TTL);
        let b = binding("a", "t", &json!({}));
        let sealed = m.seal(&state(), &b).unwrap();
        let mut chars: Vec<char> = sealed.chars().collect();
        // Not the last base64 character, whose low bits may be padding.
        let i = chars.len() - 2;
        chars[i] = if chars[i] == 'A' { 'B' } else { 'A' };
        let tampered: String = chars.into_iter().collect();
        assert!(m.open(&tampered, &b).is_err());
        assert!(m.open("garbage", &b).is_err());
        // Another process (another random key) cannot open it.
        let other = Mrtr::new(None, DEFAULT_STATE_TTL);
        assert!(other.open(&sealed, &b).is_err());
        // Expired.
        let short = Mrtr::new(Some(&[7u8; 32]), Duration::from_millis(1));
        let s = short.seal(&state(), &b).unwrap();
        std::thread::sleep(Duration::from_millis(5));
        assert!(short.open(&s, &b).is_err());
        // A fresh token of a flow whose deadline has passed does not open,
        // even within the token's own TTL.
        let mut done = state();
        done.exp = engine::db::now_ms() - 1;
        let late = m.seal(&done, &b).unwrap();
        assert!(m.open(&late, &b).is_err());
    }

    #[test]
    fn a_configured_key_is_shared_between_instances() {
        let key = [9u8; 40];
        let a = Mrtr::new(Some(&key), DEFAULT_STATE_TTL);
        let b = Mrtr::new(Some(&key), DEFAULT_STATE_TTL);
        let bind = binding("a", "t", &json!({}));
        assert!(b.open(&a.seal(&state(), &bind).unwrap(), &bind).is_ok());
    }

    #[tokio::test]
    async fn a_flow_is_consumed_once_without_a_database() {
        let m = Mrtr::new(None, DEFAULT_STATE_TTL);
        let caps = AppContext::default();
        let args = json!({});
        let exp = m.flow_deadline();
        assert!(m.consume(&caps, "a", "t", "f1", exp, &args).await.is_ok());
        let again = m.consume(&caps, "a", "t", "f1", exp, &args).await;
        assert!(matches!(again, Err(CommandError::Conflict(_))), "{again:?}");
        assert!(m.consume(&caps, "a", "t", "f2", exp, &args).await.is_ok());
    }
}
