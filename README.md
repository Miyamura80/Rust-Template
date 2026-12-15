# Rust-Template

<p align="center">
  <img src="media/banner.png" alt="banner" width="400">
</p>

<p align="center">
<b>one Rust codebase, three interfaces: CLI, HTTP API and MCP</b>
</p>

<p align="center">
  <a href="#key-features">Key Features</a> •
  <a href="#architecture">Architecture</a> •
  <a href="#quick-start">Quick Start</a> •
  <a href="#configuration">Configuration</a> •
  <a href="#agent-skills">Agent Skills</a> •
  <a href="#credits">Credits</a>
</p>

<p align="center">
  <img alt="Rust Version" src="https://img.shields.io/badge/rust-1.75%2B-blue?logo=rust">
  <img alt="GitHub repo size" src="https://img.shields.io/github/repo-size/Miyamura80/Rust-Template">
  <img alt="GitHub Actions Workflow Status" src="https://img.shields.io/github/actions/workflow/status/Miyamura80/Rust-Template/rust_checks.yaml?branch=main">
</p>

---

## Key Features

A Rust application server: **write business logic once as a typed `Command`,
and serve it over three interfaces** (CLI, HTTP API, MCP) from one registry.
The Rust counterpart of [MCP-Template](https://github.com/Miyamura80/MCP-Template).

| Feature | Tech Stack |
|---------|:----------:|
| **Core** | `engine` crate: typed async `Command` registry, no transport deps |
| **Interfaces** | `appctl call` (CLI), `appctl serve` (REST + `/mcp`), `appctl mcp` (stdio) |
| **MCP** | `rmcp` streamable HTTP: 2026-07-28 stateless + handshake-era sessions |
| **MCP Apps** | Enhancers, `ui://` iframe apps (ext-apps), elicitation |
| **Contract** | `schemars` JSON Schema; `mutating` / `risk` / `expose` per command |
| **Database** | `sqlx` (SQLite or Postgres by URL), embedded migrations |
| **Safety** | `Idempotency-Key` replay for mutating REST calls; API-key auth with scopes |
| **LLM** | Provider-neutral `LlmOps` (OpenAI-compatible + Anthropic), retries, fallback |
| **Config** | `app-config` crate (YAML + `APP__` env overrides + sanitizer) |
| **Frontend** (optional) | React + TypeScript + Vite, `fetch`-based API client |
| **Packaging** | `cargo-dist` binaries and a server `Dockerfile` |

## Architecture

```
          appctl call <cmd>        appctl serve :8080              appctl mcp
          (CLI, JSON I/O)     ┌──────────┴──────────┐            (MCP stdio)
                │             REST /api/v1/*      /mcp (MCP)            │
                │             │ Idempotency-Key   │ enhancers, ui://    │
                │             └──── API-key auth ─┘ apps, elicitation   │
                │                       │                               │
                └──────────────┬────────┴───────────────────────────────┘
                               ▼
        ┌──────────────────────────────────────────────────────────────┐
        │ crates/engine   CommandRegistry (inventory self-registration) │
        │   Command: Input/Output JsonSchema, mutating, risk, expose     │
        │   authorize(identity scopes)  ->  run(input, Ctx)              │
        │   Ctx: request_id, identity, db(), llm()                       │
        └───────────┬──────────────────────┬──────────────────────────────┘
                    ▼                      ▼
        sqlx Db (SQLite/Postgres)    LlmOps (LlmClient | FakeLlm)
        idempotency_keys, api_keys,  openai / gemini / groq /
        notes (embedded migrations)  perplexity / anthropic
```

- `crates/engine/` - commands, `Ctx`, database, idempotency, auth, LLM. No
  transport dependency (enforced by `make import_lint`).
- `crates/mcp/` (`app-mcp`) - the MCP server over the registry: tools,
  enhancers, `ui://` app resources (`crates/mcp/apps/`).
- `crates/cli/` - the `appctl` binary; `cli`, `http-api`, `mcp` and `oauth` are
  cargo features (all on by default) so `appctl init` can prune one.
- `crates/config/` - `AppConfig` (with secrets) vs the sanitized
  `FrontendConfig` served over HTTP. The sanitizer is a security boundary.
- `crates/assetgen/` - `asset-gen` binary for `make banner` / `make logo`.
- `frontend/` - optional React/Vite app; `docs/` - Next.js docs site.

## Quick Start

```bash
# 1. Build + test
cargo build --workspace
cargo test --workspace

# 2. Run the server: REST on /api/v1, MCP on /mcp (SQLite at data/app.db)
make run

# 3. In another terminal, call commands headlessly
cargo run -p appctl -- list
cargo run -p appctl -- call greet --args '{"name": "Ada"}'
cargo run -p appctl -- call note_create --args '{"body": "hello"}'

# 4. Connect an MCP client to http://localhost:8080/mcp, or over stdio:
cargo run -p appctl -- mcp
```

Scaffold a new command with `make new name=fetch_url`. It self-registers, so it
is immediately a CLI command, a REST route and an MCP tool. The MCP tool
reference (`docs/content/docs/tools.mdx`) is generated: run `make
gen_tool_docs` after adding one.

### Mutating commands and auth

A command whose `risk()` is `Write` or `Dangerous` needs an `Idempotency-Key`
header over REST; a retry with the same key replays the first response. Outside
`dev_env: dev` (unless `auth.enabled: false`), `/api/v1/commands*` and `/mcp`
require an API key:

```bash
appctl call api_key_create --args '{"user_id": "me", "scopes": ["standard"]}'
curl -H "X-API-KEY: sk_..." -H "Idempotency-Key: 1" -d '{"body":"hi"}' \
  localhost:8080/api/v1/commands/note_create
```

`read_only` keys get `services:read` (non-mutating commands); `standard` adds
`services:execute`.

## Asset Generation

- `make logo` / `make banner` regenerate branding assets via the Rust
  `asset-gen` CLI (requires `APP__GEMINI_API_KEY`, set via `.env`).
- Logos/icons land under `docs/public/`, the banner under `media/banner.png`.

## Configuration

Configuration is handled in Rust and exposed to the frontend over HTTP.

- **Rust**: `app_config::get_config()` (full) / `app_config::get_frontend_config()` (sanitized).
- **Frontend**: `useConfig()` hook → `GET /api/v1/config` (never carries secrets).

### Environment Variables
Prefix variables with `APP__` to override YAML settings (e.g.,
`APP__SERVER__PORT=9090`, `APP__DATABASE__URL=postgres://...`,
`APP__GEMINI_API_KEY=...`). Point a deployed binary at its config file with
`APP_CONFIG_PATH`.

### Deploying

The `Dockerfile` runs `appctl serve` as an unprivileged user with
`APP__DEV_ENV=prod` (auth on) and SQLite on a volume. For more than one
replica, set `APP__DATABASE__URL` to Postgres. Handshake-era MCP sessions
(protocol 2025-11-25 and earlier) live in the replica's memory, so route `/mcp`
with sticky sessions (affinity on the `Mcp-Session-Id` header); stateless
2026-07-28 requests need no affinity. Add your public hostname to
`APP__MCP__ALLOWED_HOSTS` (the `/mcp` DNS-rebinding guard rejects unknown
`Host` headers).
In a server-only build, mint keys with
`docker exec <container> appctl call api_key_create --args '{"user_id":"me","scopes":["standard"]}'`.

## Agent Skills

Claude Code skills live in `.claude/skills/`. Invoke them with `/skill-name`.

| Skill | Description |
|-------|-------------|
| `/update-backend` | Guide for Rust backend changes - commands, MCP enhancers, DB, auth, LLM, testing |
| `/onboarding` | Turn this template into a real project (interview → dry-run → prune) |
| `/code-quality` | Run formatting and linting checks (Biome + Clippy) |
| `/prd` | Generate a Product Requirements Document for a new feature |
| `/ralph` | Convert a PRD to `prd.json` for the Ralph autonomous agent |
| `/cleanup` | Git branch hygiene - delete merged branches, prune stale refs, sync deps |

## Credits

This software uses the following tools:
- [axum](https://github.com/tokio-rs/axum)
- [Bun](https://bun.sh/)
- [Biome](https://biomejs.dev/)
- [Rust](https://www.rust-lang.org/)

## About the Core Contributors

<a href="https://github.com/Miyamura80/Rust-Template/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=Miyamura80/Rust-Template" />
</a>

Made with [contrib.rocks](https://contrib.rocks).
