//! Example enhancers over the `notes` commands.
//!
//! - `note_list` renders the Notes MCP App (`ui://appctl/notes`) when the host
//!   can show apps; the iframe receives the same output as its first tool
//!   result and calls `note_create` / `note_delete` back through the host.
//! - `note_delete` asks the user to confirm when the client can elicit (in
//!   band on stdio, in `input_required` rounds on 2026-07-28); otherwise it
//!   runs headless (the `destructiveHint` annotation lets the host gate it
//!   instead).

use super::{AppResource, Elicited, EnhancedTool, Enhancer};
use crate::{register_app, register_enhancer};
use async_trait::async_trait;
use engine::CommandError;
use serde::Deserialize;
use serde_json::Value;

pub const NOTES_APP: &str = "ui://appctl/notes";

register_app!(AppResource {
    name: "notes",
    uri: NOTES_APP,
    description: "Notes dashboard: list, add and delete notes",
    html: include_str!("../../apps/notes/dist/mcp-app.html"),
});

struct NotesApp;

#[async_trait]
impl Enhancer for NotesApp {
    fn tool(&self) -> &'static str {
        "note_list"
    }

    fn app_uri(&self) -> Option<&'static str> {
        Some(NOTES_APP)
    }

    async fn run(&self, tool: &mut EnhancedTool) -> Result<Value, CommandError> {
        let out = tool.call().await?;
        if tool.can_show_app() {
            tool.send_app(NOTES_APP);
        }
        Ok(out)
    }
}
register_enhancer!(NotesApp);

/// The confirmation form. Flat and primitive-only, as elicitation requires.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ConfirmDelete {
    /// Tick to delete the note permanently.
    confirm: bool,
}
rmcp::elicit_safe!(ConfirmDelete);

struct ConfirmNoteDelete;

#[async_trait]
impl Enhancer for ConfirmNoteDelete {
    fn tool(&self) -> &'static str {
        "note_delete"
    }

    async fn run(&self, tool: &mut EnhancedTool) -> Result<Value, CommandError> {
        if tool.can_elicit() {
            let id = tool.input.get("id").and_then(Value::as_str).unwrap_or("?");
            let answer = tool
                .elicit::<ConfirmDelete>(&format!("Delete note {id}? This cannot be undone."))
                .await?;
            if !matches!(answer, Elicited::Accepted(ConfirmDelete { confirm: true })) {
                return Err(CommandError::PermissionDenied(
                    "the user did not confirm the deletion".into(),
                ));
            }
        }
        tool.call().await
    }
}
register_enhancer!(ConfirmNoteDelete);
