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
  out="$(grep -E 'Commits and pushes are not|prefers not to have|[Rr]elease freeze' <<<"$out" | head -n 1 || true)"
  case "$code" in
    2) echo "  $1 -> blocked" ;;
    0 | 1) echo "  $1 -> allowed" ;;
    *) echo "  $1 -> hook failed with exit $code" >&2; exit 1 ;;
  esac
  if [ -n "$out" ]; then echo "      $out"; fi
}

# Work hours that cover every minute, so the demo reads the same at any time.
HOURS="\"work_hours\":{\"days\":$ALL,\"start\":\"00:00\",\"end\":\"24:00\"}"
TODAY="\"days_off\":{\"$(date -u +%F)\":\"Made-up day off\"}"

echo "1. Commits allowed only outside work hours, and it is work hours"
calendar "$HOURS,\"allow_commits\":\"outside_work_hours\""
ask "git commit -m demo"
ask "git status"

echo "2. The same, set to warn"
calendar "$HOURS,\"allow_commits\":\"outside_work_hours\",\"when_not_allowed\":\"warn\""
ask "git commit -m demo"

echo "3. Commits allowed only during work hours, and it is work hours"
calendar "$HOURS,\"allow_commits\":\"during_work_hours\""
ask "git commit -m demo"

echo "4. A day off has no work hours: open all day in one mode, closed in the other"
calendar "$HOURS,\"allow_commits\":\"outside_work_hours\",$TODAY"
ask "git commit -m demo"
calendar "$HOURS,\"allow_commits\":\"during_work_hours\",$TODAY"
ask "git commit -m demo"

echo "5. Release freeze"
calendar "\"allow_commits\":\"anytime\",\"release_freeze\":[{\"days\":$ALL,\"start\":\"00:00\",\"end\":\"24:00\"}]"
ask "cargo publish"
ask "git push origin v1.2.3"
ask "git push origin my-topic"
