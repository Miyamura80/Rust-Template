#!/usr/bin/env bash
# Run one scenario end-to-end: drive the ChatGPT desktop app (Playwright over CDP,
# under xvfb-run) and assert the rendered ui:// iframe + tool round-trip. Exit 0 = PASS.
#   run_test.sh <scenario_name>          (resolves scenarios/<name>.json)
#   run_test.sh path/to/scenario.json
set -u
source "$(dirname "$0")/lib.sh"
arg="${1:?usage: run_test.sh <scenario_name|path.json>}"
scfile="$arg"; [ -f "$scfile" ] || scfile="$SCENARIO_DIR/${arg}.json"
[ -f "$scfile" ] || { echo "no scenario: $scfile"; exit 2; }
nm="$(basename "$scfile" .json)"
shot="$E2E_HOME/shot_${nm}.png"

echo "==================== SCENARIO: $nm ===================="
echo "playwright: $PLAYWRIGHT"

# Optional per-scenario data seeding: a "seed" key naming a script in this dir
# runs before the drive, so scenarios that change state (the notes scenarios
# add and delete rows) stay self-contained and re-runnable in any order.
seed_script="$(node -e 'console.log(JSON.parse(require("fs").readFileSync(process.argv[1],"utf8")).seed||"")' "$scfile")"
if [ -n "$seed_script" ]; then
  echo "---- seed: $seed_script ----"
  bash "$SCRIPT_DIR/$seed_script" >/dev/null || {
    echo "==================== $nm: FAIL (seed script failed) ===================="
    exit 1
  }
fi
# Drop this scenario's previous DOM readout: the oracle must only ever grade the
# pw_result this drive writes (the false-PASS hole). The tool-call record is
# fenced the same way inside pw_scenario.mjs, which snapshots the Codex session
# files before sending the prompt and records only the session file it creates.
rm -f "$E2E_HOME/pw_result_${nm}.json"

# Opt-in video (E2E_VIDEO=1): ffmpeg x11grab records the whole Xvfb display the
# drive runs on, to $E2E_HOME/video_<scenario>.mp4. (Playwright attached over CDP
# can't use recordVideo, so the display is recorded instead.)
SCREEN=1500x1000
video="$E2E_HOME/video_${nm}.mp4"
rm -f "$video"  # never report a stale video from an earlier run
record=0
if [ "${E2E_VIDEO:-}" = "1" ]; then
  if command -v ffmpeg >/dev/null; then record=1; else echo "WARN: E2E_VIDEO=1 but ffmpeg not found; not recording"; fi
fi

# Arguments are passed positionally (never spliced into the script string), so
# paths with quotes or spaces are safe.
DRIVE='
  scfile=$1 shot=$2 video=$3 record=$4 screen=$5
  if [ "$record" = 1 ]; then
    ffmpeg -loglevel error -y -f x11grab -video_size "$screen" -framerate 15 -i "$DISPLAY" \
      -c:v libx264 -preset veryfast -pix_fmt yuv420p -movflags +faststart "$video" </dev/null &
    ff=$!
  fi
  timeout 300 node "$SCRIPT_DIR/pw_scenario.mjs" "$scfile" "$shot"; rc=$?
  # SIGINT lets ffmpeg finalize the mp4 (moov atom) before exiting.
  [ -n "${ff:-}" ] && { kill -INT "$ff"; wait "$ff" 2>/dev/null; }
  exit $rc'

echo "---- drive the ChatGPT app (Playwright over CDP) ----"
env E2E_TAG="$E2E_TAG" xvfb-run -a --server-args="-screen 0 ${SCREEN}x24" \
  bash -c "$DRIVE" _ "$scfile" "$shot" "$video" "$record" "$SCREEN" 2>&1 | sed 's/^/  /'
drive_rc=${PIPESTATUS[0]}  # the drive's status, NOT sed's (a failed drive must fail the test)
[ -s "$video" ] && echo "video: $video"

if [ "$drive_rc" -ne 0 ]; then
  echo "---- drive FAILED (rc=$drive_rc) - not asserting ----"
  echo "shot: $shot"
  echo "==================== $nm: FAIL (drive did not complete) ===================="
  exit 1
fi

echo "---- assert (rendered iframe + tool round-trip) ----"
node "$SCRIPT_DIR/mcp_probe.mjs" assert "$scfile"
rc=$?
echo "shot: $shot"
echo "==================== $nm: $([ $rc -eq 0 ] && echo PASS || echo FAIL) ===================="
exit $rc
