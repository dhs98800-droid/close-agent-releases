#!/usr/bin/env bash
# =============================================================================
# M3 acceptance — repository map.
#
#   bash scripts/verify-m3.sh                       # everything (uses the
#                                                   # configured provider)
#   CLOSE_M3_PROVIDER="Local - qwen3.8-27b-uncensored:latest" \
#     bash scripts/verify-m3.sh                     # quota-free: local model
#   bash scripts/verify-m3.sh --no-live             # deterministic only
#
# Four claims, each with its own evidence:
#   1. 10k files → map in ≤2s, and the map fits ≤2k tokens (Close's estimator).
#   2. The map of THIS repository names the answer to the acceptance question
#      (close-gui/src/db.rs + set_session_pinned) — i.e. the answer is already
#      in the system prompt, before any tool call.
#   3. A real agent (local or cloud) touches the correct file within 3 steps.
#      "Steps" = tool calls, and the first hit is read from the per-call trace,
#      not from the step COUNT (which measures answering, not locating).
#   4. Control: the same question with the map DISABLED, to show what the map
#      buys.
#
# A provider quota/rate-limit error is reported as BLOCKED (exit 3): an
# exhausted account proves nothing about the map.
# =============================================================================
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

OUTDIR="${CLOSE_M3_OUT:-$ROOT/docs/verify/1.0.117}"
mkdir -p "$OUTDIR"
LOG="$OUTDIR/m3-map.log"
LIVE_LOG="$OUTDIR/m3-live.log"
CTRL_LOG="$OUTDIR/m3-live-no-map.log"
BIN="$ROOT/target/debug/close"
PROVIDER="${CLOSE_M3_PROVIDER:-}"
QUESTION="Where is the session pinned state defined? Give the file path and the symbol name. End with [DONE]."

GREEN=$'\033[32m'; RED=$'\033[31m'; YEL=$'\033[33m'; OFF=$'\033[0m'
ok()      { printf '%sPASS%s %s\n' "$GREEN" "$OFF" "$*"; }
bad()     { printf '%sFAIL%s %s\n' "$RED" "$OFF" "$*"; FAILED=1; }
blocked() { printf '%sBLOCKED%s %s\n' "$YEL" "$OFF" "$*"; BLOCKED=1; }
note()    { printf '%s..%s %s\n' "$YEL" "$OFF" "$*"; }
FAILED=0
BLOCKED=0
LIVE=1

for a in "$@"; do
  case "$a" in
    --no-live) LIVE=0 ;;
    *) echo "unknown arg: $a" >&2; exit 2 ;;
  esac
done

# Index of the first [tool] line that touches the target file (1-based).
first_hit() {
  awk '/^\[tool\]/ { n++; if (tolower($0) ~ /db\.rs/) { print n; exit } }' "$1"
}

note "unit tests (symbols, deps, budget, sampling, runtime skip)"
if cargo test -q -p close-core --lib repo_map 2>&1 | tee "$LOG" | grep -q "test result: ok"; then
  ok "repo_map unit tests"
else
  bad "repo_map unit tests — see $LOG"
fi

note "10k-file gate"
if cargo test -q -p close-core --test repo_map_10k -- --nocapture 2>&1 | tee "$LOG" | grep -q "test result: ok"; then
  LINE=$(grep -E "^10k: " "$LOG" | tail -1)
  ok "10k files: $LINE"
  ELAPSED=$(printf '%s' "$LINE" | sed -n 's/.*elapsed_ms=\([0-9]*\).*/\1/p')
  TOKENS=$(printf '%s' "$LINE" | sed -n 's/.*tokens=\([0-9]*\).*/\1/p')
  [ "${ELAPSED:-99999}" -lt 2000 ] && ok "generation ${ELAPSED}ms < 2000ms" || bad "generation ${ELAPSED}ms"
  [ "${TOKENS:-99999}" -le 2048 ] && ok "map ${TOKENS} tokens <= 2048" || bad "map ${TOKENS} tokens"
else
  bad "10k-file gate — see $LOG"
fi

note "this repository"
if [ ! -x "$BIN" ]; then cargo build -q -p close-cli || bad "cargo build -p close-cli"; fi
if "$BIN" map --dir . --print >"$OUTDIR/m3-repo.log" 2>&1; then
  head -1 "$OUTDIR/m3-repo.log"
  if grep -q 'close-gui/src/db.rs:.*set_session_pinned' "$OUTDIR/m3-repo.log"; then
    ok "the injected map names BOTH the file and the symbol (answer is at step 0)"
  else
    bad "the map does not carry set_session_pinned — the answer is not in context"
  fi
else
  bad "close map failed — see $OUTDIR/m3-repo.log"
fi

if [ "$LIVE" = 1 ]; then
  ARGS=(ask --trace)
  [ -n "$PROVIDER" ] && ARGS+=(--provider "$PROVIDER")

  note "live: first hit on the correct file (limit 3 tool calls)"
  : >"$LIVE_LOG"
  "${BIN}" "${ARGS[@]}" "$QUESTION" >"$LIVE_LOG" 2>&1
  if grep -qiE "insufficient quota|quota exceeded|FreeUsageLimitError|HTTP 403|Too many requests|HTTP 429|Authentication Fails" "$LIVE_LOG"; then
    blocked "provider quota/rate limit — the agent step count is UNVERIFIED ($LIVE_LOG)"
  elif ! grep -q "Answer:" "$LIVE_LOG"; then
    bad "live run produced no answer — see $LIVE_LOG"
  else
    HIT=$(first_hit "$LIVE_LOG")
    grep -q "close-gui/src/db.rs" "$LIVE_LOG" && ok "the answer names close-gui/src/db.rs" \
      || bad "the answer did not name close-gui/src/db.rs"
    if [ -z "$HIT" ]; then
      bad "no tool call touched close-gui/src/db.rs — see $LIVE_LOG"
    elif [ "$HIT" -le 3 ]; then
      ok "first hit at tool call #$HIT (limit 3)"
    else
      bad "first hit at tool call #$HIT (limit 3)"
    fi

    note "control: same question with the map disabled"
    : >"$CTRL_LOG"
    CLOSE_REPO_MAP_TOKENS=0 "${BIN}" "${ARGS[@]}" "$QUESTION" >"$CTRL_LOG" 2>&1
    HIT0=$(first_hit "$CTRL_LOG")
    printf '     with map: first hit #%s   without map: first hit #%s\n' "${HIT:-none}" "${HIT0:-none}"
  fi
fi

echo
if [ "$FAILED" = 0 ] && [ "$BLOCKED" = 0 ]; then
  printf '%sM3 OK%s  logs: %s\n' "$GREEN" "$OFF" "$OUTDIR"
elif [ "$FAILED" = 0 ]; then
  printf '%sM3 PARTIAL%s  deterministic parts pass; live check blocked by the provider\n' "$YEL" "$OFF"
  exit 3
else
  printf '%sM3 FAILED%s  logs: %s\n' "$RED" "$OFF" "$OUTDIR"
  exit 1
fi
