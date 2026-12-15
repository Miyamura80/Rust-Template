# Humans Should Test

Manual test cases that require real infrastructure, release artifacts, or human
judgement and cannot be automated in CI.

---

## Release binaries (cross-platform)

**Reference:** [`RELEASING.md`](RELEASING.md), `.github/workflows/release.yml`.

The release workflow builds `appctl` per platform; the produced binaries can't
be fully exercised in CI.

- [ ] **Downloaded binary runs** - On each target OS (macOS, Windows, Linux),
  download the release archive, extract `appctl`, and run `appctl --help`,
  `appctl call ping`, and `appctl call doctor`. Also start `appctl mcp` and
  confirm a stdio MCP host (e.g. MCP Inspector) lists the tools.
- [ ] **`serve` binds and shuts down** - Run `appctl serve`, hit
  `GET /healthz`, then send SIGINT/SIGTERM (Ctrl-C) and confirm it shuts down
  gracefully without a panic or hung socket.
- [ ] **Config via env** - Start with `APP__SERVER__PORT=9090` and confirm the
  server binds the overridden port; point `APP_CONFIG_PATH` at a file and
  confirm it loads.

## MCP in real hosts

- [ ] **Streamable HTTP** - Run `APP__DEV_ENV=prod appctl serve` (dev mode turns
  auth off), create a key with
  `appctl call api_key_create --args '{"user_id":"me"}'`, and connect a real
  MCP host to `http://127.0.0.1:<port>/mcp` with `Authorization: Bearer sk_...`.
  Confirm tools list and `note_create` / `note_list` work.
- [ ] **Notes app renders** - In a host that supports MCP Apps, call
  `note_list` and confirm the `ui://appctl/notes` iframe renders the notes.
- [ ] **Delete confirmation** - Over stdio, in a host that supports
  elicitation, create a note with `note_create`, call `note_delete` with its
  `id` and confirm the host asks before deleting;
  declining leaves the note in place.
- [ ] **`ask` with a real key** - Set `APP__GEMINI_API_KEY` (or the provider of
  `default_llm.default_model`) and run `appctl call ask --args '{"prompt":"hi"}'`.

## Docker image

- [ ] **Image builds and serves** - `docker build -t appctl .`, run it with
  `-p 8080:8080 -v appctl-data:/var/lib/appctl/data`, create a key with
  `docker exec <id> appctl call api_key_create --args '{"user_id":"me"}'`, and
  confirm `POST /api/v1/commands/note_list` works with that key. Restart the
  container and confirm notes survive.

## Frontend end-to-end (optional)

The optional frontend talks to `appctl serve` over `fetch`; the dev proxy and
live wiring are best verified in a browser.

- [ ] **Connectivity dot** - Run `appctl serve`, then `make dev`. Load the app:
  the header dot is green (`ping` succeeded) and the model name comes from
  `GET /api/v1/config`. Stop the server and reload - the dot goes red.
- [ ] **Settings panel** - Open settings; confirm the model/LLM/feature-flag
  values match `crates/config/global_config.yaml` (and that no secret/API-key
  value ever appears - it must be stripped by `FrontendConfig`).
- [ ] **Non-default port** - Run the server on a non-default port and start the
  dev server with `VITE_API_PROXY=http://127.0.0.1:<port>`; confirm the proxy
  still reaches the API.

## Onboarding prune (`appctl init`)

- [ ] **Pruned project builds** - In a scratch copy, run `appctl init` for each
  profile (`cli-only`, `server-only`, `cli+server`) and separately with the
  `--no-frontend` flag, then run `cargo build --workspace` and `make ci` in the
  initialized project and confirm it is green.
