//! End-to-end MCP over the streamable-HTTP mount, driven in-process through
//! axum (no socket). Mirrors MCP-Template's `tests/test_mcp_e2e.py` and
//! `tests/test_mcp_protocol_eras.py`: a handshake-era session
//! (`initialize` -> `tools/list` -> `tools/call`) and a 2026-07-28 stateless
//! request with no `initialize` at all.

use app_mcp::{streamable_http, HttpOptions, McpOptions};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use engine::{AppContext, CommandRegistry};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

fn app() -> Router {
    let svc = streamable_http(
        Arc::new(AppContext::default()),
        Arc::new(CommandRegistry::new()),
        McpOptions::default(),
        HttpOptions::default(),
    );
    Router::new().nest_service("/mcp", svc)
}

/// The body of a JSON or SSE response, as the first JSON-RPC message in it.
async fn rpc_body(resp: axum::response::Response) -> Value {
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    if let Ok(v) = serde_json::from_str::<Value>(&text) {
        return v;
    }
    text.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .map(str::trim)
        .filter(|d| !d.is_empty())
        .find_map(|d| serde_json::from_str::<Value>(d).ok())
        .unwrap_or_else(|| panic!("no JSON-RPC message in response: {text}"))
}

fn post(uri: &str, body: Value, headers: &[(&str, &str)]) -> Request<Body> {
    let mut b = Request::builder()
        .method("POST")
        .uri(uri)
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

/// Run the legacy handshake; returns the session id.
async fn initialize(app: &Router) -> String {
    let resp = app
        .clone()
        .oneshot(post(
            "/mcp",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": {
                    "protocolVersion": "2025-11-25",
                    "capabilities": {},
                    "clientInfo": { "name": "e2e", "version": "0" }
                }
            }),
            &[],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let session = resp.headers()["mcp-session-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let init = rpc_body(resp).await;
    assert_eq!(init["result"]["serverInfo"]["name"], "appctl");
    assert!(init["result"]["capabilities"]["tools"].is_object());

    let resp = app
        .clone()
        .oneshot(post(
            "/mcp",
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            &[
                ("mcp-session-id", &session),
                ("mcp-protocol-version", "2025-11-25"),
            ],
        ))
        .await
        .unwrap();
    assert!(resp.status().is_success(), "initialized: {}", resp.status());
    session
}

async fn session_rpc(app: &Router, session: &str, id: u64, method: &str, params: Value) -> Value {
    let resp = app
        .clone()
        .oneshot(post(
            "/mcp",
            json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
            &[
                ("mcp-session-id", session),
                ("mcp-protocol-version", "2025-11-25"),
            ],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    rpc_body(resp).await
}

#[tokio::test]
async fn handshake_session_lists_and_calls_tools() {
    let app = app();
    let session = initialize(&app).await;

    let list = session_rpc(&app, &session, 2, "tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    assert!(names.contains(&"greet"), "{names:?}");
    assert!(names.contains(&"doctor"), "{names:?}");
    // CLI-only commands never reach MCP.
    assert!(!names.contains(&"config_set"), "{names:?}");
    let greet = tools.iter().find(|t| t["name"] == "greet").unwrap();
    assert_eq!(greet["inputSchema"]["type"], "object");
    assert_eq!(greet["outputSchema"]["type"], "object");
    assert_eq!(greet["annotations"]["readOnlyHint"], true);

    let call = session_rpc(
        &app,
        &session,
        3,
        "tools/call",
        json!({ "name": "greet", "arguments": { "name": "Ada", "shout": true } }),
    )
    .await;
    assert_eq!(call["result"]["isError"], false);
    assert_eq!(
        call["result"]["structuredContent"]["message"],
        "HELLO, ADA!"
    );
}

#[tokio::test]
async fn tool_errors_are_in_band_for_the_model() {
    let app = app();
    let session = initialize(&app).await;
    let call = session_rpc(
        &app,
        &session,
        2,
        "tools/call",
        json!({ "name": "greet", "arguments": { "name": " " } }),
    )
    .await;
    assert_eq!(call["result"]["isError"], true);
    let text = call["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.starts_with("INVALID_INPUT"), "{text}");
}

#[tokio::test]
async fn unknown_or_cli_only_tool_is_a_protocol_error() {
    let app = app();
    let session = initialize(&app).await;
    for (id, name) in [(2, "nope"), (3, "config_set")] {
        let call = session_rpc(
            &app,
            &session,
            id,
            "tools/call",
            json!({ "name": name, "arguments": { "key": "a", "value": "b" } }),
        )
        .await;
        assert!(call["error"].is_object(), "{name}: {call}");
    }
}

#[tokio::test]
async fn stateless_2026_07_28_request_needs_no_initialize() {
    let resp = app()
        .oneshot(post(
            "/mcp",
            json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {
                    "name": "greet",
                    "arguments": { "name": "Grace" },
                    "_meta": {
                        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                        "io.modelcontextprotocol/clientInfo": { "name": "e2e", "version": "0" },
                        "io.modelcontextprotocol/clientCapabilities": {}
                    }
                }
            }),
            &[
                ("mcp-protocol-version", "2026-07-28"),
                ("mcp-method", "tools/call"),
                ("mcp-name", "greet"),
            ],
        ))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = rpc_body(resp).await;
    assert_eq!(
        body["result"]["structuredContent"]["message"], "Hello, Grace!",
        "{body}"
    );
}

#[tokio::test]
async fn foreign_host_header_is_rejected() {
    let req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("host", "evil.example")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(Body::from(
            json!({"jsonrpc":"2.0","id":1,"method":"ping"}).to_string(),
        ))
        .unwrap();
    let resp = app().oneshot(req).await.unwrap();
    assert!(resp.status().is_client_error(), "{}", resp.status());
}

/// `tools/list` names over a fresh session at `uri`.
async fn tool_names(uri: &str) -> Vec<Value> {
    let app = app();
    let session = initialize(&app).await;
    let resp = app
        .clone()
        .oneshot(post(
            uri,
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }),
            &[
                ("mcp-session-id", &session),
                ("mcp-protocol-version", "2025-11-25"),
            ],
        ))
        .await
        .unwrap();
    rpc_body(resp).await["result"]["tools"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn dangerous_tools_are_flagged_and_filterable() {
    let all = tool_names("/mcp").await;
    let delete = all
        .iter()
        .find(|t| t["name"] == "note_delete")
        .expect("note_delete listed by default");
    assert_eq!(delete["annotations"]["destructiveHint"], true);
    let create = all.iter().find(|t| t["name"] == "note_create").unwrap();
    assert_eq!(create["annotations"]["readOnlyHint"], false);
    assert_eq!(create["annotations"]["idempotentHint"], false);

    let safe = tool_names("/mcp?dangerous_tools=false").await;
    assert!(safe.iter().all(|t| t["name"] != "note_delete"));
    assert!(safe.iter().any(|t| t["name"] == "note_create"));
}
