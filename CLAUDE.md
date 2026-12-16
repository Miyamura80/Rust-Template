## Project Overview

Rust port of MCP-Template's idea: **one codebase, three interfaces** (CLI, HTTP
API, MCP) over one command registry. Business logic is a typed async `Command`
in `crates/engine`; transports never contain logic. Optional React/Vite
`frontend/` talks to the HTTP API. Rust for backend, Bun for frontend/scripts.
**Before any other work in this repo, enable prek:** `bun add -g prek && prek install`. Hooks are defined in `prek.toml`.

**MCP is an actively-evolving spec.** Verify transports, auth and primitives
against the current spec (and the `rmcp` version in `Cargo.lock`) before
writing MCP code; don't rely on training data.

## Common Commands

```bash
make run                # appctl serve: REST /api/v1 + MCP /mcp, one port
appctl call <cmd> --args '{...}'   # any command headlessly; `appctl list` to see them
appctl mcp              # MCP over stdio (legacy/dev)
make new name=fetch_url # Scaffold a new engine command
make gen_tool_docs      # Regenerate docs/content/docs/tools.mdx after adding a command
make test_apps          # MCP App frontends (crates/mcp/apps/*); make build_apps rebuilds dist
make test_fast          # Test tiers via nextest (.config/nextest.toml): test_slow, test_nondeterministic, test_flaky
make test_postgres      # Rust tests on Postgres (TEST_DATABASE_URL=postgres://...)
make test_apps_e2e      # Opt-in: real ChatGPT app vs /mcp (see chatgpt-app-e2e skill); not in make ci
make test_mcp_client_e2e  # Opt-in: official TS MCP client vs /mcp, 2026-07-28 elicitation rounds; not in make ci
make init PROFILE=... DRY_RUN=1  # Onboard the template into a real project
```

## Architecture

Layering (top calls down, never the reverse; `make import_lint` enforces engine purity):

- **Transports:** `crates/cli` (`appctl`; `cli` / `http-api` / `mcp` / `oauth` cargo
  features) and `crates/mcp` (`app-mcp`, rmcp server). HTTP-only concerns
  (auth middleware, Idempotency-Key, CORS) live in `crates/cli/src/http/`.
- **Engine:** `Command` trait (`crates/engine/src/commands/mod.rs:143`), registry
  `call(Surface, ..)` checks exposure and scopes, then runs (`commands/registry.rs:120`). `Ctx` carries `request_id`,
  `identity`, `db()`, `llm()`.
- **Infra:** `engine::db` (sqlx `Any`: SQLite or Postgres by URL; migrations in
  `crates/engine/migrations/` must stay portable), `engine::llm`
  (`LlmOps`, `provider/model` strings), `app-config` (`AppConfig` secrets vs
  sanitized `FrontendConfig`: the sanitizer is a security boundary).

### Adding a command

1. `make new name=<cmd>`; Input/Output derive `JsonSchema`. It self-registers as
   a CLI command, `POST /api/v1/commands/<cmd>` and an MCP tool.
2. Side effects -> `risk() -> Risk::Write`; irreversible -> `Risk::Dangerous` (MCP
   `destructiveHint`, hidden by `/mcp?dangerous_tools=false`). `risk` is the only
   side-effect knob: above `Read` means mutating. Admin-only ->
   `expose() -> Expose::cli_only()`; the registry hides it from other `Surface`s.
3. Add it to `GROUPS` in `crates/mcp/tests/tool_docs.rs`, run `make gen_tool_docs`.
4. Errors: return `CommandError`; its text reaches users and models, so never put
   upstream error text in it (use `CommandError::internal`, which logs it).
   Input checks that need no I/O go in `validate()`, not `run()`: only a
   rejection before `run` (a deserialization or `validate` error) leaves the
   request's `Idempotency-Key` reusable.

Mutating commands get REST `Idempotency-Key` enforcement (required; same key +
same body replays, different body -> 422; a failure in `run` is stored and replayed
too; `crates/cli/src/http/idempotency.rs:35`).
Auth (`crates/cli/src/http/auth.rs:57`) is on unless `dev_env: dev` (`auth.enabled` overrides): `sk_` keys,
SHA-256 stored, scopes `services:read` (non-mutating) / `services:execute`.
`/mcp` can also take OAuth 2.1 bearer JWTs from an external authorization server
(opt-in `oauth.enabled`; `require_mcp_auth`, `auth.rs:99`; JWKS in `http/oauth/`).
Both surfaces are rate limited per subject after auth (`http/rate_limit.rs`, 429 +
`Retry-After`; per process, not shared across replicas).

### MCP: headless vs enhanced

Tools are headless by default (registry output -> `structuredContent`). An
`Enhancer` (`crates/mcp/src/enhancers/mod.rs:58`) wraps one tool on MCP only:
elicit, attach a `ui://` app, add content. Crash fallback never re-executes a
mutating command (`EnhancedTool::recover`, `crates/mcp/src/enhancers/tool.rs:227`). `can_elicit()` needs a
client that declared form elicitation, then is true on 2026-07-28 (`input_required`
rounds on any transport; sealed `requestState`, `crates/mcp/src/mrtr.rs`; replicas
agree only with the same `mcp.request_state_key` and a shared database, else each
falls back to a per-process key) and on stdio handshake sessions; false for
handshake sessions over HTTP. Enhancers re-run
from the top each round, so ask the same questions in the same order. Apps live in
`crates/mcp/apps/<name>/` (bun, never npm); `dist/mcp-app.html` is committed and
embedded with `include_str!`.

> **Making backend changes?** Use the `update-backend` skill for patterns, testing (`FakeLlm`, `Db::in_memory()`, in-process MCP), and `appctl` workflows.

## Code Style

Enforced by Biome (TS) and `cargo fmt` + Clippy (Rust). See `biome.json`.

## Configuration Pattern

Configuration is handled in Rust and exposed to the frontend via the sanitized
`FrontendConfig`. Source of truth: `crates/config/global_config.yaml` (`.env` /
`APP__`-prefixed env overrides; `APP_CONFIG_PATH` for a deployed binary).

```rust
let config = app_config::get_config();
println!("Model: {}", config.default_llm.default_model);
```

## Commit Message Convention

Use emoji prefixes indicating change type and magnitude (multiple emojis = 5+ files):
- 🏗️ initial implementation
- 🔨 feature changes
- 🐛 bugfix
- ✨ formatting/linting only
- ✅ feature complete with E2E tests
- ⚙️ config changes
- 💽 DB schema/migrations

## Long-Running Code Pattern

Structure as: `init()` → `continue(id)` → `cleanup(id)`
- Keep state serializable
- Use descriptive IDs (runId, taskId)
- Handle rate limits, timeouts, retries at system boundaries

## Subagents

- Folder-size CI failure → spawn subagent `.claude/agents/folder-refactor-advisor.md`.

## Dual-tool config (Claude + Codex)

Skills and subagents are shared with Codex CLI. Shared skills live in
`.agents/skills/<name>/SKILL.md` (symlinked into `.claude/skills/`); subagents
in `.claude/agents/<name>.md` are the source of truth and generate
`.codex/agents/<name>.toml`. After editing anything under `.claude/skills/`,
`.claude/agents/`, `.agents/skills/`, or `.codex/agents/`, run
`make sync-agent-config` (prek enforces zero drift). See the `manage-agent-config`
skill and `.claude/rules/codex-claude-sync.md`.

## Git Workflow
- **Protected Branch**: `main` is protected. Do not push directly to `main`. Use PRs.
- **Merge Strategy**: Squash and merge.
- **Pre-commit CI gate**: Always run `make ci` before committing any changes. Ensure it passes with zero errors. Do not commit if `make ci` fails - fix all issues first, then commit.
- **Prek hooks**: Always run `prek install` before starting work on a new PR to ensure Git hooks are active.

## Runbooks

Operational runbooks live in `docs/runbooks/`. After resolving a difficult issue that required significant back-and-forth or investigation, ask the user: "Should I add a runbook for this?" and if yes, create a new markdown file in `docs/runbooks/` documenting the symptoms, root cause, and resolution steps.

---

## Automated Translation (Jules Sync)

Docs under `docs/content/` are auto-translated by the **Jules Translation Sync**
workflow (`.github/workflows/jules-sync-translations.yml`). Do NOT manually
translate doc files - edit the English source and the workflow will update all
locales (`zh`, `es`, `ja`).

See [`docs/translation-guide.md`](docs/translation-guide.md) for the full
glossary, file naming conventions, and translation rules.
See [`docs/ops.md`](docs/ops.md) for operational runbook and failure modes.
