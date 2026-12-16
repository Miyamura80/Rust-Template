//! Example enhancers over the `notes` commands.
//!
//! - `note_list` renders the Notes MCP App (`ui://appctl/notes`) when the host
//!   can show apps; the iframe receives the same output as its first tool
//!   result and calls `note_create` / `note_delete` back through the host.
//! - `note_delete` asks the user to confirm when the client can elicit (in
//!   band on stdio, in `input_required` rounds on 2026-07-28); otherwise it
//!   runs headless (the `destructiveHint` annotation lets the host gate it
//!   instead). Called without an `id`, it first asks which note (a choice of
//!   the user's newest notes), then confirms that one: two questions, so two
//!   rounds on 2026-07-28, the first answer shaping the second question.

use super::{AppResource, Elicited, EnhancedTool, Enhancer};
use crate::{register_app, register_enhancer};
use async_trait::async_trait;
use engine::CommandError;
use rmcp::model::ElicitationSchema;
use serde::Deserialize;
use serde_json::{json, Value};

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

/// The "which note?" form; its choices are built per call ([`pick_schema`]).
#[derive(Debug, Deserialize)]
struct PickNote {
    id: String,
}

/// How many of the newest notes the picker offers.
const PICK_LIMIT: u32 = 20;
/// Longest note excerpt shown as a choice.
const LABEL_CHARS: usize = 60;

/// A one-line excerpt of a note body, for a choice or a question.
fn label(body: &str) -> String {
    let line = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > LABEL_CHARS {
        let cut: String = line.chars().take(LABEL_CHARS - 1).collect();
        format!("{cut}\u{2026}")
    } else {
        line
    }
}

/// Make every choice's label unique: two notes whose excerpts match (same
/// opening text) both get their id appended, so the picker and the
/// confirmation that repeats the label never show two identical rows. Ids
/// are unique, so a label that would still clash (a note whose own text
/// reads like another's suffixed label) falls back to the id alone.
fn disambiguate(choices: &mut [(String, String)]) {
    use std::collections::{HashMap, HashSet};
    let mut seen = HashMap::<String, usize>::new();
    for (_, text) in choices.iter() {
        *seen.entry(text.clone()).or_default() += 1;
    }
    let mut used = HashSet::<String>::new();
    for (id, text) in choices.iter_mut() {
        if seen[text.as_str()] > 1 {
            *text = format!("{text} (id {id})");
        }
        if !used.insert(text.clone()) {
            *text = format!("(id {id})");
            used.insert(text.clone());
        }
    }
}

/// A single-select form over `(id, excerpt)` pairs.
fn pick_schema(choices: &[(String, String)]) -> Result<ElicitationSchema, CommandError> {
    let one_of: Vec<Value> = choices
        .iter()
        .map(|(id, text)| json!({ "const": id, "title": text }))
        .collect();
    let Value::Object(schema) = json!({
        "type": "object",
        "properties": {
            "id": { "type": "string", "title": "Note", "oneOf": one_of }
        },
        "required": ["id"],
    }) else {
        unreachable!()
    };
    ElicitationSchema::from_json_schema(schema)
        .map_err(|e| CommandError::internal("note picker schema", e))
}

struct ConfirmNoteDelete;

impl ConfirmNoteDelete {
    /// Question 1 when no `id` was given: which of the user's notes. Returns
    /// the picked id and an excerpt for the confirmation. Read-only until the
    /// last answer: the list is fetched again on every round.
    async fn pick(tool: &mut EnhancedTool) -> Result<(String, String), CommandError> {
        let listed = tool
            .call_read("note_list", json!({ "limit": PICK_LIMIT }))
            .await?;
        let mut choices: Vec<(String, String)> = listed["notes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| Some((n["id"].as_str()?.to_owned(), label(n["body"].as_str()?))))
            .collect();
        if choices.is_empty() {
            return Err(CommandError::NotFound("you have no notes to delete".into()));
        }
        disambiguate(&mut choices);
        let picked = tool
            .elicit_with::<PickNote>("Which note should be deleted?", pick_schema(&choices)?)
            .await?;
        let Elicited::Accepted(PickNote { id }) = picked else {
            return Err(CommandError::PermissionDenied(
                "the user did not pick a note to delete".into(),
            ));
        };
        // An id that is not among the choices (the list changed, or the
        // client sent its own) is shown as is; the command only ever deletes
        // the caller's own notes.
        let shown = choices
            .into_iter()
            .find(|(c, _)| *c == id)
            .map_or_else(|| id.clone(), |(_, text)| format!("\"{text}\""));
        Ok((id, shown))
    }
}

#[async_trait]
impl Enhancer for ConfirmNoteDelete {
    fn tool(&self) -> &'static str {
        "note_delete"
    }

    /// On MCP only, `id` may be left out: a client that can be asked then
    /// picks the note. The CLI and REST API still require it.
    fn input_schema(&self, schema: &mut rmcp::model::JsonObject) {
        if let Some(Value::Array(req)) = schema.get_mut("required") {
            req.retain(|f| f != "id");
        }
        if let Some(d) = schema
            .get_mut("properties")
            .and_then(|p| p.pointer_mut("/id/description"))
        {
            *d = json!(
                "The `id` returned by note_create or note_list. Leave it out to have the user pick the note (clients that support elicitation)."
            );
        }
    }

    async fn run(&self, tool: &mut EnhancedTool) -> Result<Value, CommandError> {
        if tool.can_elicit() {
            // Only an absent or null `id` opens the picker; any other
            // non-string is a malformed call, not a request to choose.
            let given = match tool.input.get("id") {
                None | Some(Value::Null) => None,
                Some(Value::String(id)) => Some(id.clone()),
                Some(_) => {
                    return Err(CommandError::InvalidInput("`id` must be a string".into()));
                }
            };
            let shown = match given {
                Some(id) => id,
                None => {
                    let (id, shown) = Self::pick(tool).await?;
                    tool.input = json!({ "id": id });
                    shown
                }
            };
            let answer = tool
                .elicit::<ConfirmDelete>(&format!("Delete note {shown}? This cannot be undone."))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_are_one_short_line() {
        assert_eq!(label("  buy\n milk  "), "buy milk");
        let long = "x".repeat(200);
        let l = label(&long);
        assert_eq!(l.chars().count(), LABEL_CHARS);
        assert!(l.ends_with('\u{2026}'));
    }

    #[test]
    fn id_is_optional_on_mcp_only() {
        let registry = engine::CommandRegistry::new();
        let base = registry.schema("note_delete").unwrap().input_schema.clone();
        assert_eq!(base["required"], json!(["id"]), "CLI/REST keep it: {base}");
        let Value::Object(mut mcp) = base else {
            panic!("object schema")
        };
        ConfirmNoteDelete.input_schema(&mut mcp);
        let required = mcp.get("required").cloned().unwrap_or(json!([]));
        assert!(
            !required.as_array().unwrap().contains(&json!("id")),
            "{required}"
        );
        assert!(mcp["properties"]["id"]["description"]
            .as_str()
            .unwrap()
            .contains("Leave it out"));
    }

    #[test]
    fn matching_excerpts_get_distinct_labels() {
        let mut c = vec![
            ("a1".to_owned(), "same".to_owned()),
            ("b2".to_owned(), "same".to_owned()),
            ("c3".to_owned(), "other".to_owned()),
        ];
        disambiguate(&mut c);
        assert_eq!(c[0].1, "same (id a1)");
        assert_eq!(c[1].1, "same (id b2)");
        assert_eq!(c[2].1, "other", "a unique label is left alone");

        // A note whose text reads like another's suffixed label.
        let mut c = vec![
            ("a1".to_owned(), "same".to_owned()),
            ("b2".to_owned(), "same".to_owned()),
            ("c3".to_owned(), "same (id a1)".to_owned()),
        ];
        disambiguate(&mut c);
        let labels: std::collections::HashSet<&str> = c.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(labels.len(), 3, "{c:?}");
    }

    #[test]
    fn the_picker_is_a_valid_single_select_form() {
        let s =
            pick_schema(&[("a".into(), "first".into()), ("b".into(), "second".into())]).unwrap();
        let v = serde_json::to_value(s).unwrap();
        assert_eq!(v["properties"]["id"]["oneOf"][1]["const"], "b", "{v}");
        assert_eq!(v["required"][0], "id", "{v}");
    }
}
