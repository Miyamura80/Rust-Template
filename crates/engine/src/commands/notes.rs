//! `note_create` / `note_list` / `note_delete`: a minimal database-backed
//! feature showing the three risk levels.
//!
//! - `note_create` is mutating (`write`): the HTTP API requires an
//!   `Idempotency-Key` and replays retries.
//! - `note_list` is `read`.
//! - `note_delete` is `dangerous`: hidden by `/mcp?dangerous_tools=false` and
//!   flagged `destructiveHint` to MCP clients.
//!
//! Notes belong to the caller (`Identity.subject`, or `anonymous` with auth
//! off). Delete this file and `migrations/0002_notes.sql` when you start your
//! own feature.

use crate::commands::{Command, CommandError, Risk};
use crate::context::Ctx;
use crate::db::now_ms;
use crate::register_command;
use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

const MAX_BODY: usize = 10_000;
/// Longest `id` note_delete accepts (a UUID is 36).
const MAX_ID: usize = 64;

fn db_err(e: sqlx::Error) -> CommandError {
    CommandError::internal("the notes table could not be accessed", e)
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct Note {
    pub id: String,
    pub body: String,
    /// Unix milliseconds.
    pub created_at: i64,
}

// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct NoteCreate;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NoteCreateInput {
    /// The note text (1 to 10,000 characters).
    pub body: String,
}

#[async_trait]
impl Command for NoteCreate {
    type Input = NoteCreateInput;
    type Output = Note;
    fn name(&self) -> &'static str {
        "note_create"
    }
    fn description(&self) -> &'static str {
        "Save a note for the current user"
    }
    fn risk(&self) -> Risk {
        Risk::Write
    }
    fn validate(&self, input: &NoteCreateInput) -> Result<(), CommandError> {
        let body = input.body.trim();
        if body.is_empty() || body.chars().count() > MAX_BODY {
            return Err(CommandError::InvalidInput(format!(
                "body must be 1 to {MAX_BODY} characters"
            )));
        }
        Ok(())
    }
    async fn run(&self, input: NoteCreateInput, cx: &Ctx<'_>) -> Result<Note, CommandError> {
        let body = input.body.trim().to_string();
        let db = cx.db()?;
        let note = Note {
            id: uuid::Uuid::new_v4().to_string(),
            body,
            created_at: now_ms(),
        };
        sqlx::query("INSERT INTO notes (id, owner, body, created_at) VALUES ($1, $2, $3, $4)")
            .bind(&note.id)
            .bind(cx.subject())
            .bind(&note.body)
            .bind(note.created_at)
            .execute(db.pool())
            .await
            .map_err(db_err)?;
        Ok(note)
    }
}

register_command!(NoteCreate);

// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct NoteList;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NoteListInput {
    /// Maximum notes to return, newest first (1 to 100, default 20).
    #[serde(default = "default_limit")]
    pub limit: u32,
}

fn default_limit() -> u32 {
    20
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct NoteListOutput {
    pub notes: Vec<Note>,
}

#[async_trait]
impl Command for NoteList {
    type Input = NoteListInput;
    type Output = NoteListOutput;
    fn name(&self) -> &'static str {
        "note_list"
    }
    fn description(&self) -> &'static str {
        "List the current user's notes, newest first"
    }
    async fn run(
        &self,
        input: NoteListInput,
        cx: &Ctx<'_>,
    ) -> Result<NoteListOutput, CommandError> {
        let limit = i64::from(input.limit.clamp(1, 100));
        let rows: Vec<(String, String, i64)> = sqlx::query_as(
            "SELECT id, body, created_at FROM notes WHERE owner = $1 \
             ORDER BY created_at DESC, id DESC LIMIT $2",
        )
        .bind(cx.subject())
        .bind(limit)
        .fetch_all(cx.db()?.pool())
        .await
        .map_err(db_err)?;
        Ok(NoteListOutput {
            notes: rows
                .into_iter()
                .map(|(id, body, created_at)| Note {
                    id,
                    body,
                    created_at,
                })
                .collect(),
        })
    }
}

register_command!(NoteList);

// ---------------------------------------------------------------------------

#[derive(Default)]
pub struct NoteDelete;

#[derive(Debug, Deserialize, JsonSchema)]
pub struct NoteDeleteInput {
    /// The `id` returned by note_create or note_list. Required, unless the
    /// client can ask the user to pick the note.
    #[serde(default)]
    pub id: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
pub struct NoteDeleteOutput {
    pub deleted: bool,
}

#[async_trait]
impl Command for NoteDelete {
    type Input = NoteDeleteInput;
    type Output = NoteDeleteOutput;
    fn name(&self) -> &'static str {
        "note_delete"
    }
    fn description(&self) -> &'static str {
        "Permanently delete one of the current user's notes"
    }
    fn risk(&self) -> Risk {
        Risk::Dangerous
    }
    fn validate(&self, input: &NoteDeleteInput) -> Result<(), CommandError> {
        // Ids are UUIDs; a cap keeps a stored failure (which names the id)
        // small. A missing id gets the same answer: an MCP client that can be
        // asked has already picked one through the enhancer.
        let id = input.id.as_deref().unwrap_or_default();
        if id.is_empty() || id.len() > MAX_ID {
            return Err(CommandError::InvalidInput(format!(
                "id must be 1 to {MAX_ID} characters; call note_list for valid ids"
            )));
        }
        Ok(())
    }
    async fn run(
        &self,
        input: NoteDeleteInput,
        cx: &Ctx<'_>,
    ) -> Result<NoteDeleteOutput, CommandError> {
        let id = input.id.unwrap_or_default();
        let n = sqlx::query("DELETE FROM notes WHERE id = $1 AND owner = $2")
            .bind(&id)
            .bind(cx.subject())
            .execute(cx.db()?.pool())
            .await
            .map_err(db_err)?
            .rows_affected();
        if n == 0 {
            return Err(CommandError::NotFound(format!(
                "no note {id:?}; call note_list for valid ids"
            )));
        }
        Ok(NoteDeleteOutput { deleted: true })
    }
}

register_command!(NoteDelete);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{AppContext, Identity};
    use crate::Db;

    fn as_user<'a>(caps: &'a AppContext, who: &str) -> Ctx<'a> {
        Ctx::new(caps).with_identity(Some(Identity {
            subject: who.into(),
            scopes: vec![],
        }))
    }

    #[tokio::test]
    async fn create_list_delete_scoped_by_owner() {
        let caps = AppContext::default().with_db(Db::in_memory().await.unwrap());
        let ada = as_user(&caps, "ada");
        let bob = as_user(&caps, "bob");
        let n = NoteCreate
            .run(
                NoteCreateInput {
                    body: " hi ".into(),
                },
                &ada,
            )
            .await
            .unwrap();
        assert_eq!(n.body, "hi");
        assert_eq!(
            NoteList
                .run(NoteListInput { limit: 5 }, &ada)
                .await
                .unwrap()
                .notes
                .len(),
            1
        );
        assert!(NoteList
            .run(NoteListInput { limit: 5 }, &bob)
            .await
            .unwrap()
            .notes
            .is_empty());
        // Bob cannot delete Ada's note.
        let err = NoteDelete
            .run(
                NoteDeleteInput {
                    id: Some(n.id.clone()),
                },
                &bob,
            )
            .await
            .unwrap_err();
        assert!(matches!(err, CommandError::NotFound(_)));
        assert!(
            NoteDelete
                .run(NoteDeleteInput { id: Some(n.id) }, &ada)
                .await
                .unwrap()
                .deleted
        );
    }

    #[tokio::test]
    async fn empty_body_is_invalid_and_no_db_is_dependency_missing() {
        let caps = AppContext::default();
        let cx = Ctx::new(&caps);
        let err = NoteCreate
            .validate(&NoteCreateInput { body: "".into() })
            .unwrap_err();
        assert!(matches!(err, CommandError::InvalidInput(_)));
        let err = NoteCreate
            .run(NoteCreateInput { body: "x".into() }, &cx)
            .await
            .unwrap_err();
        assert!(matches!(err, CommandError::DependencyMissing(_)));
    }
}
