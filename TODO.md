# TODO

## Future Improvements

- [x] Rename `src-tauri/src/config.rs` to `global_config.rs`.
- [x] Automate Knip: Run `.github/workflows/knip.yml` (create if needed) on PR and push.
- [x] Automate Link Check: Run `.github/workflows/link_check.yml` (create if needed) weekly.
- [ ] Test Organization: Separate flaky, fast, and nondeterministic tests in the Rust test suite.

## Technical Debt / Cleanup


## Server template

- [ ] 2026-07-28 `InputRequiredResult` so MCP elicitation works over HTTP
- [ ] OAuth 2.1 resource-server mode for `/mcp` (protected-resource metadata)
- [ ] `server.json` + registry publish once a package is released
- [ ] Rate limiting per API key
- [ ] Billing / usage metering (MCP-Template parity)
- [ ] Shell completions (`appctl completions bash/zsh/fish`)
