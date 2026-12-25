#!/usr/bin/env bash
# =============================================================================
# M1 acceptance — Anthropic prompt caching / signed extended thinking /
# parallel tool calls.
#
#   bash scripts/verify-m1.sh              # local: unit + protocol tests only
#   bash scripts/verify-m1.sh --live       # + two real request rounds
#   bash scripts/verify-m1.sh --live --thinking
#
# Live mode needs a configured provider profile that speaks the NATIVE
# Anthropic wire. Override the defaults with:
#   CLOSE_M1_PROVIDER=claude-sonnet-5 CLOSE_M1_WIRE=anthropic \
#   CLOSE_M1_BASE_URL=https://relay.example/v1 bash scripts/verify-m1.sh --live
#
# The API key is read by the app from ~/.close-code/config.toml. This script
# never reads, prints or passes the key itself.
# =============================================================================
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

PROVIDER="${CLOSE_M1_PROVIDER:-claude-sonnet-5}"
WIRE="${CLOSE_M1_WIRE:-anthropic}"
BASE_URL="${CLOSE_M1_BASE_URL:-}"
BIN="$ROOT/target/debug/close"
OUTDIR="${CLOSE_M1_OUT:-$ROOT/docs/verify/1.0.117}"
mkdir -p "$OUTDIR"

GREEN=$'\033[32m'; RED=$'\033[31m'; YEL=$'\033[33m'; OFF=$'\033[0m'
ok()   { printf '%sPASS%s %s\n' "$GREEN" "$OFF" "$*"; }
bad()  { printf '%sFAIL%s %s\n' "$RED" "$OFF" "$*"; FAILED=1; }
note() { printf '%s..%s   %s\n' "$YEL" "$OFF" "$*"; }
FAILED=0

LOCAL=1
LIVE=0
THINKING=0
for a in "$@"; do
  case "$a" in
    --live)     LIVE=1 ;;
    --thinking) THINKING=1 ;;
    --local)    LOCAL=1 ;;
    *) echo "unknown arg: $a" >&2; exit 2 ;;
  esac
done

# ---------------------------------------------------------------------------
# 1. Local: the protocol contract is asserted against a real HTTP stub, so a
#    serialization regression cannot pass while every live request stays cold.
# ---------------------------------------------------------------------------
if [ "$LOCAL" = 1 ]; then
  note "unit + protocol tests"
  if cargo test -q -p close-core --lib providers::anthropic 2>&1 | tee "$OUTDIR/m1-unit.log" | grep -q "test result: ok"; then
    ok "anthropic unit tests (cache breakpoints, thinking replay, usage)"
  else
    bad "anthropic unit tests — see $OUTDIR/m1-unit.log"
  fi
  if cargo test -q -p close-core --test m1_protocol 2>&1 | tee "$OUTDIR/m1-wire.log" | grep -q "test result: ok"; then
    ok "wire test: 4 cache_control markers + cache usage over HTTP"
  else
    bad "wire test — see $OUTDIR/m1-wire.log"
  fi
  if cargo test -q -p close-core --lib sse_flushes_all_parallel_tool_calls_in_one_chunk 2>&1 \
      | tee "$OUTDIR/m1-parallel.log" | grep -q "test result: ok"; then
    ok "parallel: 3 tool_calls arrive in ONE chunk"
  else
    bad "parallel chunk test — see $OUTDIR/m1-parallel.log"
  fi
  if cargo test -q -p close-core --lib read_only_tools_run_in_parallel 2>&1 \
      | tee -a "$OUTDIR/m1-parallel.log" | grep -q "test result: ok"; then
    ok "parallel: read-only tools actually overlap (peak >= 2)"
  else
    bad "parallel overlap test — see $OUTDIR/m1-parallel.log"
  fi
fi

# ---------------------------------------------------------------------------
# 2. Live: two rounds. Round 1 either writes the cache or reads it; round 2
#    MUST read it, which is the literal acceptance wording.
# ---------------------------------------------------------------------------
cache_field() { sed -n "s/.*$1=\([0-9-]*\).*/\1/p" | tail -1; }

run_round() {
  local log="$1"
  local args=(--provider "$PROVIDER" --wire "$WIRE" --trace)
  [ -n "$BASE_URL" ] && args+=(--base-url "$BASE_URL")
  NO_COLOR=1 RUST_LOG=close_core::providers::anthropic=info \
    "$BIN" ask "${args[@]}" "Reply with the single word ok. Do not call any tool." \
    >"$log" 2>&1
}

if [ "$LIVE" = 1 ]; then
  if [ ! -x "$BIN" ]; then
    note "building close-cli"
    cargo build -q -p close-cli || bad "cargo build -p close-cli"
  fi
  note "live round 1/2 (provider=$PROVIDER wire=$WIRE)"
  run_round "$OUTDIR/m1-live-1.log"
  R1_READ=$(cache_field cache_read < "$OUTDIR/m1-live-1.log")
  R1_WRITE=$(cache_field cache_creation < "$OUTDIR/m1-live-1.log")
  note "  round1 cache_read=${R1_READ:-?} cache_creation=${R1_WRITE:-?}"

  note "live round 2/2"
  run_round "$OUTDIR/m1-live-2.log"
  R2_READ=$(cache_field cache_read < "$OUTDIR/m1-live-2.log")
  note "  round2 cache_read=${R2_READ:-?}"

  if [ -z "${R2_READ:-}" ]; then
    bad "round 2 printed no usage line — see $OUTDIR/m1-live-2.log"
  elif [ "$R2_READ" -gt 0 ] 2>/dev/null; then
    ok "prompt cache hit on round 2: cache_read_input_tokens=$R2_READ"
  else
    bad "round 2 cache_read=0 — the prefix was not cached (check the wire)"
  fi
  if [ "${R1_WRITE:-0}" -gt 0 ] 2>/dev/null || [ "${R1_READ:-0}" -gt 0 ] 2>/dev/null; then
    ok "round 1 populated or reused the cache (read=${R1_READ:-0} write=${R1_WRITE:-0})"
  else
    bad "round 1 reported neither a cache write nor a read"
  fi
fi

# ---------------------------------------------------------------------------
# 3. Live thinking: a prompt that FORCES a tool call. The wire log must show a
#    budget on request 1 and replayed blocks on the later requests; the API
#    rejecting a replay would surface as an error, not a settled turn.
# ---------------------------------------------------------------------------
if [ "$THINKING" = 1 ]; then
  note "live extended thinking (multi-round tool use)"
  LOG="$OUTDIR/m1-thinking.log"
  NO_COLOR=1 RUST_LOG=close_core::providers::anthropic=info \
    "$BIN" ask --provider "$PROVIDER" --wire "$WIRE" --reasoning --trace \
    ${BASE_URL:+--base-url "$BASE_URL"} \
    "Use read_file on close-core/src/lib.rs (limit 3 lines). Then state the CORE_VERSION value and end with [DONE]." \
    >"$LOG" 2>&1
  BUDGET=$(grep -c "thinking_budget=Some" "$LOG")
  REPLAYED=$(grep -o "replayed_thinking_blocks=[0-9]*" "$LOG" | grep -o "[0-9]*" | sort -n | tail -1)
  STEPS=$(cache_field steps < "$LOG")
  if [ "${BUDGET:-0}" -ge 2 ]; then
    ok "extended thinking requested on $BUDGET requests"
  else
    bad "thinking budget missing (requests with thinking=$BUDGET) — see $LOG"
  fi
  if [ "${REPLAYED:-0}" -ge 1 ]; then
    ok "signed thinking blocks replayed on later requests (max replayed=$REPLAYED)"
  else
    bad "no thinking block was replayed — the tool loop would 400 on a real API"
  fi
  if grep -q "Answer:" "$LOG" && ! grep -qi "Anthropic HTTP 400" "$LOG"; then
    ok "multi-round tool loop settled (steps=${STEPS:-?}) without a 400"
  else
    bad "the tool loop did not settle — see $LOG"
  fi
fi

echo
if [ "$FAILED" = 0 ]; then
  printf '%sM1 OK%s  logs: %s\n' "$GREEN" "$OFF" "$OUTDIR"
else
  printf '%sM1 FAILED%s  logs: %s\n' "$RED" "$OFF" "$OUTDIR"
  exit 1
fi
