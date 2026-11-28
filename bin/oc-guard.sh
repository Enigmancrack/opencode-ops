#!/usr/bin/env bash
# oc-guard — watchdog for OpenCode system-prompt bloat.
#
# Measures the prompt floor of a fresh session and complains when it grows.
# A silent config/plugin/update can re-add hundreds of skill descriptions
# (~+28k tokens) and you pay for it on every request.
#
#   oc-guard            measure now, log, warn if above the limit
#   oc-guard --quiet    log only, no stdout (for timers)
#
# Install: ~/.config/systemd/user/oc-guard.{service,timer} (weekly).
set -uo pipefail

LOG_DIR="${XDG_STATE_HOME:-$HOME/.local/state}"
LOG="$LOG_DIR/oc-guard.log"
LIMIT="${OC_GUARD_LIMIT:-25000}"   # tokens; tune after you measure a known-good floor
FLOOR_BIN="${OC_FLOOR_BIN:-$HOME/.local/bin/oc-floor}"
QUIET=0
[[ "${1:-}" == "--quiet" ]] && QUIET=1

mkdir -p "$LOG_DIR"

if [[ ! -x "$FLOOR_BIN" ]]; then
  echo "$(date -Is) ERROR oc-floor not found at $FLOOR_BIN" >>"$LOG"
  exit 2
fi

OUT="$("$FLOOR_BIN" 2>/dev/null)"
FLOOR="$(printf '%s\n' "$OUT" | sed -n 's/.*FLOOR(first step)[^0-9]*\([0-9][0-9]*\).*/\1/p' | head -1)"
[[ -z "$FLOOR" ]] && FLOOR="$(printf '%s\n' "$OUT" | grep -oE '[0-9]{4,}' | sort -n | tail -1)"
[[ -z "$FLOOR" ]] && FLOOR=0

STATUS=ok
(( FLOOR > LIMIT )) && STATUS=HIGH
printf '%s floor=%s limit=%s status=%s\n' "$(date -Is)" "$FLOOR" "$LIMIT" "$STATUS" >>"$LOG"

if (( QUIET == 0 )); then
  printf 'oc-guard: floor=%s (limit %s) %s\n' "$FLOOR" "$LIMIT" "$STATUS"
  printf '%s\n' "$OUT"
fi

if [[ "$STATUS" == HIGH ]]; then
  MSG="OpenCode floor ${FLOOR} > ${LIMIT} — context grew again (skills catalog? AGENTS.md? MCP list?)."
  command -v notify-send >/dev/null && notify-send -u normal "OpenCode token guard" "$MSG" || true
  echo "$(date -Is) WARN $MSG" >>"$LOG"
  exit 1
fi
exit 0
