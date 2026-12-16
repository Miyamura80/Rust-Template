# TODO

## Future Improvements

- [x] Rename `src-tauri/src/config.rs` to `global_config.rs`.
- [x] Automate Knip: Run `.github/workflows/knip.yml` (create if needed) on PR and push.
- [x] Automate Link Check: Run `.github/workflows/link_check.yml` (create if needed) weekly.
- [x] Test Organization: Separate flaky, fast, and nondeterministic tests in the Rust test suite.

## Technical Debt / Cleanup


## Server template

- [x] 2026-07-28 `InputRequiredResult` so MCP elicitation works over HTTP
- [x] OAuth 2.1 resource-server mode for `/mcp` (protected-resource metadata)
- [ ] `server.json` + registry publish once a package is released
- [x] Rate limiting per subject (API-key owner; all of one owner's keys share a bucket)
- [ ] Billing / usage metering (MCP-Template parity)
- [ ] Shell completions (`appctl completions bash/zsh/fish`)
- [ ] Shared rate-limit buckets across replicas (e.g. Redis)
- [ ] Optional JWT acceptance on `/api/v1`, with its own audience
- [ ] Live OAuth conformance run against a real authorization server
- [x] Run a real 2026-07-28 client through `input_required` rounds (`make test_mcp_client_e2e`, official TS client)
- [x] Same rounds with a second client (`make test_mcp_client_e2e_py`, official Python SDK) and a multi-question enhancer (`note_delete` without an `id`)
- [ ] Run both client e2e harnesses in an opt-in CI workflow (needs Bun and uv, plus a Rust build of `appctl`)
- [ ] rmcp's streamable-HTTP server answers a session `DELETE` with 202; the Python SDK expects 200/204 and logs "Session termination failed: 202" (the session is closed). Report upstream
- [ ] Sampling and `roots/list` in MRTR rounds (only form elicitation today)
- [ ] Run the nextest `fast` tier in CI
- [x] Notes app: responsive layout so Add/Delete fit a narrow host column
- [x] ChatGPT e2e: verify the rendered frame is the scenario's `ui://` app, not only its text
