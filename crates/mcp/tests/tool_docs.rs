//! The MCP tool reference in `docs/content/docs/tools.mdx` is generated from
//! what `tools/list` serves (descriptions, schemas, annotations, `_meta.ui`).
//! Everything between the BEGIN/END markers is owned by this test.
//!
//! - `make tool_surface_docs_check` (this test): fails on drift.
//! - `make gen_tool_docs` (`UPDATE_TOOL_DOCS=1`): rewrites the section.
//!
//! The only editorial input is [`GROUPS`]. A tool missing from it is a hard
//! error, so a new command can never be silently left out of the docs.

use app_mcp::{McpOptions, McpServer};
use engine::{AppContext, CommandRegistry};
use rmcp::model::Tool;
use rmcp::ServerHandler;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

const BEGIN: &str = "{/* BEGIN generated: make gen_tool_docs */}";
const END: &str = "{/* END generated */}";

/// Section title, then its tools in display order.
const GROUPS: &[(&str, &[&str])] = &[
    ("Notes", &["note_create", "note_list", "note_delete"]),
    ("LLM", &["ask"]),
    (
        "Diagnostics",
        &["ping", "doctor", "config_show", "config_get"],
    ),
    ("Examples", &["greet"]),
];

fn docs_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../docs/content/docs/tools.mdx")
}

fn mcp_tools() -> Vec<Tool> {
    let registry = Arc::new(CommandRegistry::new());
    let server = McpServer::new(
        Arc::new(AppContext::default()),
        registry.clone(),
        McpOptions::default(),
    );
    registry
        .schemas()
        .iter()
        .filter_map(|s| server.get_tool(&s.name))
        .collect()
}

fn type_of(prop: &Value) -> String {
    match &prop["type"] {
        Value::String(t) => t.clone(),
        Value::Array(ts) => ts
            .iter()
            .filter_map(Value::as_str)
            .filter(|t| *t != "null")
            .collect::<Vec<_>>()
            .join(" | "),
        _ => "object".into(),
    }
}

/// Registry text as MDX prose: `{`/`}` would open a JS expression and `<` a
/// JSX tag, so escape them.
fn mdx(s: &str) -> String {
    s.replace('{', "\\{")
        .replace('}', "\\}")
        .replace('<', "&lt;")
}

/// One line of markdown table text: no newlines, no bare pipes.
fn cell(s: &str) -> String {
    mdx(&s.split_whitespace().collect::<Vec<_>>().join(" ")).replace('|', "\\|")
}

fn render_tool(t: &Tool) -> String {
    let mut out = format!("### `{}`\n\n", t.name);
    out += &mdx(t.description.as_deref().unwrap_or_default());
    out += "\n\n";

    let ann = t.annotations.clone().unwrap_or_default();
    let mut hints = Vec::new();
    if ann.read_only_hint == Some(true) {
        hints.push("read-only");
    } else {
        hints.push("writes data");
    }
    if ann.destructive_hint == Some(true) {
        hints.push("destructive");
    }
    if ann.idempotent_hint == Some(true) {
        hints.push("idempotent");
    }
    out += &format!("**Hints:** {}", hints.join(", "));
    if let Some(uri) = t
        .meta
        .as_ref()
        .and_then(|m| m.0.get("ui"))
        .and_then(|ui| ui["resourceUri"].as_str())
    {
        out += &format!(" · **UI:** renders `{uri}`");
    }
    out += "\n\n";

    let props = t.input_schema.get("properties").and_then(Value::as_object);
    let required: Vec<&str> = t
        .input_schema
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    match props.filter(|p| !p.is_empty()) {
        None => out += "No arguments.\n\n",
        Some(props) => {
            out += "| Argument | Type | Required | Description |\n|---|---|---|---|\n";
            // Required first, then by name: `serde_json/preserve_order` is
            // feature-unified on in workspace builds, so map order alone differs
            // between `cargo test -p app-mcp` and `cargo test --workspace`.
            let mut rows: Vec<_> = props.iter().collect();
            rows.sort_by_key(|(name, _)| (!required.contains(&name.as_str()), name.as_str()));
            for (name, p) in rows {
                let req = if required.contains(&name.as_str()) {
                    "yes"
                } else {
                    "no"
                };
                let desc = p["description"].as_str().unwrap_or("");
                out += &format!("| `{name}` | {} | {req} | {} |\n", type_of(p), cell(desc));
            }
            out += "\n";
        }
    }
    out
}

fn render(tools: &[Tool]) -> String {
    let mut out = format!(
        "This server exposes **{} tools** over MCP. Generated from the command \
         registry; descriptions are exactly what an MCP client is told.\n\n",
        tools.len()
    );
    for (title, names) in GROUPS {
        out += &format!("## {title}\n\n");
        for name in *names {
            let tool = tools
                .iter()
                .find(|t| t.name == *name)
                .unwrap_or_else(|| panic!("GROUPS lists {name}, which is not an MCP tool"));
            out += &render_tool(tool);
        }
    }
    out
}

#[test]
fn tool_reference_matches_the_registry() {
    let tools = mcp_tools();
    for t in &tools {
        assert!(
            GROUPS
                .iter()
                .any(|(_, names)| names.contains(&t.name.as_ref())),
            "MCP tool `{}` is missing from GROUPS in {}",
            t.name,
            file!()
        );
    }

    let path = docs_path();
    let page = std::fs::read_to_string(&path).expect("tools.mdx exists");
    let (head, rest) = page.split_once(BEGIN).expect("BEGIN marker");
    let (_, tail) = rest.split_once(END).expect("END marker");
    let expected = format!("{head}{BEGIN}\n\n{}{END}{tail}", render(&tools));

    if std::env::var_os("UPDATE_TOOL_DOCS").is_some() {
        std::fs::write(&path, &expected).unwrap();
    } else {
        assert!(
            page == expected,
            "{} is out of date with the tool registry; run `make gen_tool_docs`",
            path.display()
        );
    }
}
