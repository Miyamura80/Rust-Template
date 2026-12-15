---
name: update-backend
description: Guide for making changes to the Rust backend of the server template, covering engine commands, the CLI / HTTP API / MCP transports, DB, auth, LLM, and testing patterns.
---

# Update Backend Skill

Use this skill whenever you modify Rust backend logic: commands, capabilities
(database, LLM), MCP enhancers or apps, auth, or configuration.

## Layers

| Layer | Path | Role |
|-------|------|------|
| **engine** | `crates/engine/` | All logic: `Command` registry, `Ctx`, `db`, `idempotency`, `auth`, `llm`. No transport dependency (`make import_lint`). |
| **app-mcp** | `crates/mcp/` | rmcp `ServerHandler` over the registry, enhancers, `ui://` apps. Depends on engine only. |
| **appctl** | `crates/cli/` | The binary: `call` / `list` (CLI), `serve` (axum REST + `/mcp`), `mcp` (stdio). Features `cli`, `http-api`, `mcp`. |
| **app-config** | `crates/config/` | `AppConfig` (secrets) vs sanitized `FrontendConfig`. |

## Adding a command

`make new name=<cmd>` writes `crates/engine/src/commands/<cmd>.rs` from
`templates/command.rs.tpl` and adds the `mod` line. The command self-registers
(`register_command!`); by default it is `appctl call <cmd>`,
`POST /api/v1/commands/<cmd>` and an MCP tool, and `expose()` can remove it
from REST or MCP.

```rust
#[async_trait]
impl Command for NoteCreate {
    type Input = NoteCreateInput;   // Deserialize + JsonSchema: CLI args, REST body, MCP inputSchema
    type Output = Note;             // Serialize + JsonSchema: an object becomes MCP structuredContent

    fn name(&self) -> &'static str { "note_create" }      // [a-z0-9_]+
    fn description(&self) -> &'static str { "Save a note for the current user" }
    fn risk(&self) -> Risk { Risk::Write }   // side effects: Idempotency-Key, services:execute
    // Risk::Dangerous for irreversible (MCP destructiveHint); default is Risk::Read
    // fn expose(&self) -> Expose { Expose::cli_only() }   // admin/local-only

    async fn run(&self, input: NoteCreateInput, cx: &Ctx<'_>) -> Result<Note, CommandError> {
        let db = cx.db()?;                       // DependencyMissing when unconfigured
        let owner = cx.subject();                // identity's subject, or "anonymous"
        // ...
    }
}
register_command!(NoteCreate);
```

The registry rejects bad names and empty descriptions at startup. Then:

1. If the command is visible on MCP, add it to `GROUPS` in
   `crates/mcp/tests/tool_docs.rs` and run `make gen_tool_docs` (the drift test
   fails otherwise). CLI-only commands stay out of `GROUPS`.
2. Validate input in `run` and return `CommandError::InvalidInput` before any
   side effect (the idempotency claim is released on client errors).

### Errors

`CommandError` text is shown to users and to models, so it must be
first-party: never format an upstream error into it. Use
`CommandError::internal("context", err)`, which logs `err` and returns a
generic message. Codes map to HTTP status in `crates/cli/src/http/problem.rs`
(InvalidInput 400, Unauthorized 401, PermissionDenied 403, NotFound 404,
Conflict 409, DependencyMissing 503).

## Capabilities

- **Database:** `cx.db()?` gives a `Db` (sqlx `AnyPool`; SQLite or Postgres by
  `database.url`). New tables: add `crates/engine/migrations/000N_<name>.sql`,
  embedded and applied on connect. Keep SQL portable: `$1` placeholders,
  `BIGINT` epoch-ms timestamps (`engine::db::now_ms()`), `TEXT` for JSON, no
  `RETURNING`-only dialect features. `Db::in_memory()` in tests.
- **LLM:** `cx.llm()?.complete(LlmRequest::new(prompt).with_system(..)).await?`.
  Models are `provider/model` (`gemini/...`, `anthropic/claude-opus-5-5`,
  `openai/...`, `groq/...`, `perplexity/...`); keys from `APP__<PROVIDER>_API_KEY`.
  Retries and the fallback model are handled by `LlmClient`. Tests inject
  `FakeLlm` via `AppContext::default().with_llm(Arc::new(fake))`.
- **Identity:** `cx.identity` is set by the auth layer (REST middleware, or
  the HTTP request behind `/mcp`); `None` with auth off and on the CLI. Scope
  checks already ran in `CommandRegistry::call`.

## MCP enhancers and apps

Leave a tool headless unless MCP needs something only MCP offers. An
`Enhancer` in `crates/mcp/src/enhancers/` wraps one tool:

```rust
struct NotesApp;
#[async_trait]
impl Enhancer for NotesApp {
    fn tool(&self) -> &'static str { "note_list" }
    fn app_uri(&self) -> Option<&'static str> { Some(NOTES_APP) }   // _meta.ui on tools/list
    async fn run(&self, tool: &mut EnhancedTool) -> Result<Value, CommandError> {
        let out = tool.call().await?;          // the pure command
        if tool.can_show_app() { tool.send_app(NOTES_APP); }
        Ok(out)
    }
}
register_enhancer!(NotesApp);
```

- `tool.can_elicit()` is true only with a declared capability, a pre-2026-07-28
  session and a back-channel (stdio). Always keep a non-elicitation path.
- If `run` fails after `tool.call()` succeeded, that result is reused; a
  read-only command is re-run headless; a mutating one never runs twice.
- Apps: `crates/mcp/apps/<name>/` (bun + Vite single-file + `@modelcontextprotocol/ext-apps`).
  Register with `register_app!(AppResource { name: "<name>", uri: "ui://appctl/<name>",
  description: "...", html: include_str!("../../apps/<name>/dist/mcp-app.html") })`.
  `make build_apps` rebuilds `dist/` (committed); `make test_apps` runs tsc + vitest.

## Testing

| What | How |
|------|-----|
| Command logic | `CommandRegistry::new().call(Surface::Cli, name, json!(..), &Ctx::new(&caps))` with `AppContext::default().with_db(Db::in_memory().await?)` |
| REST | `build_app(AppState{..}, &ServeSettings::default()).oneshot(req)` (`crates/cli/src/http/tests*.rs`) |
| MCP over HTTP | `streamable_http(..)` nested in a `Router`, stateless 2026-07-28 requests (`crates/mcp/tests/apps_e2e.rs`) |
| MCP sessions / elicitation | rmcp client over `tokio::io::duplex` (`crates/mcp/tests/elicit_stdio.rs`) |
| Postgres | set `TEST_DATABASE_URL=postgres://...` to run the gated idempotency test |

Smoke test the binary:

```bash
cargo build -p appctl
./target/debug/appctl list
./target/debug/appctl call note_create --args '{"body": "x"}'
./target/debug/appctl call doctor
```

`call` prints the bare output as JSON; failures print `error [CODE]: message`
and exit 2 (invalid input, not found) or 1.

## Configuration

Source of truth: `crates/config/global_config.yaml`, layered with
`production_config.yaml`, `.global_config.yaml` (written by `config_set`) and
`APP__`-prefixed env vars (`APP__DATABASE__URL`; list keys take commas:
`APP__MCP__ALLOWED_HOSTS=a.com,b.com`). New secrets need
`#[serde(skip_serializing)]` plus the sanitization test in
`crates/config/src/tests.rs`.

## Checklist Before Committing

- [ ] `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace` (includes the tool-docs drift test)
- [ ] New command in `GROUPS`, `make gen_tool_docs` run
- [ ] Mutating/dangerous flags set honestly; `CommandError` text is first-party
- [ ] `make import_lint` (no transport imports in `engine`)
