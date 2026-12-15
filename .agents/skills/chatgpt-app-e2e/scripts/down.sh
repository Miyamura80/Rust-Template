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
cfg="$CODEX_HOME/config.toml"
if [ -e "$cfg.pre-e2e" ] || [ -L "$cfg.pre-e2e" ]; then
  # Restore only over nothing or over this harness's own config: an unmarked
  # config (or a symlink) appeared after the backup, so keep both and say so.
  if [ ! -e "$cfg" ] && [ ! -L "$cfg" ] \
     || { [ -f "$cfg" ] && [ ! -L "$cfg" ] && head -1 "$cfg" | grep -qxF "$CONFIG_MARKER"; }; then
    mv -f "$cfg.pre-e2e" "$cfg" || { log "FATAL: could not restore $cfg from config.toml.pre-e2e"; exit 1; }
    log "restored $cfg from its pre-e2e backup"
  else
    log "NOT restoring: $cfg was not written by this harness; left it and $cfg.pre-e2e untouched"
  fi
fi
if [ "${1:-}" = "--reset" ]; then
  rm -f "$E2E_DB" "$E2E_DB-shm" "$E2E_DB-wal" "$API_KEY_FILE" "$API_KEY_FILE.user"
  log "reset: dropped the e2e DB + cached API key (re-run up.sh to mint a new one)"
fi
echo "teardown complete"
