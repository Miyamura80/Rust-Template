//! Shared helpers for `elicit_rounds.rs`: an in-process `/mcp` app with a
//! fake auth layer, and raw JSON-RPC calls for the notes enhancer.

pub use app_mcp::{streamable_http, HttpOptions, McpOptions};
pub use axum::body::Body;
pub use axum::extract::Request as AxumRequest;
pub use axum::http::{Request, StatusCode};
pub use axum::middleware::{self, Next};
pub use axum::Router;
pub use engine::{AppContext, CommandRegistry, Db, Identity};
pub use http_body_util::BodyExt;
pub use serde_json::{json, Value};
pub use std::sync::Arc;
pub use std::time::Duration;
pub use tower::ServiceExt;

/// Stand-in for the auth middleware: `x-test-user: alice` becomes an
/// `Identity` with both service scopes.
pub async fn fake_auth(mut req: AxumRequest, next: Next) -> axum::response::Response {
    if let Some(user) = req
        .headers()
        .get("x-test-user")
        .and_then(|v| v.to_str().ok())
    {
        let identity = Identity {
            subject: user.to_owned(),
            scopes: vec!["services:read".into(), "services:execute".into()],
        };
        req.extensions_mut().insert(identity);
    }
    next.run(req).await
}

pub async fn app_with(options: McpOptions) -> Router {
    let caps = AppContext::default().with_db(Db::in_memory().await.unwrap());
    let svc = streamable_http(
        Arc::new(caps),
        Arc::new(CommandRegistry::new()),
        options,
        HttpOptions::default(),
    );
    Router::new()
        .nest_service("/mcp", svc)
        .layer(middleware::from_fn(fake_auth))
}

pub async fn app() -> Router {
    app_with(McpOptions::default()).await
}

/// What the client declares on every request.
#[derive(Clone, Copy)]
pub enum Client {
    Elicits,
    Plain,
}

/// One stateless 2026-07-28 request; returns the JSON-RPC response.
pub async fn rpc(
    app: &Router,
    user: &str,
    client: Client,
    method: &str,
    mut params: Value,
) -> Value {
    let caps = match client {
        Client::Elicits => json!({ "elicitation": { "form": {} } }),
        Client::Plain => json!({}),
    };
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "e2e", "version": "0" },
        "io.modelcontextprotocol/clientCapabilities": caps
    });
    let mut b = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", method)
        .header("x-test-user", user);
    if let Some(n) = params["name"].as_str() {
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

pub async fn call(app: &Router, user: &str, client: Client, params: Value) -> Value {
    rpc(app, user, client, "tools/call", params).await
}

pub async fn create_note(app: &Router, user: &str) -> String {
    let r = call(
        app,
        user,
        Client::Plain,
        json!({ "name": "note_create", "arguments": { "body": "x" } }),
    )
    .await;
    r["result"]["structuredContent"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"))
        .to_owned()
}

pub async fn notes_left(app: &Router, user: &str) -> usize {
    let r = call(
        app,
        user,
        Client::Plain,
        json!({ "name": "note_list", "arguments": {} }),
    )
    .await;
    r["result"]["structuredContent"]["notes"]
        .as_array()
        .unwrap()
        .len()
}

/// First round of `note_delete`: returns (question key, requestState).
pub async fn ask_delete(app: &Router, user: &str, id: &str) -> (String, String) {
    let r = call(
        app,
        user,
        Client::Elicits,
        json!({ "name": "note_delete", "arguments": { "id": id } }),
    )
    .await;
    let result = &r["result"];
    assert_eq!(result["resultType"], "input_required", "{r}");
    let requests = result["inputRequests"].as_object().expect("inputRequests");
    assert_eq!(requests.len(), 1, "{r}");
    let (key, req) = requests.iter().next().unwrap();
    assert_eq!(req["method"], "elicitation/create");
    assert_eq!(req["params"]["mode"], "form");
    let message = req["params"]["message"].as_str().unwrap();
    assert!(message.starts_with("Delete note"), "{message}");
    assert_eq!(
        req["params"]["requestedSchema"]["properties"]["confirm"]["type"],
        "boolean"
    );
    let state = result["requestState"].as_str().expect("requestState");
    (key.clone(), state.to_owned())
}

pub fn retry(id: &str, key: &str, state: &str, answer: Value) -> Value {
    json!({
        "name": "note_delete",
        "arguments": { "id": id },
        "inputResponses": { key: answer },
        "requestState": state,
    })
}

pub fn yes() -> Value {
    json!({ "action": "accept", "content": { "confirm": true } })
}
