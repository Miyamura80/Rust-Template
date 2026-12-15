# engine: shared backend logic

The transport-agnostic core of the template. Every command lives here as a typed
async `Command`; `appctl` (CLI + HTTP) and `app-mcp` (MCP) only translate
requests into `CommandRegistry::call` and results back out.

## Design rules

- **No transport dependency.** The engine never imports clap, axum or rmcp
  (`make import_lint` enforces it).
- **One contract per command.** `Input` / `Output` derive `JsonSchema`; the same
  schemas validate the CLI's `--args` JSON, the REST body and the MCP `inputSchema` /
  `outputSchema`.
- **Policy on the command, not the transport.** `risk()` (side effects) and
  `expose()` (which `Surface`s see it) are declared once; `CommandRegistry::call`
  enforces visibility for every transport and the auth scope whenever there is a
  caller identity (REST, MCP; the CLI has none).
- **Errors are user-facing.** `CommandError` text reaches people and models;
  upstream details go through `CommandError::internal`, which logs them.

## Modules

| Module        | Purpose                                                                                                                 |
| ------------- | ----------------------------------------------------------------------------------------------------------------------- |
| `commands`    | `Command` trait, `CommandRegistry`, built-in commands (`notes`, `ask`, `api_keys`, `doctor`, `config`, `ping`, `greet`) |
| `context`     | `AppContext` (shared DB + LLM) and per-call `Ctx` (`request_id`, `identity`, `db()`, `llm()`)                           |
| `db`          | sqlx `Any` pool: SQLite or Postgres chosen by URL; portable migrations                                                  |
| `auth`        | API keys (`sk_`, SHA-256 at rest) and scopes                                                                            |
| `idempotency` | Storage behind the REST `Idempotency-Key` contract                                                                      |
| `llm`         | `LlmOps`, `LlmClient` (`provider/model`, retries, fallback model), `FakeLlm`                                            |
| `error`       | `CommandError`, `ErrorCode`                                                                                             |

## Usage

```rust
use engine::{AppContext, CommandRegistry, Ctx, Surface};

let caps = AppContext::default().with_db(engine::db::Db::in_memory().await?);
let registry = CommandRegistry::new();
let out = registry
    .call(Surface::Cli, "ping", serde_json::json!({}), &Ctx::new(&caps))
    .await?;
```

## Adding commands

Commands self-register at link time with `register_command!`; there is no
hand-maintained list. Start with `make new name=<cmd>` and follow the
`update-backend` skill.
