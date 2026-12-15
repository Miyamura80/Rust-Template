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
  identity and scopes reach the command exactly as on REST.
- The generated reference is `docs/content/docs/tools.mdx`
  (`make gen_tool_docs`; `make tool_surface_docs_check` fails on drift).

## Enhancers and apps

An `Enhancer` (`crates/mcp/src/enhancers/`) wraps one tool on MCP only:

- `tool.call()` runs the headless command once and caches the result.
- `tool.elicit::<T>()` asks the user mid-call when `tool.can_elicit()`
  (stdio and pre-2026-07-28 sessions only; never over HTTP).
- `tool.send_app(uri)` attaches a `ui://` MCP App when `tool.can_show_app()`.

If an enhancer fails, the server falls back to the headless result. It never
re-executes a mutating command: it reuses the cached result or returns the
error.

For a host that misbehaves, `mcp.disable_enhancers` serves every tool headless
and `mcp.disable_apps` keeps enhancers but attaches no apps (env:
`APP__MCP__DISABLE_ENHANCERS=true`, `APP__MCP__DISABLE_APPS=true`).

Apps live in `crates/mcp/apps/<name>/` (bun + vite singlefile). The built
`dist/mcp-app.html` is committed and embedded with `include_str!`; `make
build_apps` rebuilds and `make test_apps` runs their tests.

## Not implemented yet

- 2026-07-28 `InputRequiredResult` (elicitation without a back-channel), so
  elicitation over HTTP is skipped.
- OAuth resource-server metadata; the template uses API keys.
- `server.json` registry metadata, since nothing is published.
