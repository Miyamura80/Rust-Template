#!/usr/bin/env bash
# Teardown. Default: stop the services this harness started, leaving the e2e DB +
# API key on disk for fast re-runs. --reset also drops the e2e DB + cached key.
#   down.sh            # stop appctl serve, the ChatGPT app and xvfb
#   down.sh --reset    # also delete the e2e SQLite DB + cached API key
# The installed app, its profile and codex-home stay: MCP-Template's harness
# reuses them from the same $E2E_HOME.
set -u
source "$(dirname "$0")/lib.sh"
# Never this teardown shell or its ancestors (they can carry E2E_TAG too).
self_and_ancestors(){ local p=$$; while [ "${p:-0}" -gt 1 ]; do echo "$p"; p="$(awk '{print $4}' "/proc/$p/stat" 2>/dev/null)"; done; }
pids="$(harness_pids | grep -vxF -f <(self_and_ancestors) || true)"
[ -n "$pids" ] && kill -9 $pids 2>/dev/null
log "stopped test services (appctl serve/ChatGPT app/xvfb)"
if [ -e "$CODEX_HOME/config.toml.pre-e2e" ] || [ -L "$CODEX_HOME/config.toml.pre-e2e" ]; then
  mv -f "$CODEX_HOME/config.toml.pre-e2e" "$CODEX_HOME/config.toml" \
    || { log "FATAL: could not restore $CODEX_HOME/config.toml from config.toml.pre-e2e"; exit 1; }
  log "restored $CODEX_HOME/config.toml from its pre-e2e backup"
fi
if [ "${1:-}" = "--reset" ]; then
  rm -f "$E2E_DB" "$E2E_DB-shm" "$E2E_DB-wal" "$API_KEY_FILE" "$API_KEY_FILE.user"
  log "reset: dropped the e2e DB + cached API key (re-run up.sh to mint a new one)"
fi
echo "teardown complete"
