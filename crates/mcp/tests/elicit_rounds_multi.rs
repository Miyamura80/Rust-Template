//! A two-question flow in 2026-07-28 rounds: `note_delete` without an `id`
//! first asks which note (a single-select of the caller's notes), then asks
//! to confirm that note. Two `input_required` rounds, the first answer
//! shaping the second question. Raw JSON over the in-process mount, as in
//! `elicit_rounds.rs`.

#[allow(dead_code, unused_imports)]
mod elicit_support;

use elicit_support::*;

async fn note(app: &Router, user: &str, body: &str) -> String {
    let r = call(
        app,
        user,
        Client::Plain,
        json!({ "name": "note_create", "arguments": { "body": body } }),
    )
    .await;
    r["result"]["structuredContent"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{r}"))
        .to_owned()
}

async fn bodies(app: &Router, user: &str) -> Vec<String> {
    let r = call(
        app,
        user,
        Client::Plain,
        json!({ "name": "note_list", "arguments": {} }),
    )
    .await;
    let mut v: Vec<String> = r["result"]["structuredContent"]["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["body"].as_str().unwrap().to_owned())
        .collect();
    v.sort();
    v
}

/// `note_delete` with no `id`, plus optional answers and state.
fn pick(responses: Option<Value>, state: Option<&str>) -> Value {
    let mut p = json!({ "name": "note_delete", "arguments": {} });
    if let Some(r) = responses {
        p["inputResponses"] = r;
    }
    if let Some(s) = state {
        p["requestState"] = json!(s);
    }
    p
}

/// One pending question: (key, its elicitation params, requestState).
fn question(r: &Value) -> (String, Value, String) {
    let result = &r["result"];
    assert_eq!(result["resultType"], "input_required", "{r}");
    let reqs = result["inputRequests"].as_object().expect("inputRequests");
    assert_eq!(reqs.len(), 1, "one question per round: {r}");
    let (k, req) = reqs.iter().next().unwrap();
    assert_eq!(req["method"], "elicitation/create", "{r}");
    let state = result["requestState"].as_str().expect("requestState");
    (k.clone(), req["params"].clone(), state.to_owned())
}

fn chose(id: &str) -> Value {
    json!({ "action": "accept", "content": { "id": id } })
}

/// Round 1 and round 2 of picking `id`: returns (round-1 state, round-2
/// key, round-2 question, round-2 state).
async fn pick_then_ask(app: &Router, id: &str) -> (String, String, Value, String) {
    let (k0, _, s1) = question(&call(app, "alice", Client::Elicits, pick(None, None)).await);
    let r = call(
        app,
        "alice",
        Client::Elicits,
        pick(Some(json!({ k0: chose(id) })), Some(&s1)),
    )
    .await;
    let (k1, q, s2) = question(&r);
    (s1, k1, q, s2)
}

#[tokio::test]
async fn two_rounds_pick_then_confirm_deletes_the_picked_note() {
    let app = app().await;
    let alpha = note(&app, "alice", "alpha").await;
    note(&app, "alice", "beta").await;

    // Round 1: which note, offering exactly the caller's notes.
    let r = call(&app, "alice", Client::Elicits, pick(None, None)).await;
    let (k0, q0, s1) = question(&r);
    assert_eq!(k0, "q0");
    assert_eq!(q0["message"], "Which note should be deleted?");
    let choices = q0["requestedSchema"]["properties"]["id"]["oneOf"]
        .as_array()
        .unwrap();
    let mut titles: Vec<&str> = choices
        .iter()
        .map(|c| c["title"].as_str().unwrap())
        .collect();
    titles.sort_unstable();
    assert_eq!(titles, ["alpha", "beta"], "{q0}");
    assert!(choices.iter().any(|c| c["const"] == alpha.as_str()));

    // Round 2: the confirmation names the picked note.
    let r = call(
        &app,
        "alice",
        Client::Elicits,
        pick(Some(json!({ "q0": chose(&alpha) })), Some(&s1)),
    )
    .await;
    let (k1, q1, s2) = question(&r);
    assert_eq!(k1, "q1");
    assert_eq!(
        q1["message"],
        "Delete note \"alpha\"? This cannot be undone."
    );
    assert_eq!(
        q1["requestedSchema"]["properties"]["confirm"]["type"],
        "boolean"
    );
    assert_ne!(s1, s2);
    assert_eq!(
        bodies(&app, "alice").await,
        ["alpha", "beta"],
        "nothing ran yet"
    );

    let r = call(
        &app,
        "alice",
        Client::Elicits,
        pick(Some(json!({ "q1": yes() })), Some(&s2)),
    )
    .await;
    assert_eq!(r["result"]["structuredContent"]["deleted"], true, "{r}");
    assert_eq!(bodies(&app, "alice").await, ["beta"]);
}

#[tokio::test]
async fn declining_either_question_deletes_nothing() {
    let app = app().await;
    let alpha = note(&app, "alice", "alpha").await;

    // Round 1 declined: no second question.
    let (k0, _, s1) = question(&call(&app, "alice", Client::Elicits, pick(None, None)).await);
    let r = call(
        &app,
        "alice",
        Client::Elicits,
        pick(Some(json!({ k0: { "action": "decline" } })), Some(&s1)),
    )
    .await;
    assert_eq!(r["result"]["isError"], true, "{r}");
    assert!(r.to_string().contains("did not pick"), "{r}");

    // Round 2 declined, cancelled or unticked.
    for no in [
        json!({ "action": "decline" }),
        json!({ "action": "cancel" }),
        json!({ "action": "accept", "content": { "confirm": false } }),
    ] {
        let (_, k1, _, s2) = pick_then_ask(&app, &alpha).await;
        let r = call(
            &app,
            "alice",
            Client::Elicits,
            pick(Some(json!({ k1: no })), Some(&s2)),
        )
        .await;
        assert_eq!(r["result"]["isError"], true, "{r}");
        assert!(r.to_string().contains("did not confirm"), "{r}");
    }
    assert_eq!(bodies(&app, "alice").await, ["alpha"]);
}

#[tokio::test]
async fn a_round_one_state_replayed_at_round_two_cannot_run_twice() {
    let app = app().await;
    let alpha = note(&app, "alice", "alpha").await;
    let beta = note(&app, "alice", "beta").await;
    let (s1, k1, _, s2) = pick_then_ask(&app, &alpha).await;

    // The round-1 state with the round-2 answer: q1 is not pending under it,
    // so the answer is ignored and q0 is asked again.
    let r = call(
        &app,
        "alice",
        Client::Elicits,
        pick(Some(json!({ k1.clone(): yes() })), Some(&s1)),
    )
    .await;
    let (k, _, _) = question(&r);
    assert_eq!(k, "q0", "{r}");

    // Forking the flow: the round-1 state answered again with another note
    // gets its own round-2 question...
    let r = call(
        &app,
        "alice",
        Client::Elicits,
        pick(Some(json!({ "q0": chose(&beta) })), Some(&s1)),
    )
    .await;
    let (fk, fq, fork) = question(&r);
    assert!(fq["message"].as_str().unwrap().contains("beta"), "{fq}");

    // ...but the flow runs the command once: the first branch to confirm
    // wins, the other is refused before the command runs.
    let r = call(
        &app,
        "alice",
        Client::Elicits,
        pick(Some(json!({ k1.clone(): yes() })), Some(&s2)),
    )
    .await;
    assert_eq!(r["result"]["structuredContent"]["deleted"], true, "{r}");
    let r = call(
        &app,
        "alice",
        Client::Elicits,
        pick(Some(json!({ fk: yes() })), Some(&fork)),
    )
    .await;
    assert!(r.to_string().contains("CONFLICT"), "{r}");
    // And the finished branch cannot be replayed.
    let r = call(
        &app,
        "alice",
        Client::Elicits,
        pick(Some(json!({ k1: yes() })), Some(&s2)),
    )
    .await;
    assert!(r.to_string().contains("CONFLICT"), "{r}");
    assert_eq!(bodies(&app, "alice").await, ["beta"]);
}

#[tokio::test]
async fn reordered_early_or_missing_answers_do_not_skip_or_change_a_question() {
    let app = app().await;
    let alpha = note(&app, "alice", "alpha").await;
    let beta = note(&app, "alice", "beta").await;

    // Both answers up front, without a state: nothing is pending, so q0.
    let r = call(
        &app,
        "alice",
        Client::Elicits,
        pick(Some(json!({ "q0": chose(&alpha), "q1": yes() })), None),
    )
    .await;
    assert_eq!(question(&r).0, "q0");

    // Both answers on the round-1 state: only q0 counts, so q1 is asked.
    let (k0, _, s1) = question(&call(&app, "alice", Client::Elicits, pick(None, None)).await);
    let r = call(
        &app,
        "alice",
        Client::Elicits,
        pick(Some(json!({ "q1": yes(), k0: chose(&alpha) })), Some(&s1)),
    )
    .await;
    let (k1, _, s2) = question(&r);
    assert_eq!(k1, "q1");

    // Round 2 with no answer, or the answer under the wrong key: asked again.
    for responses in [None, Some(json!({ "q0": yes() }))] {
        let r = call(&app, "alice", Client::Elicits, pick(responses, Some(&s2))).await;
        assert_eq!(question(&r).0, "q1", "{r}");
    }

    // Round 2 trying to change the round-1 answer: the sealed answer holds,
    // so alpha (not beta) is deleted.
    let r = call(
        &app,
        "alice",
        Client::Elicits,
        pick(Some(json!({ "q0": chose(&beta), "q1": yes() })), Some(&s2)),
    )
    .await;
    assert_eq!(r["result"]["structuredContent"]["deleted"], true, "{r}");
    assert_eq!(bodies(&app, "alice").await, ["beta"]);
}

#[tokio::test]
async fn a_picked_id_that_was_not_offered_only_reaches_the_callers_notes() {
    let app = app().await;
    note(&app, "alice", "alpha").await;
    let bobs = note(&app, "bob", "bob's").await;
    let (_, k1, q1, s2) = pick_then_ask(&app, &bobs).await;
    // Not one of alice's choices: shown as the raw id.
    assert!(q1["message"].as_str().unwrap().contains(&bobs), "{q1}");
    let r = call(
        &app,
        "alice",
        Client::Elicits,
        pick(Some(json!({ k1: yes() })), Some(&s2)),
    )
    .await;
    assert!(r.to_string().contains("NOT_FOUND"), "{r}");
    assert_eq!(bodies(&app, "bob").await, ["bob's"]);
}

#[tokio::test]
async fn no_notes_or_no_elicitation_fails_without_a_question() {
    let app = app().await;
    let r = call(&app, "alice", Client::Elicits, pick(None, None)).await;
    assert_ne!(r["result"]["resultType"], "input_required", "{r}");
    assert!(r.to_string().contains("NOT_FOUND"), "{r}");

    note(&app, "alice", "alpha").await;
    let r = call(&app, "alice", Client::Plain, pick(None, None)).await;
    assert!(r.to_string().contains("INVALID_INPUT"), "{r}");
    assert_eq!(bodies(&app, "alice").await, ["alpha"]);
}

#[tokio::test]
async fn notes_with_the_same_opening_text_are_told_apart() {
    let app = app().await;
    let head = "Agenda: quarterly planning with the whole team, then the client decisions";
    let first = note(&app, "alice", &format!("{head} for Acme")).await;
    note(&app, "alice", &format!("{head} for Globex")).await;

    let (_, q0, _) = question(&call(&app, "alice", Client::Elicits, pick(None, None)).await);
    let titles: Vec<&str> = q0["requestedSchema"]["properties"]["id"]["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles.len(), 2);
    assert_ne!(titles[0], titles[1], "{q0}");

    let (_, _, q1, _) = pick_then_ask(&app, &first).await;
    let msg = q1["message"].as_str().unwrap();
    assert!(
        msg.contains(&first),
        "the confirmation names which one: {msg}"
    );
}

#[tokio::test]
async fn a_non_string_id_is_rejected_without_a_question() {
    let app = app().await;
    note(&app, "alice", "alpha").await;
    for bad in [json!(123), json!(true), json!(["x"])] {
        let r = call(
            &app,
            "alice",
            Client::Elicits,
            json!({ "name": "note_delete", "arguments": { "id": bad } }),
        )
        .await;
        assert_ne!(r["result"]["resultType"], "input_required", "{r}");
        assert!(r.to_string().contains("INVALID_INPUT"), "{r}");
    }
    assert_eq!(bodies(&app, "alice").await, ["alpha"]);
}
