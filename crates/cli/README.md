# appctl: CLI, HTTP API and MCP server

`appctl` drives the shared `engine` command registry over three transports: the
CLI (`call`), the axum HTTP API (`serve`, REST under `/api/v1`), and MCP
(streamable HTTP at `/mcp` on the same port, or stdio via `appctl mcp`). `init`
onboards the template into a real project and `new` scaffolds a command.

The `cli`, `http-api` and `mcp` surfaces are cargo features (all on by default),
so `appctl init` can prune one and still leave a compiling binary.

## Build

```bash
cargo build -p appctl
```

## Subcommands

| Subcommand                  | What it does                                            |
| --------------------------- | ------------------------------------------------------- |
| `list`                      | Commands available on the CLI, with descriptions        |
| `call <cmd> --args '{...}'` | Run one command, print its output as JSON               |
| `serve [--host] [--port]`   | REST + MCP on one port (defaults from `APP__SERVER__*`) |
| `mcp`                       | MCP over stdio, for hosts that spawn a child process    |
| `new <name>`                | Scaffold `crates/engine/src/commands/<name>.rs`         |
| `init`                      | Rename, prune features, write `.env`                    |

```bash
appctl call ping
appctl call note_create --args '{"body":"hello"}'
appctl call api_key_create --args '{"user_id":"alice","scopes":["read_only"]}'
```

`call` prints the bare command output on success. On failure it prints
`error [CODE]: message` to stderr and exits 2 for caller errors
(`INVALID_INPUT`, `NOT_FOUND`, ...) and 1 for everything else.

## HTTP routes

```
GET  /healthz                    liveness (public)
GET  /api/v1/config              sanitized FrontendConfig (public, never secrets)
GET  /api/v1/commands            commands + JSON Schemas        (auth)
POST /api/v1/commands/{name}     body = Input, resp = Output    (auth)
*    /mcp                        MCP streamable HTTP            (auth)
```

See [`docs/content/docs/api.mdx`](../../docs/content/docs/api.mdx) for auth, idempotency and the error body.
