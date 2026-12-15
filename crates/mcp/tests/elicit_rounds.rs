//! Elicitation over the streamable-HTTP mount with the 2026-07-28 multi
//! round-trip pattern (MRTR): `note_delete` answers `input_required` with a
//! form and a sealed `requestState`; the client retries with
//! `inputResponses` and the echoed state. In-process through axum, stateless
//! requests, raw JSON so the wire shapes are asserted.

mod elicit_support;

use elicit_support::*;

#[tokio::test]
async fn input_required_round_trip_deletes_after_confirmation() {
    let app = app().await;
    let id = create_note(&app, "alice").await;
    let (key, state) = ask_delete(&app, "alice", &id).await;
    // Nothing ran in the first round.
    assert_eq!(notes_left(&app, "alice").await, 1);

    let r = call(
        &app,
        "alice",
        Client::Elicits,
        retry(&id, &key, &state, yes()),
    )
    .await;
    assert_eq!(r["result"]["isError"], false, "{r}");
    assert_eq!(r["result"]["structuredContent"]["deleted"], true, "{r}");
    assert_ne!(r["result"]["resultType"], "input_required");
    assert_eq!(notes_left(&app, "alice").await, 0);
}

#[tokio::test]
async fn declined_cancelled_or_unticked_answers_do_not_delete() {
    let app = app().await;
    for answer in [
        json!({ "action": "decline" }),
        json!({ "action": "cancel" }),
        json!({ "action": "accept", "content": { "confirm": false } }),
        json!({ "action": "accept" }),
    ] {
        let id = create_note(&app, "alice").await;
        let (key, state) = ask_delete(&app, "alice", &id).await;
        let r = call(
            &app,
            "alice",
            Client::Elicits,
            retry(&id, &key, &state, answer.clone()),
        )
        .await;
        assert_eq!(r["result"]["isError"], true, "{answer}: {r}");
        assert!(r.to_string().contains("PERMISSION_DENIED"), "{r}");
    }
    assert_eq!(notes_left(&app, "alice").await, 4);
}

#[tokio::test]
async fn missing_or_malformed_answer_asks_again() {
    let app = app().await;
    let id = create_note(&app, "alice").await;
    let (key, state) = ask_delete(&app, "alice", &id).await;
    for params in [
        // Answer under a key that was never asked.
        retry(&id, "q7", &state, yes()),
        // Not an ElicitResult.
        retry(&id, &key, &state, json!({ "confirm": true })),
        // Accepted, but the content does not fit the form.
        retry(
            &id,
            &key,
            &state,
            json!({ "action": "accept", "content": { "confirm": "yes" } }),
        ),
    ] {
        let r = call(&app, "alice", Client::Elicits, params).await;
        assert_eq!(r["result"]["resultType"], "input_required", "{r}");
    }
    assert_eq!(notes_left(&app, "alice").await, 1);
}

#[tokio::test]
async fn answers_without_a_request_state_cannot_skip_the_question() {
    let app = app().await;
    let id = create_note(&app, "alice").await;
    let r = call(
        &app,
        "alice",
        Client::Elicits,
        json!({
            "name": "note_delete",
            "arguments": { "id": id },
            "inputResponses": { "q0": yes() },
        }),
    )
    .await;
    assert_eq!(r["result"]["resultType"], "input_required", "{r}");
    assert_eq!(notes_left(&app, "alice").await, 1);
}

/// A rejected state is a JSON-RPC error with one generic message.
fn assert_bad_state(r: &Value) {
    assert!(r["error"].is_object(), "{r}");
    assert!(
        r["error"]["message"]
            .as_str()
            .unwrap()
            .contains("requestState"),
        "{r}"
    );
}

#[tokio::test]
async fn tampered_foreign_or_rebound_state_is_rejected() {
    let app = app().await;
    let id = create_note(&app, "alice").await;
    let other = create_note(&app, "alice").await;
    let (key, state) = ask_delete(&app, "alice", &id).await;

    // Flip one character of the tag.
    let mut chars: Vec<char> = state.chars().collect();
    let i = chars.len() - 2;
    chars[i] = if chars[i] == 'A' { 'B' } else { 'A' };
    let tampered: String = chars.into_iter().collect();
    assert_bad_state(
        &call(
            &app,
            "alice",
            Client::Elicits,
            retry(&id, &key, &tampered, yes()),
        )
        .await,
    );
    assert_bad_state(
        &call(
            &app,
            "alice",
            Client::Elicits,
            retry(&id, &key, "forged", yes()),
        )
        .await,
    );

    // The same state on different arguments (another note).
    assert_bad_state(
        &call(
            &app,
            "alice",
            Client::Elicits,
            retry(&other, &key, &state, yes()),
        )
        .await,
    );

    // The same state presented by another principal.
    assert_bad_state(
        &call(
            &app,
            "bob",
            Client::Elicits,
            retry(&id, &key, &state, yes()),
        )
        .await,
    );

    // A state from another server process (different key).
    let elsewhere = app_with(McpOptions::default()).await;
    assert_bad_state(
        &call(
            &elsewhere,
            "alice",
            Client::Elicits,
            retry(&id, &key, &state, yes()),
        )
        .await,
    );

    // A rejected state is rejected even when the client no longer declares
    // elicitation (it cannot downgrade to the headless path with it).
    assert_bad_state(
        &call(
            &app,
            "alice",
            Client::Plain,
            retry(&id, &key, &tampered, yes()),
        )
        .await,
    );

    assert_eq!(notes_left(&app, "alice").await, 2);
}

#[tokio::test]
async fn stale_state_is_rejected() {
    let app = app_with(McpOptions {
        request_state_ttl: Duration::from_millis(50),
        ..McpOptions::default()
    })
    .await;
    let id = create_note(&app, "alice").await;
    let (key, state) = ask_delete(&app, "alice", &id).await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_bad_state(
        &call(
            &app,
            "alice",
            Client::Elicits,
            retry(&id, &key, &state, yes()),
        )
        .await,
    );
    assert_eq!(notes_left(&app, "alice").await, 1);
}

#[tokio::test]
async fn a_shared_key_lets_another_replica_finish_the_call() {
    let key = b"0123456789abcdef0123456789abcdef".to_vec();
    let options = || McpOptions {
        request_state_key: Some(key.clone()),
        ..McpOptions::default()
    };
    let a = app_with(options()).await;
    let id = create_note(&a, "alice").await;
    let (q, state) = ask_delete(&a, "alice", &id).await;
    // `b` has its own (empty) database, so the note is not found there, but
    // the state verifies: the command ran and reported NOT_FOUND.
    let b = app_with(options()).await;
    let r = call(&b, "alice", Client::Elicits, retry(&id, &q, &state, yes())).await;
    assert!(r["error"].is_null(), "{r}");
    assert!(r.to_string().contains("NOT_FOUND"), "{r}");
}

#[tokio::test]
async fn mutating_command_runs_exactly_once_across_replayed_retries() {
    let app = app().await;
    let id = create_note(&app, "alice").await;
    let (key, state) = ask_delete(&app, "alice", &id).await;
    let params = retry(&id, &key, &state, yes());

    // The same final retry sent three times at once.
    let (a, b, c) = tokio::join!(
        call(&app, "alice", Client::Elicits, params.clone()),
        call(&app, "alice", Client::Elicits, params.clone()),
        call(&app, "alice", Client::Elicits, params.clone()),
    );
    let results = [a, b, c];
    let deleted = results
        .iter()
        .filter(|r| r["result"]["structuredContent"]["deleted"] == true)
        .count();
    assert_eq!(deleted, 1, "{results:?}");
    // The others were stopped by the single-use claim (CONFLICT), not by the
    // command finding nothing to delete (NOT_FOUND): it never ran again.
    let losers: Vec<_> = results
        .iter()
        .filter(|r| r["result"]["isError"] == true)
        .collect();
    assert_eq!(losers.len(), 2, "{results:?}");
    for r in losers {
        let text = r.to_string();
        assert!(text.contains("CONFLICT"), "{text}");
        assert!(!text.contains("NOT_FOUND"), "{text}");
    }

    // A later replay is refused the same way.
    let r = call(&app, "alice", Client::Elicits, params).await;
    assert_eq!(r["result"]["isError"], true, "{r}");
    assert!(r.to_string().contains("CONFLICT"), "{r}");
    assert_eq!(notes_left(&app, "alice").await, 0);
}

#[tokio::test]
async fn a_state_replayed_without_the_elicitation_capability_is_rejected() {
    let app = app().await;
    let id = create_note(&app, "alice").await;
    let (key, state) = ask_delete(&app, "alice", &id).await;
    // Declined, then the same state sent by a client that no longer
    // declares elicitation: it must not fall back to a headless delete.
    let no = json!({ "action": "decline" });
    let r = call(&app, "alice", Client::Plain, retry(&id, &key, &state, no)).await;
    assert!(r["error"].is_object(), "{r}");
    assert_eq!(notes_left(&app, "alice").await, 1);

    // And after a confirmed delete, the same replay cannot run it again.
    let id2 = create_note(&app, "alice").await;
    let (key2, state2) = ask_delete(&app, "alice", &id2).await;
    let ok = call(
        &app,
        "alice",
        Client::Elicits,
        retry(&id2, &key2, &state2, yes()),
    )
    .await;
    assert_eq!(ok["result"]["structuredContent"]["deleted"], true, "{ok}");
    let replay = call(
        &app,
        "alice",
        Client::Plain,
        retry(&id2, &key2, &state2, yes()),
    )
    .await;
    assert!(replay["error"].is_object(), "{replay}");
}

#[tokio::test]
async fn a_consumed_flow_cannot_be_resumed_by_a_newer_state() {
    let app = app().await;
    let id = create_note(&app, "alice").await;
    let (key, state) = ask_delete(&app, "alice", &id).await;
    let ok = call(
        &app,
        "alice",
        Client::Elicits,
        retry(&id, &key, &state, yes()),
    )
    .await;
    assert_eq!(ok["result"]["structuredContent"]["deleted"], true, "{ok}");

    // Resend the original state without an answer: the server asks again
    // with a newer state of the same flow. Answering that one must not run
    // the command a second time.
    let again = call(
        &app,
        "alice",
        Client::Elicits,
        json!({ "name": "note_delete", "arguments": { "id": id }, "requestState": state }),
    )
    .await;
    assert_eq!(again["result"]["resultType"], "input_required", "{again}");
    let req = again["result"]["inputRequests"].as_object().unwrap();
    let k = req.keys().next().unwrap().clone();
    let newer = again["result"]["requestState"].as_str().unwrap().to_owned();
    let r = call(
        &app,
        "alice",
        Client::Elicits,
        retry(&id, &k, &newer, yes()),
    )
    .await;
    assert!(r.to_string().contains("CONFLICT"), "{r}");
}

#[tokio::test]
async fn client_without_elicitation_runs_headless() {
    let app = app().await;
    let id = create_note(&app, "alice").await;
    let r = call(
        &app,
        "alice",
        Client::Plain,
        json!({ "name": "note_delete", "arguments": { "id": id } }),
    )
    .await;
    assert_eq!(r["result"]["structuredContent"]["deleted"], true, "{r}");
}

#[tokio::test]
async fn handshake_session_over_http_still_cannot_be_asked() {
    // Unchanged behaviour: a 2025-11-25 session over the JSON-response mount
    // has no back-channel, so the delete runs headless even though the
    // client declared elicitation.
    let app = app().await;
    let send = |body: Value, session: Option<String>| {
        let app = app.clone();
        async move {
            let mut b = Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("host", "localhost")
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header("x-test-user", "alice");
            if let Some(s) = &session {
                b = b
                    .header("mcp-session-id", s)
                    .header("mcp-protocol-version", "2025-11-25");
            }
            app.oneshot(b.body(Body::from(body.to_string())).unwrap())
                .await
                .unwrap()
        }
    };
    let resp = send(
        json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": { "elicitation": {} },
                "clientInfo": { "name": "e2e", "version": "0" }
            }
        }),
        None,
    )
    .await;
    let session = resp.headers()["mcp-session-id"]
        .to_str()
        .unwrap()
        .to_owned();
    send(
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        Some(session.clone()),
    )
    .await;
    let id = create_note(&app, "alice").await;

    // A 2026-07-28 state replayed inside this handshake session (with a
    // decline) is rejected, not run headless.
    let (key, state) = ask_delete(&app, "alice", &id).await;
    let resp = send(
        json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {
                "name": "note_delete", "arguments": { "id": id },
                "requestState": state,
                "inputResponses": { key: { "action": "decline" } }
            }
        }),
        Some(session.clone()),
    )
    .await;
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(text.contains("\"error\""), "{text}");
    assert_eq!(notes_left(&app, "alice").await, 1);

    let resp = send(
        json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "note_delete", "arguments": { "id": id } }
        }),
        Some(session),
    )
    .await;
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(text.contains("\"deleted\":true"), "{text}");
    assert!(!text.contains("input_required"), "{text}");
}
