# MCP transport

`app-mcp` (`crates/mcp`) serves the engine's command registry as MCP tools with
`rmcp`. Check the current MCP spec and the `rmcp` version in `Cargo.lock` before
changing it; the spec moves quickly.

```
                    crates/engine
           +-------------------------------+
           |  CommandRegistry              |
           |   schemas()  call(name, args) |
           +---------------+---------------+
                           |
        +------------------+------------------+
        v                  v                  v
   appctl call      POST /api/v1/...      app-mcp
   (CLI, JSON)      (REST, axum)          tools/list  <- schemas()
                                          tools/call  -> call() -> structuredContent
                                          + enhancers (elicit, ui:// apps)
```

## Transports

- **Streamable HTTP at `/mcp`** on the `appctl serve` port (primary). It shares
  auth, CORS and timeouts with REST. JSON-response mode, so there is no
  server-to-client back-channel. Both 2026-07-28 stateless requests and
  handshake-era sessions are accepted.
- **stdio** via `appctl mcp` for hosts that spawn a child process (legacy/dev).

`mcp.allowed_hosts` / `mcp.allowed_origins` guard against DNS rebinding; set
`APP__MCP__ALLOWED_HOSTS` (comma-separated) when deploying behind a real
hostname.

## Tool surface

- Every command with `expose().mcp` becomes a tool. `inputSchema` and
  `outputSchema` come from the command's `JsonSchema` types; object outputs go to
  `structuredContent`, other outputs are sent as text with no `outputSchema`.
- `Risk::Read` maps to `readOnlyHint`; `Risk::Dangerous` maps to
  `destructiveHint`, and `/mcp?dangerous_tools=false` hides those tools.
- Auth: with auth on, `/mcp` needs `Authorization: Bearer sk_...`. The key's
  identity and scopes reach the command exactly as on REST. With
  `oauth.enabled`, `/mcp` also accepts OAuth 2.1 bearer JWTs from an external
  authorization server: RFC 9728 metadata is at
  `/.well-known/oauth-protected-resource` plus the path of `oauth.resource`
  (normally `/mcp`; the bare well-known path always works), a 401 carries
  `resource_metadata` and `scope`, and an under-scoped JWT gets 403
  `insufficient_scope`. See `docs/content/docs/oauth.mdx`.
- Rate limits: `/mcp` is limited per subject (429 + `Retry-After`).
- The generated reference is `docs/content/docs/tools.mdx`
  (`make gen_tool_docs`; `make tool_surface_docs_check` fails on drift).

## Enhancers and apps

An `Enhancer` (`crates/mcp/src/enhancers/`) wraps one tool on MCP only:

- `tool.call()` runs the headless command once and caches the result.
- `tool.elicit::<T>()` asks the user when `tool.can_elicit()`: either the
  request is 2026-07-28 (any transport, see below) and the client declared
  form elicitation, or it is part of a handshake-era session with a
  back-channel (stdio) and the client declared any `elicitation` capability.
  Handshake-era sessions over HTTP cannot be asked.
- `tool.send_app(uri)` attaches a `ui://` MCP App when `tool.can_show_app()`.

If an enhancer fails, the server falls back to the headless result. It never
re-executes a mutating command: it reuses the cached result or returns the
error.

### Elicitation in rounds (2026-07-28)

2026-07-28 removed server-to-client requests. Elicitation uses the
[multi round-trip request](https://modelcontextprotocol.io/specification/2026-07-28/basic/patterns/mrtr)
pattern (SEP-2322) instead, which needs no back-channel, so it works on `/mcp`:

```
 client                                    server (crates/mcp/src/mrtr.rs)
   | tools/call {args}                       |
   |---------------------------------------->|  enhancer runs; elicit() has
   |  {resultType: "input_required",         |  no answer -> round ends,
   |   inputRequests: {q0: elicitation},     |  command not run
   |   requestState: <sealed>}               |
   |<----------------------------------------|
   | tools/call {args,                       |
   |   inputResponses:{q0: ElicitResult},    |  verify state, run the enhancer
   |   requestState: <echoed>}               |  again; elicit() returns q0
   |---------------------------------------->|
   |  CallToolResult                         |
   |<----------------------------------------|
```

- The enhancer runs again on every retry, and `elicit` answers by position, so
  it must ask the same questions in the same order for the same input, and
  ask before calling a mutating command (asking after one ran is refused).
- `requestState` is HMAC-SHA256 sealed (rmcp's `RequestStateCodec`) with a
  TTL (`McpOptions::request_state_ttl`, default 10 minutes, at most 24 hours)
  that runs from the first round: every state of one call expires by then,
  however many rounds it takes. It is bound to the
  caller's identity, the tool and a digest of its arguments. Tampered, expired,
  foreign or rebound state is a JSON-RPC `invalid_params` error. Answers count
  only for the questions the state says are pending, so a client cannot skip
  a question by sending answers up front.
- The payload is signed, not encrypted: do not elicit secrets.
- Single use: before a mutating command runs on a resumed call, the flow id is
  claimed in the `idempotency_keys` table (in memory without a database). A
  replayed final retry gets `CONFLICT` instead of a second execution, and the
  claim lasts at least as long as any state of that call. A retry that echoes
  a `requestState` without declaring form elicitation is an `invalid_params`
  error rather than a headless run.
- `McpOptions::request_state_key` sets the HMAC key (32+ bytes). Unset, each
  process uses a random key, so a pending question does not survive a restart
  and cannot be answered on another replica. A shared key needs a database:
  without one the single-use record is per process, so the server logs an
  error and falls back to a per-process key. `appctl` reads it from
  `mcp.request_state_key` (`APP__MCP__REQUEST_STATE_KEY`, same value on every
  replica) and the answer window from `mcp.request_state_ttl_secs`
  (`APP__MCP__REQUEST_STATE_TTL_SECS`). A `requestState` sent with an older
  protocol version is rejected.

`make test_mcp_client_e2e` checks this against a real third-party client: it
starts `appctl serve` (auth on, throwaway SQLite) and drives `/mcp` with the
official TypeScript client (`@modelcontextprotocol/client`, pinned in
`crates/mcp/client_e2e/package.json`), whose driver answers `input_required`
rounds itself. It covers accept, decline and cancel, a tampered or foreign
`requestState`, a replayed final retry, a headless tool, a client without
elicitation, and a 2025-11-25 session (never elicited over HTTP). It needs the
npm registry for `bun install`, so it is not part of `make ci`.

For a host that misbehaves, `mcp.disable_enhancers` serves every tool headless
and `mcp.disable_apps` keeps enhancers but attaches no apps (env:
`APP__MCP__DISABLE_ENHANCERS=true`, `APP__MCP__DISABLE_APPS=true`).

Apps live in `crates/mcp/apps/<name>/` (bun + vite singlefile). The built
`dist/mcp-app.html` is committed and embedded with `include_str!`; `make
build_apps` rebuilds and `make test_apps` runs their tests.

## Not implemented yet

- Sampling and `roots/list` in rounds; only form elicitation is wired.
- `server.json` registry metadata, since nothing is published.
