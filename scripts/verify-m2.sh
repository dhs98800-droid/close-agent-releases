#!/usr/bin/env bash
# =============================================================================
# M2 acceptance — real-browser accessibility workflow.
#
#   bash scripts/verify-m2.sh
#
# Runs one integration test that drives the ACTUAL headless Chrome against a
# local fixture page (ephemeral port, no mocks) and then checks the transcript
# for the five things the milestone promises:
#
#   1. snapshot returns refs
#   2. click/type by ref complete a login flow
#   3. wait_for(text|selector|url|network_idle) all match
#   4. console returns the page's console.error
#   5. network returns the 404, and a ref from an older snapshot is REFUSED
#
# If no Chromium-family browser is installed the test skips; this script then
# reports SKIP rather than PASS, because "no browser" proves nothing.
# =============================================================================
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

OUTDIR="${CLOSE_M2_OUT:-$ROOT/docs/verify/1.0.117}"
mkdir -p "$OUTDIR"
LOG="$OUTDIR/m2-browser.log"

GREEN=$'\033[32m'; RED=$'\033[31m'; YEL=$'\033[33m'; OFF=$'\033[0m'
ok()   { printf '%sPASS%s %s\n' "$GREEN" "$OFF" "$*"; }
bad()  { printf '%sFAIL%s %s\n' "$RED" "$OFF" "$*"; FAILED=1; }
skip() { printf '%sSKIP%s %s\n' "$YEL" "$OFF" "$*"; }
FAILED=0

cargo test -q -p close-core --test browser_flow -- --nocapture --test-threads=1 >"$LOG" 2>&1
STATUS=$?

if grep -q "browser unavailable, skipping" "$LOG"; then
  skip "no Chromium-family browser on this machine — acceptance NOT proven"
  echo "log: $LOG"
  exit 2
fi
if [ "$STATUS" -ne 0 ]; then
  bad "browser_flow test failed (exit $STATUS) — see $LOG"
  tail -25 "$LOG"
  exit 1
fi

grep -q "snapshot s[0-9]*: .*node(s)" "$LOG" && ok "snapshot produced refs" || bad "no snapshot line"
grep -q "clicked textbox \"Username\"" "$LOG" && ok "click resolved a ref to the real element" || bad "click by ref did not report the target"
grep -q 'focused field now {"tag":"INPUT","value":"ada"}' "$LOG" && ok "type inserted text into the focused field" || bad "typed value not observed"
grep -q "wait_for text matched" "$LOG" && ok "wait_for text matched" || bad "wait_for text"
grep -q "wait_for selector matched" "$LOG" && ok "wait_for selector matched" || bad "wait_for selector"
grep -q "wait_for url matched" "$LOG" && ok "wait_for url matched" || bad "wait_for url"
grep -q "wait_for network_idle matched" "$LOG" && ok "wait_for network_idle matched" || bad "wait_for network_idle"
grep -q "probe: console capture works" "$LOG" && ok "console captured the page's console.error" || bad "console.error missing"
grep -q "GET http://127.0.0.1:[0-9]*/missing -> 404" "$LOG" && ok "network captured the real 404" || bad "404 record missing"
grep -q "belongs to snapshot" "$LOG" && ok "stale ref refused with a readable snapshot error" || bad "stale ref was not refused"

echo
if [ "$FAILED" = 0 ]; then
  printf '%sM2 OK%s  log: %s\n' "$GREEN" "$OFF" "$LOG"
else
  printf '%sM2 FAILED%s  log: %s\n' "$RED" "$OFF" "$LOG"
  exit 1
fi
