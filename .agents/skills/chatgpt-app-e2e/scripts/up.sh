#!/usr/bin/env bash
# Idempotent bring-up of the persistent e2e stack for THIS repo:
#   build appctl, mint an API key on a throwaway SQLite DB, start `appctl serve`
#   (REST /api/v1 + MCP /mcp, auth forced on), then write the app's Codex config.
# Xvfb + the app are NOT started here: xvfb-run + pw_scenario.mjs own them per test.
# Safe to re-run: only starts what's down.
set -u
source "$(dirname "$0")/lib.sh"

# 1) the binary under test (no-op when up to date; honors CARGO_TARGET_DIR)
if [ "${E2E_SKIP_BUILD:-0}" != 1 ]; then
  log "cargo build -p appctl"
  ( cd "$REPO" && cargo build -q -p appctl ) || { log "FATAL cargo build"; exit 1; }
fi
[ -x "$APPCTL" ] || { log "FATAL no appctl at $APPCTL (set APPCTL or CARGO_TARGET_DIR)"; exit 1; }

# 2) an API key for the e2e user, minted once with the CLI-only api_key_create
# (whoever runs appctl owns the DB; the key never travels over the network).
# Unrestricted scopes: the app calls note_create / note_delete back through /mcp.
mint_key(){
  log "minting e2e API key (appctl call api_key_create)"
  local args
  args="$(node -e 'console.log(JSON.stringify({user_id:process.argv[1],name:"chatgpt-app-e2e"}))' "$E2E_USER_ID")" \
    || { log "FATAL encoding api_key_create args"; exit 1; }
  ( umask 077; appctl_env "$APPCTL" call api_key_create --args "$args" \
    | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>console.log(JSON.parse(s).api_key))' \
    > "$API_KEY_FILE" ) || { log "FATAL api_key_create"; rm -f "$API_KEY_FILE"; exit 1; }
  chmod 600 "$API_KEY_FILE"
  grep -q '^sk_' "$API_KEY_FILE" || { log "FATAL: api_key_create produced no key"; rm -f "$API_KEY_FILE"; exit 1; }
  printf '%s' "$E2E_USER_ID" > "$API_KEY_FILE.user"
}
# Re-mint when the cached key belongs to another E2E_USER_ID (a key from another
# DB is caught by the 401 check in step 4).
{ [ -s "$API_KEY_FILE" ] && [ "$(cat "$API_KEY_FILE.user" 2>/dev/null)" = "$E2E_USER_ID" ]; } || mint_key

# 3) appctl serve on the e2e DB. dev_env stays the default; auth is forced on so
# the host authenticates exactly like a deployed client would.
# Only a server THIS harness started is ever reused (any other listener on the
# port, e.g. a dev server on your real DB, is a hard error: the scenarios seed
# and delete notes). One started from an older build is restarted, so scenarios
# never run against a stale binary or its stale embedded ui:// HTML, and one
# serving another E2E_DB_URL is restarted too. The binary is identified by content.
BIN_STAMP="$E2E_HOME/rust-server.bin-stamp"
bin_id(){ printf '%s %s\n' "$(sha256sum < "$APPCTL" | cut -c1-64)" "$E2E_DB_URL"; }
server_pid(){
  for p in $(harness_pids); do
    tr '\0' ' ' < "/proc/$p/cmdline" 2>/dev/null | grep -q -- "serve --host 127.0.0.1 --port $SRV_PORT" && echo "$p"
  done
}
if is_up_http "$SRV_URL/healthz"; then
  pid="$(server_pid | head -1)"
  [ -n "$pid" ] || { log "FATAL: port $SRV_PORT is held by a server this harness did not start (stop it or set SRV_PORT)"; exit 1; }
  if [ "$(cat "$BIN_STAMP" 2>/dev/null)" != "$(bin_id)" ]; then
    log "appctl rebuilt or E2E_DB_URL changed -> stopping stale server (pid $pid)"
    kill "$pid" 2>/dev/null
    for _ in $(seq 20); do is_up_http "$SRV_URL/healthz" || break; sleep 0.5; done
    is_up_http "$SRV_URL/healthz" && { log "FATAL: stale server on :$SRV_PORT did not stop"; exit 1; }
  fi
fi
if ! is_up_http "$SRV_URL/healthz"; then
  bin_id > "$BIN_STAMP"
  log "server down -> starting appctl serve on :$SRV_PORT"
  printf -v launch_cmd 'cd %q && exec env APP__DATABASE__URL=%q APP__AUTH__ENABLED=true %q serve --host 127.0.0.1 --port %q' \
    "$REPO" "$E2E_DB_URL" "$APPCTL" "$SRV_PORT"
  start_detached rust-server "$launch_cmd"
  wait_http "$SRV_URL/healthz" 60 1 && log "server healthy" || { log "FATAL server"; tail -12 "$E2E_HOME/rust-server.log"; exit 1; }
fi

# 4) auth must be enforced (no key -> 401), and the cached key must still
# authenticate (a dropped DB leaves a stale key file). The key is passed to curl
# from a file descriptor, never in its argv.
code="$(note_list_status none)"
[ "$code" = 401 ] || { log "FATAL: unauthenticated note_list returned $code, not 401; refusing to seed"; exit 1; }
if [ "$(note_list_status)" = 401 ]; then mint_key; fi

# 5) point the ChatGPT app's Codex agent at OpenRouter (GPT Luna) + appctl's /mcp
bash "$SCRIPT_DIR/configure_chatgpt.sh" || { log "FATAL configure_chatgpt"; exit 1; }

log "STACK READY"
printf 'healthz:%s note_list:%s\n' \
  "$(curl -s -o /dev/null -w '%{http_code}' --max-time 4 "$SRV_URL/healthz")" "$(note_list_status)"
