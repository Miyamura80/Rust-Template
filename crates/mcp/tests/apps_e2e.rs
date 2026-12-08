//! MCP Apps and enhancers over the streamable-HTTP mount (2026-07-28
//! stateless requests, in-process). Mirrors the `_meta.ui` / `ui://`
//! assertions in MCP-Template's `tests/test_mcp_e2e.py`.

use app_mcp::{enhancers::APP_MIME_TYPE, streamable_http, HttpOptions, McpOptions};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use engine::{AppContext, CommandRegistry, Db};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

const NOTES_APP: &str = "ui://appctl/notes";

async fn app() -> Router {
    app_with(McpOptions::default()).await
}

async fn app_with(options: McpOptions) -> Router {
    let caps = AppContext::default().with_db(Db::in_memory().await.unwrap());
    let svc = streamable_http(
        Arc::new(caps),
        Arc::new(CommandRegistry::new()),
        options,
        HttpOptions::default(),
    );
    Router::new().nest_service("/mcp", svc)
}

/// `note_list` as listed and as called, after creating one note.
async fn note_list_views(app: &Router) -> (Value, Value) {
    let list = rpc(app, "tools/list", json!({}), None).await;
    let declared = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "note_list")
        .unwrap()
        .clone();
    rpc(
        app,
        "tools/call",
        json!({ "name": "note_create", "arguments": { "body": "hi" } }),
        Some("note_create"),
    )
    .await;
    let called = rpc(
        app,
        "tools/call",
        json!({ "name": "note_list", "arguments": {} }),
        Some("note_list"),
    )
    .await;
    (declared, called["result"].clone())
}

/// One stateless 2026-07-28 request; returns the JSON-RPC response.
async fn rpc(app: &Router, method: &str, mut params: Value, name: Option<&str>) -> Value {
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "e2e", "version": "0" },
        "io.modelcontextprotocol/clientCapabilities": {}
    });
    let mut b = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", method);
    if let Some(n) = name {
        b = b.header("mcp-name", n);
    }
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let resp = app
        .clone()
        .oneshot(b.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    serde_json::from_str(&text).unwrap_or_else(|_| {
        text.lines()
            .filter_map(|l| l.strip_prefix("data:"))
            .find_map(|d| serde_json::from_str(d.trim()).ok())
            .unwrap_or_else(|| panic!("no JSON-RPC message: {text}"))
    })
}

#[tokio::test]
async fn app_tool_declares_its_ui_resource() {
    let app = app().await;
    let list = rpc(&app, "tools/list", json!({}), None).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    let note_list = tools.iter().find(|t| t["name"] == "note_list").unwrap();
    assert_eq!(note_list["_meta"]["ui"]["resourceUri"], NOTES_APP);
    assert_eq!(note_list["_meta"]["ui/resourceUri"], NOTES_APP);
    let greet = tools.iter().find(|t| t["name"] == "greet").unwrap();
    assert!(
        greet.get("_meta").is_none(),
        "headless tools carry no app: {greet}"
    );
}

#[tokio::test]
async fn ui_resource_is_listed_and_readable() {
    let app = app().await;
    let list = rpc(&app, "resources/list", json!({}), None).await;
    let res = list["result"]["resources"].as_array().unwrap();
    let notes = res.iter().find(|r| r["uri"] == NOTES_APP).unwrap();
    assert_eq!(notes["mimeType"], APP_MIME_TYPE);

    let read = rpc(
        &app,
        "resources/read",
        json!({ "uri": NOTES_APP }),
        Some(NOTES_APP),
    )
    .await;
    let c = &read["result"]["contents"][0];
    assert_eq!(c["mimeType"], APP_MIME_TYPE);
    assert!(c["text"].as_str().unwrap().contains("<html"));

    let missing = rpc(
        &app,
        "resources/read",
        json!({ "uri": "ui://nope" }),
        Some("ui://nope"),
    )
    .await;
    assert!(missing["error"].is_object(), "{missing}");
}

#[tokio::test]
async fn enhanced_call_attaches_the_app_and_keeps_structured_output() {
    let app = app().await;
    let created = rpc(
        &app,
        "tools/call",
        json!({ "name": "note_create", "arguments": { "body": "hello" } }),
        Some("note_create"),
    )
    .await;
    assert_eq!(created["result"]["isError"], false, "{created}");

    let listed = rpc(
        &app,
        "tools/call",
        json!({ "name": "note_list", "arguments": {} }),
        Some("note_list"),
    )
    .await;
    let r = &listed["result"];
    assert_eq!(r["_meta"]["ui"]["resourceUri"], NOTES_APP, "{listed}");
    assert_eq!(r["structuredContent"]["notes"][0]["body"], "hello");
}

#[tokio::test]
async fn delete_runs_headless_without_elicitation() {
    // HTTP has no back-channel, so the confirmation enhancer must not block.
    let app = app().await;
    let created = rpc(
        &app,
        "tools/call",
        json!({ "name": "note_create", "arguments": { "body": "x" } }),
        Some("note_create"),
    )
    .await;
    let id = created["result"]["structuredContent"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let deleted = rpc(
        &app,
        "tools/call",
        json!({ "name": "note_delete", "arguments": { "id": id } }),
        Some("note_delete"),
    )
    .await;
    assert_eq!(
        deleted["result"]["structuredContent"]["deleted"], true,
        "{deleted}"
    );
}

#[tokio::test]
async fn apps_extension_is_advertised() {
    let app = app().await;
    let d = rpc(&app, "server/discover", json!({}), None).await;
    let ext = &d["result"]["capabilities"]["extensions"]["io.modelcontextprotocol/ui"];
    assert_eq!(ext["mimeTypes"][0], APP_MIME_TYPE, "{d}");
    assert!(d["result"]["capabilities"]["resources"].is_object());
}

#[tokio::test]
async fn disable_apps_drops_the_app_but_keeps_the_output() {
    let app = app_with(McpOptions {
        apps: false,
        ..McpOptions::default()
    })
    .await;
    let (declared, called) = note_list_views(&app).await;
    assert!(declared.get("_meta").is_none(), "{declared}");
    assert!(called.get("_meta").is_none(), "{called}");
    assert_eq!(called["structuredContent"]["notes"][0]["body"], "hi");
}

#[tokio::test]
async fn disable_enhancers_serves_every_tool_headless() {
    let app = app_with(McpOptions {
        enhancers: false,
        ..McpOptions::default()
    })
    .await;
    let (declared, called) = note_list_views(&app).await;
    assert!(declared.get("_meta").is_none(), "{declared}");
    assert!(called.get("_meta").is_none(), "{called}");
    assert_eq!(called["isError"], false, "{called}");
}
