#!/usr/bin/env bash
# =============================================================================
# M5 acceptance — syntax gate + bounded repair loop.
#
#   bash scripts/verify-m5.sh            # deterministic (no model calls)
#   bash scripts/verify-m5.sh --live     # + one real `close fix` run
#
# What is proven without any model:
#   1. a patch that does not parse is rolled back byte-identically, with a
#      readable "syntax error at file:line:col" reason;
#   2. a REAL failing `cargo test` is repaired inside the loop's contract
#      (the test command — not the model — decides when it is fixed);
#   3. a repeated failure stops the loop early, and
#   4. a non-converging model gets exactly 3 rounds and an explicit report.
#
# In tests 2–4 the "model" is scripted (it is a unit test of the loop), but the
# test runs and the compiler are real. `--live` replaces the scripted model with
# the configured one.
# =============================================================================
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

OUTDIR="${CLOSE_M5_OUT:-$ROOT/docs/verify/1.0.117}"
mkdir -p "$OUTDIR"
LOG="$OUTDIR/m5-gate.log"
LOOP_LOG="$OUTDIR/m5-loop.log"

GREEN=$'\033[32m'; RED=$'\033[31m'; YEL=$'\033[33m'; OFF=$'\033[0m'
ok()   { printf '%sPASS%s %s\n' "$GREEN" "$OFF" "$*"; }
bad()  { printf '%sFAIL%s %s\n' "$RED" "$OFF" "$*"; FAILED=1; }
note() { printf '%s..%s %s\n' "$YEL" "$OFF" "$*"; }
FAILED=0
LIVE=0
for a in "$@"; do
  case "$a" in
    --live) LIVE=1 ;;
    *) echo "unknown arg: $a" >&2; exit 2 ;;
  esac
done

note "syntax gate"
if cargo test -q -p close-core --lib verify 2>&1 | tee "$LOG" | grep -q "test result: ok"; then
  ok "Rust/Python gates: valid code passes, a dropped brace is located by line"
else
  bad "verify unit tests — see $LOG"
fi

note "repair loop (real cargo test, scripted model)"
if cargo test -q -p close-core --test repair_loop -- --test-threads=1 2>&1 | tee "$LOOP_LOG" | grep -q "test result: ok"; then
  ok "syntax-broken patch rolled back byte-identically"
  ok "real failing test fixed in 1 round"
  ok "repeated failure stops early (no third round)"
  ok "non-converging model: exactly 3 rounds, then an explicit report"
else
  bad "repair_loop — see $LOOP_LOG"
  tail -25 "$LOOP_LOG"
fi

if [ "$LIVE" = 1 ]; then
  note "live: close fix with the configured provider"
  WORK="$(mktemp -d)"
  mkdir -p "$WORK/src"
  cat >"$WORK/Cargo.toml" <<'TOML'
[package]
name = "m5_live_fixture"
version = "0.1.0"
edition = "2021"

[lib]
path = "src/lib.rs"
TOML
  cat >"$WORK/src/lib.rs" <<'RS'
pub fn total(values: &[i32]) -> i32 {
    let mut sum = 0;
    for v in values {
        sum -= *v;
    }
    sum
}

#[cfg(test)]
mod tests {
    #[test]
    fn sums_the_values() {
        assert_eq!(super::total(&[1, 2, 3]), 6);
    }
}
RS
  if [ ! -x "target/debug/close" ]; then cargo build -q -p close-cli || bad "build close-cli"; fi
  set +e
  PROV="${CLOSE_M5_PROVIDER:-}"
  CARGO_HOME="$OUTDIR/m5-cargo-home" CARGO_TARGET_DIR="$WORK/target" CARGO_NET_OFFLINE=true \
    ./target/debug/close fix --dir "$WORK" --test-cmd "cargo test -q" \
    ${PROV:+--provider "$PROV"} \
    "total() must ADD the values, not subtract them" >"$OUTDIR/m5-live.log" 2>&1
  RC=$?
  set -e
  head -3 "$OUTDIR/m5-live.log"
  if [ "$RC" -eq 0 ] && grep -q "fixed after" "$OUTDIR/m5-live.log"; then
    ok "live repair succeeded: $(grep -o 'fixed after [0-9]* round(s)' "$OUTDIR/m5-live.log" | head -1)"
  else
    bad "live repair did not finish (exit $RC) — see $OUTDIR/m5-live.log"
  fi
  rm -rf "$WORK"
fi

echo
if [ "$FAILED" = 0 ]; then
  printf '%sM5 OK%s  logs: %s\n' "$GREEN" "$OFF" "$OUTDIR"
else
  printf '%sM5 FAILED%s  logs: %s\n' "$RED" "$OFF" "$OUTDIR"
  exit 1
fi
