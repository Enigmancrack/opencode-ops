#!/usr/bin/env bash
# oc-floor — measure the prompt floor of a fresh OpenCode session.
#
# Floor = input + cache.read of the first step_finish. That is what you pay on
# *every* request before any work happens: skills catalog, AGENTS.md, MCP
# catalog, base prompt.
#
# Usage: oc-floor [model] [prompt]
#   model   optional. Omit to use OpenCode's configured model, or set OC_FLOOR_MODEL.
#   prompt  optional, default "OK".
set -u

MODEL="${1:-${OC_FLOOR_MODEL:-}}"
PROMPT="${2:-OK}"
TMP=$(mktemp "${TMPDIR:-/tmp}/oc-floor-XXXXXX.json")
trap 'rm -f "$TMP"' EXIT

if [ -n "$MODEL" ]; then
  timeout 300 opencode run --format json --archived --model "$MODEL" "$PROMPT" >"$TMP" 2>/dev/null
else
  timeout 300 opencode run --format json --archived "$PROMPT" >"$TMP" 2>/dev/null
fi

python3 - "$TMP" <<'PY'
import json, sys

steps = []
for ln in open(sys.argv[1], errors="replace"):
    ln = ln.strip()
    if not ln:
        continue
    try:
        d = json.loads(ln)
    except Exception:
        continue
    if d.get("type") == "step_finish":
        t = d.get("part", {}).get("tokens") or {}
        c = t.get("cache") or {}
        steps.append(t.get("input", 0) + c.get("read", 0))

if not steps:
    print("FLOOR: no step_finish — the run failed")
    raise SystemExit(1)

print(f"FLOOR(first step): {steps[0]:,} tok   | steps: {len(steps)} | max ctx: {max(steps):,}")
PY
