#!/usr/bin/env bash
# Shared helpers + paths for the ChatGPT-app e2e harness (Rust-Template edition).
# Ported from MCP-Template's chatgpt-app-e2e skill; drives the real ChatGPT
# desktop app against THIS repo's `appctl serve` (/mcp) and asserts its MCP Apps
# (crates/mcp/apps/*) render and round-trip inside the host.
#
# Encodes the sandbox lessons so callers never re-hit them:
#   - NEVER an unbounded curl: every wait is bounded.
#   - Sleep-free HTTP readiness via `curl --retry`.
#   - Detached services via `setsid ... & disown` so they survive across tool calls.
#
# Two roots:
#   SCRIPT_DIR : where these scripts live (the skill's scripts/ dir)
#   E2E_HOME   : working dir for the ephemeral stuff (the app, logs, shots, the
#                e2e SQLite DB). Default: $HOME/chatgpt-e2e, shared with
#                MCP-Template's harness: every file this one owns is prefixed
#                `rust_` (or scoped by scenario name) so the two never collide.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
: "${E2E_HOME:=$HOME/chatgpt-e2e}"
mkdir -p "$E2E_HOME"

# The repo under test: scripts/ -> skill -> skills -> .agents -> repo root.
: "${REPO:=$(cd "$SCRIPT_DIR/../../../.." && pwd)}"

# The ChatGPT desktop app (official .deb, installed by setup.sh) and its bundled
# Codex. They share CODEX_HOME: config.toml (written by configure_chatgpt.sh) and
# sessions/**.jsonl, the per-turn rollout mcp_probe.mjs reads the tool calls from.
# Isolated under $E2E_HOME so a run never touches a developer's real ~/.codex.
: "${CHATGPT_INSTALL:=extract}"   # extract: no root, into $E2E_HOME/app | apt: system-wide
if [ -z "${CHATGPT_DIR:-}" ]; then
  if [ "$CHATGPT_INSTALL" = apt ]; then CHATGPT_DIR=/usr/lib/chatgpt
  else CHATGPT_DIR="$E2E_HOME/app/usr/lib/chatgpt"; fi
fi
: "${CHATGPT_BIN:=$CHATGPT_DIR/ChatGPT}"
: "${CODEX_BIN:=$CHATGPT_DIR/resources/codex}"
: "${CODEX_HOME:=$E2E_HOME/codex-home}"
# The app's own profile (--user-data-dir): never shares the single-instance lock
# with a developer's real ChatGPT app, and teardown can find its helpers.
: "${CHATGPT_PROFILE:=$E2E_HOME/chatgpt-profile}"
# Every process this harness starts carries E2E_TAG in its environment; teardown
# kills those and nothing else. Distinct from MCP-Template's tag, so its down.sh
# never kills this repo's server (and vice versa).
: "${E2E_TAG:=chatgpt-e2e-rust:$E2E_HOME}"
: "${SCENARIO_DIR:=$SCRIPT_DIR/scenarios}"

# The server under test: `appctl serve` (REST /api/v1 + MCP /mcp on one port),
# on a throwaway SQLite file with API-key auth forced on.
: "${CARGO_TARGET_DIR:=$REPO/target}"
: "${APPCTL:=$CARGO_TARGET_DIR/debug/appctl}"
: "${E2E_DB:=$E2E_HOME/rust_template_e2e.db}"
: "${E2E_DB_URL:=sqlite://$E2E_DB?mode=rwc}"
: "${E2E_USER_ID:=e2e-user}"
: "${API_KEY_FILE:=$E2E_HOME/rust_api_key.txt}"
# The name the app knows the server by (config.toml [mcp_servers.<name>]); the
# prompts say it so the model picks this server over the app's own tools.
: "${MCP_SERVER_NAME:=appctl}"

# Ports. 8765, not appctl's default 8080, so a developer's own `make run` (or
# MCP-Template's harness on 8080) is left alone.
: "${CDP_PORT:=9333}"        # the app's --remote-debugging-port (Playwright attaches here)
: "${SRV_PORT:=8765}"
: "${SRV_URL:=http://127.0.0.1:$SRV_PORT}"
: "${MCP_URL:=$SRV_URL/mcp}"

# Playwright for pw_scenario.mjs: the repo's own install when there is one, else
# the global one (the cloud image ships it; CI installs it with npm -g).
if [ -z "${PLAYWRIGHT:-}" ]; then
  for cand in "$REPO/node_modules/playwright/index.js" \
              "$(npm root -g 2>/dev/null)/playwright/index.js"; do
    [ -f "$cand" ] && { PLAYWRIGHT="$cand"; break; }
  done
fi
: "${PLAYWRIGHT:=playwright}"
# `ws` for cdp_webview_proxy.mjs (the MCP App lives in a <webview> Playwright
# can't see directly); setup.sh installs it into $E2E_HOME.
: "${WS_MODULE:=$E2E_HOME/node_modules/ws/index.js}"

# First line of every config.toml configure_chatgpt.sh writes; down.sh only
# replaces a config that carries it.
CONFIG_MARKER="# written by chatgpt-app-e2e configure_chatgpt.sh"
export CONFIG_MARKER SCRIPT_DIR E2E_HOME REPO CHATGPT_INSTALL CHATGPT_DIR CHATGPT_BIN CODEX_BIN CODEX_HOME CHATGPT_PROFILE \
       SCENARIO_DIR CARGO_TARGET_DIR APPCTL E2E_DB E2E_DB_URL E2E_USER_ID API_KEY_FILE MCP_SERVER_NAME \
       CDP_PORT SRV_PORT SRV_URL MCP_URL PLAYWRIGHT WS_MODULE

log(){ echo "[$(printf '%(%H:%M:%S)T' -1)] $*"; }

# wait_http URL [tries] [delay]: sleep-free bounded readiness poll (curl does the waiting)
wait_http(){ curl -sf --retry "${2:-40}" --retry-delay "${3:-1}" --retry-connrefused --retry-all-errors --max-time 5 -o /dev/null "$1"; }
# is_up_http URL: single bounded check (up == not 000)
is_up_http(){ [ "$(curl -s -o /dev/null -w '%{http_code}' --max-time 4 "$1" 2>/dev/null)" != "000" ]; }
# start_detached NAME "CMD_STRING": long-lived service surviving the calling shell.
start_detached(){ setsid env E2E_TAG="$E2E_TAG" bash -c "$2" >"$E2E_HOME/${1}.log" 2>&1 & disown; log "started $1 (pid $!)"; }
# harness_pids: PIDs this harness started (E2E_TAG in their environment) plus the
# ChatGPT app's helpers (cleared environment, but they carry --user-data-dir).
harness_pids(){
  { grep -lzxFf <(printf '%s\n' "E2E_TAG=$E2E_TAG") /proc/[0-9]*/environ
    grep -lzxFf <(printf '%s\n' "--user-data-dir=$CHATGPT_PROFILE") /proc/[0-9]*/cmdline
  } 2>/dev/null | cut -d/ -f3 | sort -un
}
# appctl_env: the env every appctl invocation of this harness runs with.
appctl_env(){ env APP__DATABASE__URL="$E2E_DB_URL" APP__AUTH__ENABLED=true "$@"; }
# key_header: the auth header, read by curl from a file descriptor (-H @<(..)) so
# the key never appears in a process's argv (printf is a builtin).
key_header(){ printf 'X-API-KEY: %s\n' "$(< "$API_KEY_FILE")"; }
# note_list_status [none]: HTTP status of note_list with the cached key (or none).
note_list_status(){
  if [ "${1:-}" = none ]; then
    curl -s -o /dev/null -w '%{http_code}' --max-time 5 -X POST "$SRV_URL/api/v1/commands/note_list" \
      -H 'content-type: application/json' -d '{}'
  else
    curl -s -o /dev/null -w '%{http_code}' --max-time 5 -X POST "$SRV_URL/api/v1/commands/note_list" \
      -H @<(key_header) -H 'content-type: application/json' -d '{}'
  fi
}
# api POST: call a command over REST as the e2e user. Mutating commands need an
# Idempotency-Key; a fresh one per call keeps seeding re-runnable.
api(){ # api <command> <json>
  curl -sS --max-time 10 -X POST "$SRV_URL/api/v1/commands/$1" \
    -H @<(key_header) -H "content-type: application/json" \
    -H "Idempotency-Key: e2e-$1-$(date +%s%N)-$RANDOM" -d "$2"
}
