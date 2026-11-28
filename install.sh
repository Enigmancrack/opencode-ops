#!/usr/bin/env bash
# opencode-ops installer — builds oc-maint, installs the scripts and user units.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="${XDG_BIN_HOME:-$HOME/.local/bin}"
UNITS="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"

command -v cargo >/dev/null 2>&1 || { echo "error: cargo not found — https://rustup.rs" >&2; exit 1; }

mkdir -p "$BIN" "$UNITS"

echo "== build =="
( cd "$ROOT" && cargo build --release --locked --quiet )
install -m 0755 "$ROOT/target/release/oc-maint" "$BIN/oc-maint"

echo "== scripts =="
install -m 0755 "$ROOT/bin/oc-floor.sh" "$BIN/oc-floor"
install -m 0755 "$ROOT/bin/oc-guard.sh" "$BIN/oc-guard"
install -m 0755 "$ROOT/bin/oc-skill-trim.py" "$BIN/oc-skill-trim"

echo "== systemd --user =="
install -m 0644 "$ROOT/systemd/oc-maint.service" "$ROOT/systemd/oc-maint.timer" \
                "$ROOT/systemd/oc-guard.service" "$ROOT/systemd/oc-guard.timer" "$UNITS/"
systemctl --user daemon-reload
systemctl --user enable --now oc-maint.timer oc-guard.timer

echo
echo "installed: oc-maint, oc-floor, oc-guard, oc-skill-trim"
echo "try: oc-maint status && oc-floor"
