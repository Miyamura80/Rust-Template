//! API-key auth over REST and `/mcp`, in-process with an in-memory database.

use super::*;
use axum::body::Body;
use axum::http::Request;
use axum::response::Response;
use engine::auth::{ApiKeyStore, NewKey};
use engine::{AppContext, CommandRegistry, Db};
#[cfg(feature = "mcp")]
use serde_json::json;
use serde_json::Value;
use tower::ServiceExt;

/// An auth-enabled app plus one key per scope template.
struct Fixture {
    app: Router,
    standard: String,
    read_only: String,
}

async fn fixture() -> Fixture {
    let db = Db::in_memory().await.unwrap();
    let store = ApiKeyStore::new(&db);
    let mut keys = Vec::new();
    for (user, scope) in [("alice", "standard"), ("bob", "read_only")] {
        let scopes = engine::auth::validate_scopes(&[scope.to_string()]).unwrap();
        let (raw, _) = store
            .create(NewKey {
                user_id: user,
                name: "test",
                scopes: Some(scopes),
                expires_in_days: None,
            })
            .await
            .unwrap();
        keys.push(raw);
    }
    let app = build_app(
        AppState {
            caps: Arc::new(AppContext::default().with_db(db)),
            registry: Arc::new(CommandRegistry::new()),
            auth_required: true,
        },
        &ServeSettings::default(),
    );
    Fixture {
        app,
        read_only: keys.pop().unwrap(),
        standard: keys.pop().unwrap(),
    }
}

fn req(method: &str, uri: &str, key: Option<&str>, body: Option<Value>) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(k) = key {
        b = b.header("x-api-key", k);
    }
    let body = body.map_or(Body::empty(), |v| Body::from(v.to_string()));
    b.body(body).unwrap()
}

async fn body_json(resp: Response) -> Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    if let Ok(v) = serde_json::from_str(&text) {
        return v;
    }
    // SSE framing from the MCP mount: first `data:` line holding JSON.
    text.lines()
        .filter_map(|l| l.strip_prefix("data:"))
        .find_map(|d| serde_json::from_str(d.trim()).ok())
        .unwrap_or_else(|| panic!("no JSON in body: {text}"))
}

#[tokio::test]
async fn missing_or_bad_key_is_401_with_challenge() {
    let f = fixture().await;
    for key in [None, Some("sk_nope"), Some("not-a-key")] {
        let resp = f
            .app
            .clone()
            .oneshot(req("GET", "/api/v1/commands", key, None))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "key={key:?}");
        assert_eq!(resp.headers()["www-authenticate"], "Bearer");
        assert_eq!(body_json(resp).await["error"]["code"], "UNAUTHORIZED");
    }
}

#[tokio::test]
async fn public_routes_stay_open() {
    let f = fixture().await;
    for uri in ["/healthz", "/api/v1/config"] {
        let resp = f
            .app
            .clone()
            .oneshot(req("GET", uri, None, None))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
    }
}

#[tokio::test]
async fn bearer_header_is_accepted() {
    let f = fixture().await;
    let r = Request::builder()
        .uri("/api/v1/commands")
        .header("authorization", format!("Bearer {}", f.read_only))
        .body(Body::empty())
        .unwrap();
    assert_eq!(f.app.oneshot(r).await.unwrap().status(), StatusCode::OK);
}

#[tokio::test]
async fn read_only_key_cannot_run_mutating_commands() {
    let f = fixture().await;
    let resp = f
        .app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/commands/note_create")
                .header("x-api-key", &f.read_only)
                .header("idempotency-key", "k1")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"body":"x"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(body_json(resp).await["error"]["code"], "PERMISSION_DENIED");

    let ok = f
        .app
        .oneshot(req(
            "POST",
            "/api/v1/commands/note_list",
            Some(&f.read_only),
            None,
        ))
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
}

#[tokio::test]
async fn notes_are_scoped_to_the_key_owner() {
    let f = fixture().await;
    let create = Request::builder()
        .method("POST")
        .uri("/api/v1/commands/note_create")
        .header("x-api-key", &f.standard)
        .header("idempotency-key", "k1")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"body":"alice's"}"#))
        .unwrap();
    assert_eq!(
        f.app.clone().oneshot(create).await.unwrap().status(),
        StatusCode::OK
    );

    let list = |key: String| req("POST", "/api/v1/commands/note_list", Some(&key), None);
    let alice = body_json(
        f.app
            .clone()
            .oneshot(list(f.standard.clone()))
            .await
            .unwrap(),
    )
    .await;
    let bob = body_json(f.app.oneshot(list(f.read_only.clone())).await.unwrap()).await;
    assert_eq!(alice["notes"].as_array().unwrap().len(), 1, "{alice}");
    assert_eq!(bob["notes"].as_array().unwrap().len(), 0, "{bob}");
}

#[cfg(feature = "mcp")]
fn mcp_call(key: Option<&str>, tool: &str, args: Value) -> Request<Body> {
    let body = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {
            "name": tool, "arguments": args,
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": { "name": "t", "version": "0" },
                "io.modelcontextprotocol/clientCapabilities": {}
            }
        }
    });
    let mut b = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", "tools/call")
        .header("mcp-name", tool);
    if let Some(k) = key {
        b = b.header("authorization", format!("Bearer {k}"));
    }
    b.body(Body::from(body.to_string())).unwrap()
}

#[cfg(feature = "mcp")]
#[tokio::test]
async fn mcp_requires_a_key_and_enforces_scopes() {
    let f = fixture().await;
    let resp = f
        .app
        .clone()
        .oneshot(mcp_call(None, "note_list", json!({})))
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let denied = f
        .app
        .clone()
        .oneshot(mcp_call(
            Some(&f.read_only),
            "note_create",
            json!({"body": "x"}),
        ))
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::OK);
    let body = body_json(denied).await;
    assert_eq!(body["result"]["isError"], true, "{body}");
    assert!(body.to_string().contains("PERMISSION_DENIED"), "{body}");

    let created = f
        .app
        .clone()
        .oneshot(mcp_call(
            Some(&f.standard),
            "note_create",
            json!({"body": "via mcp"}),
        ))
        .await
        .unwrap();
    assert_eq!(body_json(created).await["result"]["isError"], false);

    // The MCP identity reaches the command: alice sees her note, bob does not.
    for (key, n) in [(&f.standard, 1), (&f.read_only, 0)] {
        let listed = f
            .app
            .clone()
            .oneshot(mcp_call(Some(key), "note_list", json!({})))
            .await
            .unwrap();
        let body = body_json(listed).await;
        let notes = body["result"]["structuredContent"]["notes"]
            .as_array()
            .unwrap();
        assert_eq!(notes.len(), n, "{body}");
    }
}

/// A replay never runs the command, so it must still check scopes: a
/// read-only key of the same owner must not read a cached write.
#[tokio::test]
async fn idempotent_replay_rechecks_scope() {
    let db = Db::in_memory().await.unwrap();
    let store = ApiKeyStore::new(&db);
    let mut keys = Vec::new();
    for scope in ["standard", "read_only"] {
        let scopes = engine::auth::validate_scopes(&[scope.to_string()]).unwrap();
        let (raw, _) = store
            .create(NewKey {
                user_id: "alice",
                name: scope,
                scopes: Some(scopes),
                expires_in_days: None,
            })
            .await
            .unwrap();
        keys.push(raw);
    }
    let app = build_app(
        AppState {
            caps: Arc::new(AppContext::default().with_db(db)),
            registry: Arc::new(CommandRegistry::new()),
            auth_required: true,
        },
        &ServeSettings::default(),
    );
    let call = |key: &str| {
        let mut r = req(
            "POST",
            "/api/v1/commands/note_create",
            Some(key),
            Some(serde_json::from_str(r#"{"body":"secret"}"#).unwrap()),
        );
        r.headers_mut()
            .insert("idempotency-key", "replay-scope-0001".parse().unwrap());
        r
    };
    let first = app.clone().oneshot(call(&keys[0])).await.unwrap();
    assert_eq!(first.status(), 200);
    let replay = app.oneshot(call(&keys[1])).await.unwrap();
    assert_eq!(replay.status(), 403);
    assert!(replay.headers().get("idempotent-replayed").is_none());
}
