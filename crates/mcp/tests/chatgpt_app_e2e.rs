//! L4 rendered-iframe e2e: the real ChatGPT desktop app as the MCP host.
//!
//! The cargo face of `make test_apps_e2e`. Ignored by default and a no-op
//! unless `RUN_APPS_E2E=1`, so `cargo test --workspace` (and `make ci`) stay
//! free of Electron, Node and paid model calls. Named `nondeterministic_` so
//! nextest files it in that tier: a real model picks the tool calls. Opt in with:
//!
//! ```text
//! RUN_APPS_E2E=1 OPENROUTER_API_KEY=... \
//!   cargo test -p app-mcp --test chatgpt_app_e2e -- --ignored --nocapture
//! ```
//!
//! after the one-time `bash .agents/skills/chatgpt-app-e2e/scripts/setup.sh`.
//! The body shells out to the harness, which starts `appctl serve`, drives the
//! app (its Codex agent on GPT Luna via OpenRouter) and asserts the `ui://`
//! Notes app renders and round-trips (click -> `callServerTool` -> re-render).
//! The scripts own every assertion; a non-zero exit fails this test.

use std::path::{Path, PathBuf};
use std::process::Command;

fn harness() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.agents/skills/chatgpt-app-e2e/scripts")
}

fn run(script: &str) -> bool {
    Command::new("bash")
        .arg(harness().join(script))
        .status()
        .unwrap_or_else(|e| panic!("could not run {script}: {e}"))
        .success()
}

#[test]
#[ignore = "drives the real ChatGPT desktop app; set RUN_APPS_E2E=1 and pass --ignored"]
fn nondeterministic_chatgpt_app_renders_and_round_trips_the_notes_app() {
    if std::env::var("RUN_APPS_E2E").as_deref() != Ok("1") {
        eprintln!("skipped: set RUN_APPS_E2E=1 to drive the real ChatGPT app");
        return;
    }
    // setup.sh's two install modes (lib.sh's CHATGPT_INSTALL).
    let home = std::env::var("E2E_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            PathBuf::from(std::env::var("HOME").unwrap_or_default()).join("chatgpt-e2e")
        });
    let installed = [
        home.join("app/usr/lib/chatgpt/ChatGPT"),
        PathBuf::from("/usr/lib/chatgpt/ChatGPT"),
    ]
    .iter()
    .any(|p| p.exists());
    assert!(
        installed,
        "ChatGPT app not installed; run {}/setup.sh first",
        harness().display()
    );
    assert!(
        std::env::var("OPENROUTER_API_KEY").is_ok_and(|k| !k.is_empty()),
        "OPENROUTER_API_KEY is not set; the app's agent runs on OpenRouter"
    );
    // Tear down whatever up.sh started, pass or fail; the DB and key stay for re-runs.
    let passed = run("up.sh") && run("run_all.sh");
    run("down.sh");
    assert!(
        passed,
        "ChatGPT-app e2e failed; see $E2E_HOME/test_*.out and shot_*.png"
    );
}
