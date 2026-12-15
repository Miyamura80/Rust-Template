#!/usr/bin/env bash
# One-time provisioning of the ChatGPT desktop app (official Linux .deb) for e2e testing.
# Idempotent: skips the download/install when the app is already installed.
#   - the .deb comes from OpenAI's own package host (persistent.oaistatic.com)
#   - CHATGPT_INSTALL=extract (default): `dpkg-deb -x` into $E2E_HOME/app. No root,
#     no postinst, no apt repo added. Needs the app's runtime libraries present
#     already (the cloud image has them; setup.sh checks with ldd).
#   - CHATGPT_INSTALL=apt: system-wide install from OpenAI's signed apt repository
#     (CI runners), which pulls the libraries in as Depends. The repository key is
#     pinned below by fingerprint, so apt verifies the package; nothing unsigned
#     is installed as root. (extract mode downloads the .deb over HTTPS from the
#     same host without a signature check; it never runs as root or runs postinst.)
#   - no ChatGPT login: configure_chatgpt.sh (run by up.sh) points the app's Codex
#     agent at OpenRouter
#
# PRECONDITION: persistent.oaistatic.com and openrouter.ai reachable (preflighted below).
set -euo pipefail
source "$(dirname "$0")/lib.sh"
: "${CHATGPT_DEB_URL:=https://persistent.oaistatic.com/codex-app-prod/linux/deb/latest/chatgpt_amd64.deb}"
CHATGPT_APT_URI=https://persistent.oaistatic.com/codex-app-prod/linux/deb
# OpenAI's "Codex Linux Repository" signing key, as the package's own postinst
# installs it. Pinned by fingerprint: a different key is refused.
CHATGPT_APT_KEY_FPR=3BFA0E4AE8B8CC16A2D9BA684A3B4A566C4660E4
CHATGPT_APT_KEY_B64='mQINBGpypFUBEACi1Vvzq9pIpA6lj7chbqELuxJtVuzUzxrasa6ZU0yF4yhq7jf83YkJRHwbezBKeQyzJ5lkX0EhXS8aXxUhMAm3PFpAlwcInfKzmV7atJwvaxIw6RmdGYe9fBWKjTN/SmPIjtyxrTznZY97+TfD1AeGZpLaJ8fsnhrC+HkiN2TACiTocgpehFiP0OWK7mWZeTWnY2scpIYXP1Ro7nQv4KacmY4JacTQ7m/HM0Qej/3olhuEv2CwlMVWw57/oHhmTllfLDQOogFQyIVqaaR98y/Eu6cAabSfcsqAAZ2A8vfHYD27z28JvLO2PZEJd5ThlnX4Zqv0eIpZdBj//8Sl/MSqTshFZ1NDsRoqwdqw284X5MpnOJ4k4Sc2Se8tJxt/nCeibH3dJ504Fb1X/mnOqhCAQ6pVJz4RB5HRlFPSkxVPyag1v1m/7T4vie+OR4eqFQNz6mudrOoMmeVIfyL5fbe4cOr4fk/FyvEE2xMgkFatPqXn7vM9og+zremPCfwRAFpBPyX74VowFY7llcdaj/w8K5T8PzM14Hb3E4ZKizMluKmTvTq9WE1/eSQJLLQqXD5VmtmdUaC/VyE/1ZlIxcA1LWqvEQ327UXREvX/nHsrkKrl956WjzkiHFUTsD1NJ0dMfs+csOt8Furb5jZj+HsMmCm9jLdfz5b/4WKLPbvxIwARAQABtBZDb2RleCBMaW51eCBSZXBvc2l0b3J5iQJRBBMBCgA7FiEEO/oOSui4zBai2bpoSjtKVmxGYOQFAmpypFUCGwMFCwkIBwICIgIGFQoJCAsCBBYCAwECHgcCF4AACgkQSjtKVmxGYORlCQ/9FyikZo8HQcJBP9E/oXVPds/fQnIFB2qJR2z3DrfYEonNt/evSAySkPPq4/mEOjaI0pFlDDGSaps+FTcJFgoVRTasBIF7JJivvjW9ap8iWEbhhVLeIrFLbMLpUcTRntUx7R4fVMJ/1/cGn+NWZmNwS9ORorzSyCH0IAgCw1Xc3ZrjuMbFVjdToMC1TiXXCEmlYpQakmQ3Ay1cH0FHC2BBNn1MNVkJdPhpZIZCdhaMPHfYFpyopg8wFvZ5iIcvlbMgyuy8CPJVRWUcYy2dOhEOGnYJnXRPkE3E1hf8YOHNzRlduH896lT9qcEK2+fpLfrVGoc4zscLZ+Ey+Ko6iQRdVE1j67+wNR3hX8ukue574v1N/xxui575jumSE19lEj1sH4+P4gFHOtTbF0JhKKzLctbga0IAwTPKhnt3qzj1U5Yj/MZSuEVjrLhdRauOuFBXUclgyVf2w/lE85UUOdlcollsYA6Huq7xDamqf8SslZQGre3EI+lhpqJR1cOwDMUzzcl40uTyhrxXXd/bk4QSlhZbwHR25Pnt+ZMtWavlQWS0eDEV8djuXAURCmx5WOqAFB/TJe1mn5EvyWg4VFzrY/NVNOpzgY5+Xp7J28z7f637r712Eu9j4imVcdPigwS+jf/0f81i2o9b82Y26TN8+EtDLCY841MJ1lrjDrX/dno='
SUDO=""; [ "$(id -u)" -eq 0 ] || SUDO="sudo"

log "E2E_HOME=$E2E_HOME"
for t in xvfb-run node curl dpkg-deb $([ "$CHATGPT_INSTALL" = apt ] && echo gpg); do
  command -v "$t" >/dev/null || { log "FATAL missing tool: $t"; exit 1; }
done

# Preflight the two hosts the run needs, so a network-policy gap fails here, loudly.
for u in "$CHATGPT_DEB_URL" https://openrouter.ai/api/v1/models; do
  code=$(curl -sS -o /dev/null -w '%{http_code}' --max-time 20 -I "$u" 2>/dev/null || true)
  case "$code" in 2*|3*|405) ;; *) log "FATAL $u -> HTTP $code (add its host to the network allowlist)"; exit 1;; esac
done

deb="$E2E_HOME/chatgpt_amd64.deb"
if [ -x "$CHATGPT_BIN" ] && [ "${FORCE_REINSTALL:-0}" != 1 ]; then
  log "ChatGPT app present at $CHATGPT_DIR (FORCE_REINSTALL=1 to refresh)"
else
  if [ "$CHATGPT_INSTALL" = apt ]; then
    keyring=/usr/share/keyrings/chatgpt-archive-keyring.gpg
    tmpkey="$(mktemp)"; printf '%s' "$CHATGPT_APT_KEY_B64" | base64 -d > "$tmpkey"
    fpr="$(gpg --show-keys --with-colons "$tmpkey" 2>/dev/null | awk -F: '$1=="fpr"{print $10; exit}')"
    [ "$fpr" = "$CHATGPT_APT_KEY_FPR" ] || { log "FATAL apt key fingerprint $fpr != $CHATGPT_APT_KEY_FPR"; rm -f "$tmpkey"; exit 1; }
    $SUDO install -m 0644 "$tmpkey" "$keyring"; rm -f "$tmpkey"
    # Written once: an existing source (an operator may have edited or disabled it)
    # is left exactly as it is, also on a FORCE_REINSTALL refresh.
    sources=/etc/apt/sources.list.d/chatgpt.sources
    if [ -e "$sources" ]; then
      log "keeping existing $sources"
    else
      printf 'Types: deb\nURIs: %s\nSuites: stable\nComponents: main\nArchitectures: amd64\nSigned-By: %s\n' \
        "$CHATGPT_APT_URI" "$keyring" | $SUDO tee "$sources" >/dev/null
    fi
    log "installing chatgpt from $CHATGPT_APT_URI (signed; ~500 MB)"
    $SUDO apt-get update -qq
    $SUDO env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq chatgpt >"$E2E_HOME/apt_install.log" 2>&1 \
      || { log "FATAL apt install"; tail -8 "$E2E_HOME/apt_install.log"; exit 1; }
    # Codex sandboxes its shell tool with bubblewrap (it falls back to a bundled one).
    command -v bwrap >/dev/null || $SUDO env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq bubblewrap || true
    log "installed ChatGPT $(dpkg-query -W -f '${Version}' chatgpt) at $CHATGPT_DIR"
  else
    log "downloading $CHATGPT_DEB_URL (~500 MB)"
    curl -fsSL --retry 3 --max-time 900 -o "$deb" "$CHATGPT_DEB_URL"
    dpkg-deb -f "$deb" Package | grep -qx chatgpt || { log "FATAL $deb is not the chatgpt package"; exit 1; }
    rm -rf "$E2E_HOME/app" && mkdir -p "$E2E_HOME/app" && dpkg-deb -x "$deb" "$E2E_HOME/app"
    log "installed ChatGPT $(dpkg-deb -f "$deb" Version) at $CHATGPT_DIR"
  fi
fi
missing="$(ldd "$CHATGPT_BIN" 2>/dev/null | grep 'not found' || true)"
[ -z "$missing" ] || { log "FATAL missing runtime libraries (use CHATGPT_INSTALL=apt):"; echo "$missing"; exit 1; }
[ -x "$CODEX_BIN" ] || { log "FATAL bundled codex missing at $CODEX_BIN - the package layout changed"; exit 1; }
codex_ver="$("$CODEX_BIN" --version)" || { log "FATAL bundled codex at $CODEX_BIN does not run"; exit 1; }
log "codex: $codex_ver"
# ws: the WebSocket server behind cdp_webview_proxy.mjs (Node has no built-in one)
[ -f "$WS_MODULE" ] || npm install --prefix "$E2E_HOME" --no-save --silent ws@8 \
  || { log "FATAL npm install ws"; exit 1; }
log "SETUP DONE - next: bash up.sh"
