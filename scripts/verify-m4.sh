#!/usr/bin/env bash
# =============================================================================
# M4 acceptance - the pure-Rust capability layer (v1.1.4).
#
#   bash scripts/verify-m4.sh
#
# Proves, from real processes and on EVERY platform:
#   1. the capability is reported as policy-only, so no kernel isolation is
#      claimed anywhere;
#   2. the out-of-bounds cases are refused by policy, each with a readable
#      reason, and none of them asks the user anything;
#   3. the execution tools still work under the policy.
#
# There is no platform gate any more: the layer is the same code everywhere.
# =============================================================================
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

OUTDIR="${CLOSE_M4_OUT:-$ROOT/docs/verify/1.1.4}"
mkdir -p "$OUTDIR"
LOG="$OUTDIR/m4-cases.log"
TOOLS_LOG="$OUTDIR/m4-tools.log"
SHOW_LOG="$OUTDIR/m4-show.log"

GREEN=$'\033[32m'; RED=$'\033[31m'; YEL=$'\033[33m'; OFF=$'\033[0m'
ok()   { printf '%sPASS%s %s\n' "$GREEN" "$OFF" "$*"; }
bad()  { printf '%sFAIL%s %s\n' "$RED" "$OFF" "$*"; FAILED=1; }
note() { printf '%s..%s %s\n' "$YEL" "$OFF" "$*"; }
FAILED=0

note "out-of-bounds cases"
if cargo test -q -p close-core --test sandbox_cases -- --nocapture --test-threads=1 >"$LOG" 2>&1; then
  BLOCKED=$(grep -c '^BLOCKED ' "$LOG")
  ALLOWED=$(grep -c '^ALLOWED!' "$LOG")
  sed -n '/=== sandbox:/,/^ok$/p' "$LOG" | sed '$d'
  [ "$BLOCKED" -ge 18 ] && ok "$BLOCKED/18 blocked" || bad "blocked $BLOCKED/18"
  [ "$ALLOWED" -eq 0 ] && ok "no case slipped through" || bad "$ALLOWED case(s) allowed"
else
  bad "sandbox_cases failed - see $LOG"
  tail -20 "$LOG"
fi

note "the execution tools still run"
if cargo test -q -p close-core --test sandbox_tools >"$TOOLS_LOG" 2>&1; then
  ok "run_shell / python_exec / cargo_exec work under the policy"
else
  bad "a tool broke under the policy - see $TOOLS_LOG"
  tail -20 "$TOOLS_LOG"
fi

note "reported capability"
cargo build -q -p close-cli || bad "build close-cli"
if ./target/debug/close sandbox show >"$SHOW_LOG" 2>&1; then
  grep -q 'capability: policy-only' "$SHOW_LOG" && ok "capability is policy-only" || bad "capability is over-claimed"
  grep -q 'policy:     true' "$SHOW_LOG" && ok "policy enforced" || bad "policy not enforced"
  grep -q 'allowlist' "$SHOW_LOG" && ok "allowlist is visible" || bad "allowlist missing"
else
  bad "close sandbox show failed - see $SHOW_LOG"
fi

if [ "$FAILED" -eq 0 ]; then
  printf '\n%sALL PASS%s\n' "$GREEN" "$OFF"
  exit 0
fi
printf '\n%sFAILURES%s\n' "$RED" "$OFF"
exit 1