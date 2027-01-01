#!/usr/bin/env bash
# Show the chronology pack in a throwaway project. Nothing is committed,
# pushed or released: the script only asks the hook what it would decide.
set -euo pipefail

PHR="${1:-phr-mcp}"
case "$PHR" in */*) PHR="$(cd "$(dirname "$PHR")" && pwd)/$(basename "$PHR")" ;; esac
DEMO="$(mktemp -d "${TMPDIR:-/tmp}/phronesis-chronology.XXXXXX")"
trap 'rm -rf "$DEMO"' EXIT
mkdir "$DEMO/home" "$DEMO/project"
export HOME="$DEMO/home"
cd "$DEMO/project"
"$PHR" init --packs chronology >/dev/null 2>&1

ALL='["Mon","Tue","Wed","Thu","Fri","Sat","Sun"]'
calendar() { printf '{"version":1,"timezone":"UTC",%s}\n' "$1" >.phronesis/work-calendar.json; }

ask() {
  local out code=0
  out="$(printf '{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"%s"}}' "$1" |
    "$PHR" pre-check 2>&1)" || code=$?
  # Other starter rules may also comment on a commit; show this pack's part.
  out="$(grep -E 'work hours now|release freeze' <<<"$out" | head -n 1 || true)"
  case "$code" in
    2) echo "  $1 -> blocked" ;;
    0 | 1) echo "  $1 -> allowed" ;;
    *) echo "  $1 -> hook failed with exit $code" >&2; exit 1 ;;
  esac
  if [ -n "$out" ]; then echo "      $out"; fi
}

echo "1. Work hours, set to block"
calendar "\"work_hours\":{\"days\":$ALL,\"start\":\"00:00\",\"end\":\"24:00\"}"
ask "git commit -m demo"
ask "git status"

echo "2. Work hours, set to warn"
calendar "\"work_hours\":{\"days\":$ALL,\"start\":\"00:00\",\"end\":\"24:00\"},\"during_work_hours\":\"warn\""
ask "git commit -m demo"

echo "3. The same hours on a day off"
calendar "\"work_hours\":{\"days\":$ALL,\"start\":\"00:00\",\"end\":\"24:00\"},\"personal_vacation\":{\"$(date -u +%F)\":\"Made-up trip\"}"
ask "git commit -m demo"

echo "4. Release freeze"
calendar "\"work_hours\":{\"days\":[],\"start\":\"09:00\",\"end\":\"17:00\"},\"release_freeze\":[{\"days\":$ALL,\"start\":\"00:00\",\"end\":\"24:00\"}]"
ask "cargo publish"
ask "git push origin v1.2.3"
ask "git push origin my-topic"
