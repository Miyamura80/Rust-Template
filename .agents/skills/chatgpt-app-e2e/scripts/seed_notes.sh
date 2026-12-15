#!/usr/bin/env bash
# Per-scenario fixture (a scenario's "seed" key): reset the e2e user's notes to
# exactly two known rows, over REST as that user (notes are owned by the API
# key's user, so the CLI, which runs as `anonymous`, cannot seed them).
#   e2e-seed-note      what the render scenarios assert on
#   e2e-delete-target  what notes_delete clicks "Delete" on
# Every scenario starts from this state, so they run in any order and re-run.
set -euo pipefail
source "$(dirname "$0")/lib.sh"
# Drain in pages of 100 (note_list's max) until empty; bounded so a delete that
# silently fails cannot loop forever.
for _ in $(seq 50); do
  ids="$(api note_list '{"limit":100}' | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{for(const n of JSON.parse(s).notes)console.log(n.id)})')"
  [ -n "$ids" ] || break
  for id in $ids; do api note_delete "{\"id\":\"$id\"}" >/dev/null; done
done
for body in e2e-delete-target e2e-seed-note; do api note_create "{\"body\":\"$body\"}" >/dev/null; done
api note_list '{"limit":100}' | node -e 'let s="";process.stdin.on("data",d=>s+=d).on("end",()=>{const b=JSON.parse(s).notes.map(n=>n.body).sort().join(",");if(b!=="e2e-delete-target,e2e-seed-note"){console.error("seed mismatch: "+b);process.exit(1)}console.log("seeded: "+b)})'
