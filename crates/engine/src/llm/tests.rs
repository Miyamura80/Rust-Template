//! LLM client against a local mock server: wire shapes, retries, fallback.

use super::*;
use axum::{extract::State, http::HeaderMap, http::StatusCode, routing::post, Json, Router};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    headers: HeaderMap,
    body: Value,
}

#[derive(Clone, Default)]
struct Mock {
    replies: Arc<Mutex<Vec<(u16, Value)>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

async fn handle(
    State(m): State<Mock>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    m.seen.lock().unwrap().push(Seen {
        path: uri.path().into(),
        headers,
        body,
    });
    let (status, reply) = m.replies.lock().unwrap().remove(0);
    (StatusCode::from_u16(status).unwrap(), Json(reply))
}

/// Serve scripted replies in order; returns the base URL.
async fn serve(replies: Vec<(u16, Value)>) -> (String, Mock) {
    let mock = Mock::default();
    *mock.replies.lock().unwrap() = replies;
    let app = Router::new()
        .route("/{*path}", post(handle))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), mock)
}

fn chat_ok(text: &str) -> (u16, Value) {
    (
        200,
        json!({ "choices": [{ "message": { "content": text } }] }),
    )
}

fn quick_retry(n: u32) -> RetryPolicy {
    RetryPolicy {
        max_attempts: n,
        min_wait: Duration::from_millis(1),
        max_wait: Duration::from_millis(2),
    }
}

#[test]
fn parses_provider_model_strings() {
    assert_eq!(
        Provider::parse("gemini/gemini-3-flash-preview").unwrap(),
        (Provider::Gemini, "gemini-3-flash-preview")
    );
    assert_eq!(
        Provider::parse("claude-opus-5-5").unwrap(),
        (Provider::Anthropic, "claude-opus-5-5")
    );
    for bad in ["gpt", "nope/x", "openai/"] {
        assert!(
            matches!(Provider::parse(bad), Err(LlmError::UnknownModel(_))),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn anthropic_request_and_response_shape() {
    let (url, mock) = serve(vec![(
        200,
        json!({
            "stop_reason": "end_turn",
            "content": [{ "type": "text", "text": "Paris" }]
        }),
    )])
    .await;
    let llm = LlmClient::new("anthropic/claude-opus-5-5")
        .with_key(Provider::Anthropic, "k-ant")
        .with_base_url(Provider::Anthropic, url);
    let mut req = LlmRequest::new("Capital of France?").with_system("Be terse.");
    req.temperature = Some(0.2);
    let out = llm.complete(req).await.unwrap();
    assert_eq!(out.text, "Paris");
    assert_eq!(out.model, "anthropic/claude-opus-5-5");

    let s = mock.seen.lock().unwrap()[0].clone();
    assert_eq!(s.path, "/messages");
    assert_eq!(s.headers["x-api-key"], "k-ant");
    assert_eq!(s.headers["anthropic-version"], "2026-10-21");
    assert_eq!(s.body["model"], "claude-opus-5-5");
    assert_eq!(s.body["system"], "Be terse.");
    assert_eq!(s.body["messages"][0]["content"], "Capital of France?");
    assert!(
        s.body.get("temperature").is_none(),
        "current Claude models reject it"
    );
}

#[tokio::test]
async fn openai_compatible_request_shape() {
    let (url, mock) = serve(vec![chat_ok("hi")]).await;
    let llm = LlmClient::new("gemini/gemini-3-flash-preview")
        .with_key(Provider::Gemini, "k-gem")
        .with_base_url(Provider::Gemini, url);
    let mut req = LlmRequest::new("hello").with_system("sys");
    req.temperature = Some(0.5);
    assert_eq!(llm.complete(req).await.unwrap().text, "hi");

    let s = mock.seen.lock().unwrap()[0].clone();
    assert_eq!(s.path, "/chat/completions");
    assert_eq!(s.headers["authorization"], "Bearer k-gem");
    assert_eq!(
        s.body["messages"][0],
        json!({ "role": "system", "content": "sys" })
    );
    assert_eq!(s.body["messages"][1]["content"], "hello");
    assert_eq!(s.body["temperature"], 0.5);
}

#[tokio::test]
async fn transient_errors_are_retried() {
    let busy = (503, json!({ "error": { "message": "busy" } }));
    let (url, mock) = serve(vec![busy.clone(), busy, chat_ok("ok")]).await;
    let llm = LlmClient::new("openai/gpt-x")
        .with_key(Provider::OpenAi, "k")
        .with_base_url(Provider::OpenAi, url)
        .with_retry(quick_retry(3));
    assert_eq!(llm.complete(LlmRequest::new("q")).await.unwrap().text, "ok");
    assert_eq!(mock.seen.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn exhausted_primary_falls_back_to_the_other_model() {
    let down = (500, json!({ "error": { "message": "down" } }));
    let (url, _) = serve(vec![down.clone(), down]).await;
    let (fb_url, _) = serve(vec![(
        200,
        json!({ "stop_reason": "end_turn", "content": [{ "type": "text", "text": "rescued" }] }),
    )])
    .await;
    let llm = LlmClient::new("openai/gpt-x")
        .with_key(Provider::OpenAi, "k")
        .with_key(Provider::Anthropic, "k2")
        .with_base_url(Provider::OpenAi, url)
        .with_base_url(Provider::Anthropic, fb_url)
        .with_fallback("anthropic/claude-haiku-5-5")
        .with_retry(quick_retry(2));
    let out = llm.complete(LlmRequest::new("q")).await.unwrap();
    assert_eq!(out.text, "rescued");
    assert_eq!(out.model, "anthropic/claude-haiku-5-5");
}

#[tokio::test]
async fn bad_request_and_refusal_do_not_fall_back() {
    let (url, _) = serve(vec![
        (400, json!({ "error": { "message": "bad max_tokens" } })),
        (
            200,
            json!({ "stop_reason": "refusal", "stop_details": { "category": "cyber" }, "content": [] }),
        ),
    ])
    .await;
    let llm = LlmClient::new("anthropic/claude-opus-5-5")
        .with_key(Provider::Anthropic, "k")
        .with_base_url(Provider::Anthropic, url)
        .with_fallback("openai/never-called");
    let e = llm.complete(LlmRequest::new("q")).await.unwrap_err();
    assert!(matches!(e, LlmError::Http { status: 400, .. }), "{e}");
    let e = llm.complete(LlmRequest::new("q")).await.unwrap_err();
    assert_eq!(e, LlmError::Refusal(Some("cyber".into())));
}

#[tokio::test]
async fn missing_key_names_the_env_var() {
    let llm = LlmClient::new("groq/llama");
    let e = llm.complete(LlmRequest::new("q")).await.unwrap_err();
    assert!(e.to_string().contains("APP__GROQ_API_KEY"), "{e}");
    let ce: crate::CommandError = e.into();
    assert_eq!(ce.error_code(), crate::ErrorCode::DependencyMissing);
}

#[test]
fn errors_map_to_command_codes() {
    use crate::ErrorCode as C;
    let code = |e: LlmError| crate::CommandError::from(e).error_code();
    assert_eq!(code(LlmError::Refusal(None)), C::InvalidInput);
    assert_eq!(code(LlmError::Timeout), C::Timeout);
    let http = |status| LlmError::Http {
        provider: "openai",
        status,
        message: String::new(),
    };
    assert_eq!(code(http(401)), C::DependencyMissing);
    assert_eq!(code(http(429)), C::NetworkError);
}

#[test]
fn provider_and_transport_text_never_reaches_the_caller() {
    let leaky = |status| LlmError::Http {
        provider: "openai",
        status,
        message: "secret upstream detail".into(),
    };
    for e in [
        leaky(400),
        leaky(500),
        LlmError::Network("dns error for internal-proxy.corp".into()),
    ] {
        let text = crate::CommandError::from(e).to_string();
        assert!(!text.contains("secret") && !text.contains("corp"), "{text}");
    }
}

#[tokio::test]
async fn fake_llm_scripts_and_records() {
    let fake = FakeLlm::new()
        .answer(Ok("first"))
        .answer(Err(LlmError::Timeout));
    assert_eq!(
        fake.complete(LlmRequest::new("a")).await.unwrap().text,
        "first"
    );
    assert_eq!(
        fake.complete(LlmRequest::new("b")).await,
        Err(LlmError::Timeout)
    );
    assert_eq!(
        fake.complete(LlmRequest::new("c")).await.unwrap().text,
        "echo: c"
    );
    assert_eq!(fake.requests().len(), 3);
}

#[tokio::test]
async fn non_json_error_bodies_keep_the_status_and_are_retried() {
    let hits = Arc::new(Mutex::new(0u32));
    let h = hits.clone();
    let app = Router::new().route(
        "/{*path}",
        post(move || {
            let h = h.clone();
            async move {
                let mut n = h.lock().unwrap();
                *n += 1;
                if *n == 1 {
                    (
                        StatusCode::BAD_GATEWAY,
                        "<html>bad gateway</html>".to_string(),
                    )
                } else {
                    (StatusCode::OK, chat_ok("ok").1.to_string())
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let llm = LlmClient::new("openai/gpt-x")
        .with_key(Provider::OpenAi, "k")
        .with_base_url(Provider::OpenAi, format!("http://{addr}"))
        .with_retry(quick_retry(2));
    assert_eq!(llm.complete(LlmRequest::new("q")).await.unwrap().text, "ok");
    assert_eq!(*hits.lock().unwrap(), 2);
}

#[test]
fn refusal_category_is_not_echoed_to_the_caller() {
    let ce: crate::CommandError = LlmError::Refusal(Some("cyber".into())).into();
    assert!(!ce.to_string().contains("cyber"), "{ce}");
}
