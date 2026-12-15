#!/usr/bin/env bash
# Write $CODEX_HOME/config.toml (+ a one-model catalog) so the ChatGPT desktop app
# runs its Codex agent on GPT Luna through OpenRouter (no ChatGPT login), with this
# repo's `appctl serve` /mcp (the system under test) wired in as the `appctl`
# streamable-HTTP MCP server, authenticating with the minted API key.
#
#   OPENROUTER_API_KEY=... configure_chatgpt.sh      (up.sh runs it)
#
# Why the catalog: the app's model picker only offers models from its catalog and
# silently swaps in its default for an unknown `model`. The catalog is the app's
# own GPT-6-Luna entry from the codex binary, renamed to the OpenRouter alias,
# minus the OpenAI-only transport bits (websockets, priority tier).
#
# The file carries the same marker line as MCP-Template's harness, so the two
# repos can take turns on one $E2E_HOME: each rewrites the other's config instead
# of backing it up as a developer's own.
set -u
source "$(dirname "$0")/lib.sh"
: "${OPENROUTER_MODEL:=~openai/gpt-luna-latest}"
API_KEY="${API_KEY:-$(cat "$API_KEY_FILE" 2>/dev/null)}"
[ -n "$API_KEY" ] || { echo "FATAL: no API key (run up.sh first to mint one)"; exit 1; }
[ -n "${OPENROUTER_API_KEY:-}" ] || { echo "FATAL: OPENROUTER_API_KEY is not set"; exit 2; }
[ -x "$CODEX_BIN" ] || { echo "FATAL: $CODEX_BIN missing - run setup.sh"; exit 2; }
mkdir -p "$CODEX_HOME"
catalog="$CODEX_HOME/openrouter_models.json"

# The catalog is a JSON object embedded in the codex binary: find the "models"
# array that precedes the first "shell_type" key, then cut the object out by
# brace matching (strings and escapes respected).
# Extract into a temp file and rename it over the catalog only on success, so a
# failed extraction never leaves the current config pointing at a missing file.
tmp_catalog="$(mktemp "$CODEX_HOME/.openrouter_models.XXXXXX")" || { echo "FATAL: mktemp in $CODEX_HOME"; exit 1; }
trap 'rm -f "$tmp_catalog"' EXIT
node - "$CODEX_BIN" "$tmp_catalog" "$OPENROUTER_MODEL" <<'JS' || { echo "FATAL: model catalog extraction from $CODEX_BIN failed"; exit 1; }
const fs = require("node:fs");
const [binary, out, slug] = process.argv.slice(2);
const blob = fs.readFileSync(binary);
const anchor = blob.lastIndexOf('"models": [', blob.indexOf('"shell_type"'));
const start = blob.lastIndexOf("{", anchor);
const text = blob.subarray(start, start + 20_000_000).toString("utf8");
let depth = 0, inStr = false, esc = false, end = -1;
for (let i = 0; i < text.length && end < 0; i++) {
  const c = text[i];
  if (inStr) {
    if (esc) esc = false;
    else if (c === "\\") esc = true;
    else if (c === '"') inStr = false;
  } else if (c === '"') inStr = true;
  else if (c === "{") depth++;
  else if (c === "}" && --depth === 0) end = i + 1;
}
const luna = JSON.parse(text.slice(0, end)).models.find((m) => m.slug === "gpt-6-luna");
Object.assign(luna, {
  slug, display_name: "GPT Luna (OpenRouter)", description: "GPT Luna via OpenRouter",
  prefer_websockets: false, use_responses_lite: false, default_service_tier: null,
  service_tiers: [], additional_speed_tiers: [], priority: 1, default_reasoning_level: "low",
  // direct MCP calls; code mode routes them through a meta-tool by Codex-internal names
  tool_mode: null,
});
delete luna.available_in_plans;
fs.writeFileSync(out, JSON.stringify({ models: [luna] }, null, 1));
JS
[ -s "$tmp_catalog" ] || { echo "FATAL: could not build the model catalog from $CODEX_BIN"; exit 1; }
mv -f "$tmp_catalog" "$catalog" || { echo "FATAL: writing $catalog"; exit 1; }

# The API key goes in the X-API-KEY header appctl's auth middleware checks, not in
# the URL. If CODEX_HOME was overridden to a home holding a config this harness
# did not write (e.g. a real ~/.codex), keep a one-time backup first.
cfg="$CODEX_HOME/config.toml"
marker="# written by chatgpt-app-e2e configure_chatgpt.sh"
# The original entry is MOVED aside (a symlink stays a symlink, its target is
# never written), and the new config is written to a temp file and renamed over
# the path, so a link at $cfg is replaced rather than followed. down.sh moves
# the backup back.
if [ ! -e "$cfg.pre-e2e" ] && [ ! -L "$cfg.pre-e2e" ] \
   && { [ -L "$cfg" ] || { [ -s "$cfg" ] && ! head -1 "$cfg" | grep -qF "$marker"; }; }; then
  mv "$cfg" "$cfg.pre-e2e" || { echo "FATAL: could not back up $cfg"; exit 1; }
  echo "backed up existing $cfg -> $cfg.pre-e2e"
elif { [ -e "$cfg.pre-e2e" ] || [ -L "$cfg.pre-e2e" ]; } \
   && { [ -L "$cfg" ] || { [ -s "$cfg" ] && ! head -1 "$cfg" | grep -qF "$marker"; }; }; then
  # A backup from an earlier run AND a config this harness did not write: down.sh
  # would restore the old backup over it, so refuse rather than pick one.
  echo "FATAL: $cfg was not written by this harness and $cfg.pre-e2e already exists; move one aside"
  exit 1
fi

tmp_cfg="$(mktemp "$CODEX_HOME/.config.toml.XXXXXX")" || { echo "FATAL: mktemp in $CODEX_HOME"; exit 1; }
cat > "$tmp_cfg" <<TOML || { rm -f "$tmp_cfg"; echo "FATAL: writing $tmp_cfg"; exit 1; }
$marker
model_provider = "openrouter"
model = "$OPENROUTER_MODEL"
model_catalog_json = "$catalog"
approval_policy = "never"

# MCP Apps rendering is behind a Codex feature flag (\`codex features list\`:
# enable_mcp_apps). Without it the app logs the tool's ui:// resource in the
# rollout but shows the result as plain text.
[features]
enable_mcp_apps = true

[model_providers.openrouter]
name = "OpenRouter"
base_url = "https://openrouter.ai/api/v1"
env_key = "OPENROUTER_API_KEY"
wire_api = "responses"

[mcp_servers.$MCP_SERVER_NAME]
url = "$MCP_URL"
http_headers = { "X-API-KEY" = "$API_KEY" }
default_tools_approval_mode = "approve"
tool_timeout_sec = 300
TOML
chmod 600 "$tmp_cfg" && mv -f "$tmp_cfg" "$cfg" || { rm -f "$tmp_cfg"; echo "FATAL: writing $cfg"; exit 1; }
echo "configured: ChatGPT app -> OpenRouter $OPENROUTER_MODEL; MCP $MCP_SERVER_NAME -> $MCP_URL"
