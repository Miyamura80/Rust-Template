//! Translation between the engine's command contract and MCP's tool model.
//!
//! - [`to_tool`]: `CommandSchema` -> `Tool` (schemas, annotations from risk).
//! - [`to_result`]: command `Result` -> `CallToolResult`.
//!
//! Tool errors are returned as `isError: true` results, not JSON-RPC errors:
//! MCP clients render protocol errors opaquely, so the model would never read
//! the message. `CommandError` text is first-party by contract (see
//! `engine::error`), so it is safe to pass through.

use engine::{CommandError, CommandSchema, Risk};
use rmcp::model::{CallToolResult, ContentBlock, JsonObject, Tool, ToolAnnotations};
use serde_json::Value;
use std::sync::Arc;

/// JSON Schema object for a tool's `inputSchema`. MCP requires
/// `type: object`; a schema that is not an object becomes an empty object
/// schema (it can then only be called with `{}`).
fn input_schema(schema: &Value) -> JsonObject {
    match schema {
        Value::Object(m) if m.get("type").and_then(Value::as_str) == Some("object") => m.clone(),
        _ => {
            let mut m = JsonObject::new();
            m.insert("type".into(), Value::String("object".into()));
            m
        }
    }
}

/// `outputSchema` only when the output is an object: the spec requires
/// `structuredContent` to be an object, so non-object outputs ship as text.
fn output_schema(schema: &Value) -> Option<JsonObject> {
    match schema {
        Value::Object(m) if m.get("type").and_then(Value::as_str) == Some("object") => {
            Some(m.clone())
        }
        _ => None,
    }
}

/// Human-readable title: `config_show` -> `Config show`.
fn title_of(name: &str) -> String {
    let spaced = name.replace('_', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
        None => spaced,
    }
}

pub(crate) fn annotations(schema: &CommandSchema) -> ToolAnnotations {
    ToolAnnotations::with_title(title_of(&schema.name))
        .read_only(schema.risk == Risk::Read)
        .destructive(schema.risk == Risk::Dangerous)
        .idempotent(!schema.mutating)
}

pub(crate) fn to_tool(schema: &CommandSchema) -> Tool {
    let mut tool = Tool::new(
        schema.name.clone(),
        schema.description.clone(),
        Arc::new(input_schema(&schema.input_schema)),
    )
    .with_title(title_of(&schema.name))
    .with_annotations(annotations(schema));
    if let Some(out) = output_schema(&schema.output_schema) {
        tool = tool.with_raw_output_schema(Arc::new(out));
    }
    tool
}

pub(crate) fn to_result(result: Result<Value, CommandError>) -> CallToolResult {
    match result {
        Ok(v @ Value::Object(_)) => CallToolResult::structured(v),
        Ok(v) => CallToolResult::success(vec![ContentBlock::text(v.to_string())]),
        Err(e) => {
            CallToolResult::error(vec![ContentBlock::text(format!("{}: {e}", e.error_code()))])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::CommandRegistry;
    use serde_json::json;

    #[test]
    fn titles() {
        assert_eq!(title_of("config_show"), "Config show");
        assert_eq!(title_of("ping"), "Ping");
    }

    #[test]
    fn greet_tool_has_object_schemas_and_read_only_hint() {
        let reg = CommandRegistry::new();
        let tool = to_tool(&reg.schema("greet").unwrap());
        assert_eq!(tool.input_schema.get("type"), Some(&json!("object")));
        assert!(tool.output_schema.is_some());
        let ann = tool.annotations.unwrap();
        assert_eq!(ann.read_only_hint, Some(true));
        assert_eq!(ann.destructive_hint, Some(false));
    }

    #[test]
    fn errors_become_is_error_results_with_code() {
        let r = to_result(Err(CommandError::InvalidInput("name is empty".into())));
        assert_eq!(r.is_error, Some(true));
        let text = serde_json::to_string(&r.content).unwrap();
        assert!(text.contains("INVALID_INPUT"), "{text}");
    }

    #[test]
    fn scalar_output_is_text_not_structured() {
        let r = to_result(Ok(json!(42)));
        assert!(r.structured_content.is_none());
        assert_eq!(r.is_error, Some(false));
    }
}
