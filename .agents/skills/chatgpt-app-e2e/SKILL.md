---
name: chatgpt-app-e2e
description: Drive the real ChatGPT desktop app (Linux) as an MCP client, on GPT Luna via OpenRouter with no ChatGPT login, against appctl serve's /mcp to e2e test the MCP Apps, asserting the ui:// iframe renders and round-trips.
---

# ChatGPT-app end-to-end testing of the MCP Apps

Stands up the **official ChatGPT desktop app** (Linux .deb), whose built-in Codex
agent runs on **GPT Luna through OpenRouter** (`OPENROUTER_API_KEY`, no ChatGPT
login), with **`appctl serve`'s `/mcp`** wired in as a streamable-HTTP MCP server.
A short, human prompt is typed into the real GUI; Playwright drives it over CDP and
decides PASS/FAIL from two records the model cannot fake: the **rendered iframe
DOM** and the **tool calls in the Codex session rollout** the turn wrote.

This is the layer `crates/mcp/tests/apps_e2e.rs` (wire format, in-process) and the
app's vitest (component) deliberately don't cover: a real host fetching the
`ui://` resource, mounting it, and the iframe calling back through the host.
Ported from MCP-Template's skill of the same name.

```
  scenario JSON --short human prompt--> ChatGPT app (Codex agent, Linux .deb)
                                              | GPT Luna via openrouter.ai (no login)
                                              v
                                       appctl serve /mcp --> note_list + _meta.ui
                                              |              (ui://appctl/notes)
  Playwright over CDP: types, finds the       v
  app frame, drives `interact`,        sandboxed <webview> (Notes app)
  waits for Codex's `task_complete`           | callServerTool -> host -> /mcp
              assert: iframe DOM (pw_result) + tool calls ($CODEX_HOME/sessions/**.jsonl)
```

## Quickstart

```bash
cd .agents/skills/chatgpt-app-e2e/scripts   # or the symlink under .claude/skills/
export E2E_HOME="$HOME/chatgpt-e2e"         # working dir (default; override freely)
export OPENROUTER_API_KEY=...               # in the cloud env, the proxy can inject it

bash setup.sh                     # ONE TIME: download + extract the ChatGPT .deb (~500 MB; CHATGPT_INSTALL=apt for system-wide)
bash up.sh                        # build appctl, mint an API key, start appctl serve on :8765, write the app's Codex config
bash run_test.sh notes_render     # drive the GUI + assert -> PASS/FAIL, screenshot in $E2E_HOME
bash run_all.sh                   # run every scenario, print a summary
bash down.sh                      # stop what up.sh/run_test.sh started (down.sh --reset also drops the e2e DB + key)
```

`make test_apps_e2e` runs `up.sh && run_all.sh`, then `down.sh`. Each drive writes
`$E2E_HOME/shot_<scenario>.png` (the app) and `shot_<scenario>.host.png` (the
whole ChatGPT window). `E2E_VIDEO=1` also records `video_<scenario>.mp4` (ffmpeg
`x11grab` of the Xvfb display) when ffmpeg is installed; without it recording is skipped.

## Where this runs in the suite

Heavy tier, **not** in `make ci` (which stays Electron-free and makes no model calls):

- **Local / make:** `make test_apps_e2e` (after the one-time `setup.sh`).
- **cargo:** `crates/mcp/tests/chatgpt_app_e2e.rs` is `#[ignore]`d and a no-op
  unless `RUN_APPS_E2E=1`:
  `RUN_APPS_E2E=1 cargo test -p app-mcp --test chatgpt_app_e2e -- --ignored --nocapture`.
  It shells out to `up.sh`, `run_all.sh` and `down.sh`.
- **CI:** `.github/workflows/apps_e2e.yaml`, `workflow_dispatch` + weekly cron,
  installs the app with `setup.sh` (apt mode) and runs the cargo entry with the
  `OPENROUTER_API_KEY` repository secret.

## Preconditions

- Network: `persistent.oaistatic.com` (the .deb) and `openrouter.ai` (the model);
  `setup.sh` preflights both. For the app to render MCP Apps it also needs
  `ab.chatgpt.com` (feature gates) and `*.web-sandbox.oaiusercontent.com` (each
  MCP server's app frame lives on its own subdomain there). Without those the
  tool call works but the chat shows only the JSON result.
- `OPENROUTER_API_KEY` set (or proxy-injected); `cargo`, `node`, `xvfb-run`,
  Playwright (the repo's, or a global install). No Python, no uv.
- Install mode (`CHATGPT_INSTALL`, read by every script via `lib.sh`): `extract`
  (default) unpacks the .deb into `$E2E_HOME/app` with no root and needs the app's
  runtime libraries present (`setup.sh` checks with `ldd`); `apt` installs
  system-wide and pulls them in as Depends (CI).

## Sharing `$E2E_HOME` with MCP-Template

Both repos' harnesses default to `~/chatgpt-e2e` and reuse one install (`app/`,
`chatgpt-profile/`, `codex-home/`, `node_modules/ws`). What keeps them apart:

| Thing                            | MCP-Template                         | This repo                                  |
| -------------------------------- | ------------------------------------ | ------------------------------------------ |
| server                           | `mymcp-serve` on :8080               | `appctl serve` on :8765                    |
| DB / key                         | `mcp_template_e2e.db`, `api_key.txt` | `rust_template_e2e.db`, `rust_api_key.txt` |
| server log                       | `mcp-server.log`                     | `rust-server.log`                          |
| process tag (`E2E_TAG`)          | `chatgpt-e2e:$E2E_HOME`              | `chatgpt-e2e-rust:$E2E_HOME`               |
| MCP server name in `config.toml` | `mymcp`                              | `appctl`                                   |
| scenario files                   | `settings_*`, `gmail_*`, `pdf_*`     | `notes_*`                                  |

`configure_chatgpt.sh` rewrites `codex-home/config.toml` on every `up.sh`, so
whichever repo ran `up.sh` last owns the app's config; both write the same marker
line, so neither backs up the other's file as a developer config. Run one repo's
stack at a time: the app is single-instance on one profile and one CDP port.

## How the app runs without a login, and the server's auth

`CODEX_HOME` defaults to `$E2E_HOME/codex-home`, so a run never touches a real
`~/.codex`. `configure_chatgpt.sh` writes there: an `openrouter` model provider
(`wire_api = "responses"`), the `appctl` MCP server at `$MCP_URL` with the minted
key in an `X-API-KEY` header and tool approvals off, and a one-model
`model_catalog_json` cut out of the bundled codex binary (with `tool_mode = None`,
so MCP tools are called by their own names, and the picker keeps the model).

`up.sh` mints the key with the CLI-only `appctl call api_key_create` on a
throwaway SQLite file (`APP__DATABASE__URL`) and starts `appctl serve` with
`APP__AUTH__ENABLED=true`, so the host authenticates like a deployed client. The
key is cached in `rust_api_key.txt` (mode 600) and re-minted if it stops
authenticating (e.g. after the DB was dropped). Notes belong to the key's user,
so `seed_notes.sh` seeds them over REST as that user.

## How a scenario works

A scenario is JSON in `scripts/scenarios/<name>.json`:

```json
{
	"prompt": "show my appctl notes",
	"seed": "seed_notes.sh",
	"app_uri": "ui://appctl/notes",
	"expect": {
		"tool_called": "note_list",
		"tools_not_called": ["note_delete"],
		"round_trip": true,
		"app_rendered": true,
		"dom_contains": ["e2e-seed-note", "e2e-delete-target"],
		"interaction_rendered": true
	},
	"interact": {
		"click": { "selector": "button[aria-label='Delete e2e-delete-target']" },
		"expect_dom_contains": ["e2e-seed-note"],
		"expect_dom_absent": ["e2e-delete-target"]
	}
}
```

`app_uri` is checked against `/mcp`: `expect.tool_called` must declare it in
`_meta.ui.resourceUri`, and the rendered frame's `<title>` must match the HTML
served at that URI, so a leftover widget with the same text cannot pass.

- `prompt`: typed verbatim. Short and human, and it **names the server**
  ("appctl notes"): the app has its own tools (browser, computer use) and a bare
  "show my notes" can go to those. Avoid the word "app": "open my appctl notes
  app" made the model look for a window-opening tool, call nothing and reply in
  text. All three scenarios use "show my appctl notes"; the interaction is in
  `interact`, never in the prompt (a prompt that asks to add or delete invites
  the model to call `note_create` / `note_delete` itself).
- `seed`: a script in `scripts/` run before the drive. `seed_notes.sh` resets the
  e2e user's notes to exactly `e2e-seed-note` + `e2e-delete-target`, so every
  scenario starts from the same state and they run in any order.
- `expect` (graded by `mcp_probe.mjs`): `tool_called` + `round_trip` from the
  session rollout (substring match, so a server-qualified name still matches);
  `tools_not_called` fails the run if the **model** called a tool whose effect the
  iframe is supposed to cause; `app_rendered` + `dom_contains` from the rendered
  frame; `dom_absent` (default `["MCP error"]`) must not appear.
- `interact` (optional), inside the app frame: `fill` (`{selector, value}`),
  `check` (`{selector}`) and `click` (`{selector}` or `{text}`; text matching is
  for `click` only), then `expect_dom_contains`, `expect_selectors` and
  `expect_dom_absent` must all hold on the re-rendered DOM.
- `{{run}}` anywhere in the scenario becomes a token unique to the drive, so text
  the iframe writes cannot already be on screen from an earlier run.

| Scenario       | What it proves                                                                                                                 |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `notes_render` | the model calls `note_list`; the host fetches `ui://appctl/notes` and the frame shows the seeded notes                         |
| `notes_add`    | type `e2e-added-{{run}}`, click Add: `note_create` then `note_list` go app -> host -> `/mcp`, and the new note re-renders      |
| `notes_delete` | click "Delete e2e-delete-target": `note_delete` (a `Risk::Dangerous` tool) then `note_list` round-trip, and the row disappears |

The iframe's `callServerTool` bypasses the model, so those calls are not in the
rollout; the re-rendered DOM is the proof, and only the server's real response can
produce it (the `{{run}}` token exists only in the browser; the deleted row only
leaves after `note_list` comes back without it).

## Why a PASS can't be faked

- **Drive must render.** `pw_scenario.mjs` exits non-zero unless the app frame
  rendered with the expected DOM; `run_test.sh` checks it (`PIPESTATUS[0]`).
- **Records must be new.** `run_test.sh` deletes the scenario's old
  `pw_result_<name>.json` first, and `pw_scenario.mjs` snapshots the session files
  before sending the prompt and records only the one this turn created.

## A real model can take another path

GPT Luna decides the calls, so a run can fail without a bug: it may ask a
question instead of acting, or call `note_create` / `note_delete` itself (caught
by `tools_not_called`). Read the rollout (`node mcp_probe.mjs calls <session>`)
before filing a failure as a server or app bug. If the model keeps missing, put
the missing fact in the prompt rather than turning the prompt into instructions.

## Gotchas already handled (do not re-discover)

| Symptom                                                                | Cause, handled by                                                                                                                                   |
| ---------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------- |
| app frame never found, though the app log has `widget_frame_committed` | the app renders MCP Apps in an Electron `<webview>`, which Playwright's CDP attach skips: `cdp_webview_proxy.mjs` relabels webview targets as pages |
| `Cannot take screenshot with 0 width`                                  | the host briefly sizes the webview to 0 while laying out the reply: screenshots retry and never fail the drive                                      |
| in-frame click does nothing (no re-render, no error) | same 0-width webview, or a host column too narrow to show the button: after ~6s the driver dispatches the click on the element itself (`click_fallback: true` in `pw_result`); the app handler and its `callServerTool` still run for real |
| Playwright `_electron.launch` times out                                | app started with `--remote-debugging-port`, Playwright `connectOverCDP`                                                                             |
| first launch shows onboarding                                          | driver picks a role + Continue, then "Go to ChatGPT" / Skip                                                                                         |
| every launch after the first: "no CDP endpoint"                        | single-instance app: the driver kills its own app (by `--user-data-dir`) before and after each drive                                                |
| `/mcp` 401                                                             | the server entry must send the minted `X-API-KEY`; `up.sh` re-mints a stale key                                                                     |
| the model picks the app's default model                                | the one-model catalog (`configure_chatgpt.sh`)                                                                                                      |
| tool appears under a Codex-internal name                               | `tool_mode = None` in the catalog                                                                                                                   |

If a scenario fails with `app iframe NOT found`, grep the app log
(`shot_<name>.png.app.log`) for `mcp_app_sandbox.`: `widget_frame_committed`
means the host rendered and the driver missed it; `guest_load_failed` means a
host was blocked; no lines at all, with the tool call in the rollout, means the
host never tried (check the tool returned `_meta.ui`).

## Files

| File                         | Role                                                                                                                     |
| ---------------------------- | ------------------------------------------------------------------------------------------------------------------------ |
| `lib.sh`                     | paths/ports (`E2E_HOME`, `APPCTL`, `E2E_DB_URL`, `SRV_PORT`, `CODEX_HOME`, `CDP_PORT`), bounded waits, `api` REST helper |
| `setup.sh`                   | one-time: download + extract (or apt-install) the official .deb, install `ws`                                            |
| `up.sh` / `down.sh`          | idempotent stack bring-up / teardown                                                                                     |
| `configure_chatgpt.sh`       | `$CODEX_HOME/config.toml` + model catalog                                                                                |
| `seed_notes.sh`              | per-scenario fixture: the e2e user's two known notes                                                                     |
| `pw_scenario.mjs`            | the GUI driver (CDP, prompt, frame DOM assertion, `interact`, `task_complete` wait)                                      |
| `cdp_webview_proxy.mjs`      | CDP proxy exposing the app's `<webview>` guest to Playwright                                                             |
| `mcp_probe.mjs`              | assertion oracle: rendered frame (`pw_result`) + tool calls (session rollout)                                            |
| `run_test.sh` / `run_all.sh` | drive + assert one / all scenarios                                                                                       |
| `scenarios/notes_*.json`     | the scenarios above                                                                                                      |
