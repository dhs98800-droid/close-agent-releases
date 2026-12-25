#!/usr/bin/env bash
# =============================================================================
# M6 acceptance — the eval suite.
#
#   bash scripts/verify-m6.sh                      # uses the configured provider
#   CLOSE_M6_PROVIDER="Local - qwen3.8-27b-uncensored:latest" \
#     bash scripts/verify-m6.sh                    # quota-free
#
# Runs the suite TWICE and requires:
#   * |passes(run1) - passes(run2)| <= 1   (reproducibility), and
#   * the report's summary agrees with its own task list (the denominator is
#     computed from the tasks, not trusted from the summary), and
#   * counted > 0, and
#   * passed/counted >= CLOSE_M6_MIN_RATE (default 0.9).
#
# A task that is skipped (no provider, no browser, no UI toolchain) is excluded
# from both the numerator and the denominator: counting a skip as a failure
# would make the two runs disagree for a reason that has nothing to do with the
# code. But "0 counted" is NOT a pass, and neither is 0/7: comparing only the
# difference between two runs accepted an empty denominator and an all-red run
# as easily as 7/7.
# =============================================================================
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

OUTDIR="${CLOSE_M6_OUT:-$ROOT/docs/verify/1.0.117}"
mkdir -p "$OUTDIR"
R1="$OUTDIR/eval-1.json"
R2="$OUTDIR/eval-2.json"
PROV="${CLOSE_M6_PROVIDER:-}"
STEPS="${CLOSE_M6_STEPS:-8}"
MIN_RATE="${CLOSE_M6_MIN_RATE:-0.9}"

GREEN=$'\033[32m'; RED=$'\033[31m'; YEL=$'\033[33m'; OFF=$'\033[0m'
ok()   { printf '%sPASS%s %s\n' "$GREEN" "$OFF" "$*"; }
bad()  { printf '%sFAIL%s %s\n' "$RED" "$OFF" "$*"; FAILED=1; }
note() { printf '%s..%s %s\n' "$YEL" "$OFF" "$*"; }
FAILED=0

if [ ! -x "target/debug/close" ]; then cargo build -q -p close-cli || bad "build close-cli"; fi
BIN="./target/debug/close"
ARGS=(eval run --json)
PROV_ARG=()
[ -n "$PROV" ] && PROV_ARG=(--provider "$PROV")

run_once() { # $1 = output path
  local out="$1"
  # bash 3.2 + set -u rejects "${PROV_ARG[@]}" when the array is empty, so the
  # no-provider case (the documented default) gets its own branch.
  if [ ${#PROV_ARG[@]} -gt 0 ]; then
    "$BIN" "${ARGS[@]}" "$out" "${PROV_ARG[@]}" --steps "$STEPS" 2>&1 | tail -13
  else
    "$BIN" "${ARGS[@]}" "$out" --steps "$STEPS" 2>&1 | tail -13
  fi
}

note "run 1/2"
run_once "$R1"
note "run 2/2"
run_once "$R2"

if [ ! -s "$R1" ] || [ ! -s "$R2" ]; then
  bad "a report is missing ($R1 / $R2)"
  exit 1
fi

read_summary() { # $1 = file, $2 = label → "passed counted skipped"; exit 1 + reason when bogus
  python3 - "$1" "$2" <<'PY'
import json, sys
path, label = sys.argv[1], sys.argv[2]
try:
    d = json.load(open(path))
    s = d["summary"]
    tasks = d["tasks"]
except Exception as e:  # noqa: BLE001
    print("%s: cannot read %s: %s" % (label, path, e))
    raise SystemExit(1)

passed = sum(1 for t in tasks if t.get("passed") and not t.get("skipped"))
counted = sum(1 for t in tasks if not t.get("skipped"))
skipped = len(tasks) - counted
problems = []
if s.get("total") != len(tasks):
    problems.append("summary.total=%s but the report lists %d task(s)" % (s.get("total"), len(tasks)))
if s.get("counted") != counted:
    problems.append("summary.counted=%s but %d task(s) actually ran" % (s.get("counted"), counted))
if s.get("passed") != passed:
    problems.append("summary.passed=%s but %d task(s) passed" % (s.get("passed"), passed))
if s.get("skipped") != skipped:
    problems.append("summary.skipped=%s but %d task(s) were skipped" % (s.get("skipped"), skipped))
if counted <= 0:
    problems.append("counted=0: nothing was evaluated, so there is no result to report")
else:
    want = passed / counted
    if abs(float(s.get("pass_rate", -1)) - want) > 1e-6:
        problems.append("summary.pass_rate=%s is not %d/%d" % (s.get("pass_rate"), passed, counted))
if problems:
    print("%s: %s" % (label, "; ".join(problems)))
    raise SystemExit(1)
print(passed, counted, skipped)
PY
}

SUM1="$(read_summary "$R1" run1)" || { bad "$SUM1"; exit 1; }
SUM2="$(read_summary "$R2" run2)" || { bad "$SUM2"; exit 1; }
read -r P1 C1 S1 <<<"$SUM1"
read -r P2 C2 S2 <<<"$SUM2"

printf '     run1: %s/%s passed (%s skipped)\n' "$P1" "$C1" "$S1"
printf '     run2: %s/%s passed (%s skipped)\n' "$P2" "$C2" "$S2"

check_rate() { # $1 label, $2 passed, $3 counted → the rate, exit 1 when it misses MIN_RATE
  python3 - "$1" "$2" "$3" "$MIN_RATE" <<'PY'
import sys
label, passed, counted, minimum = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), float(sys.argv[4])
if counted < 1:
    print("%s: counted=0 -- a ratio with no denominator cannot pass" % label)
    raise SystemExit(1)
rate = passed / counted
text = "%s: %d/%d = %.0f%% (required %.0f%%)" % (label, passed, counted, rate * 100, minimum * 100)
if rate + 1e-9 < minimum:
    print(text)
    raise SystemExit(1)
print(text)
PY
}

if R="$(check_rate run1 "$P1" "$C1")"; then ok "$R"; else bad "$R"; fi
if R="$(check_rate run2 "$P2" "$C2")"; then ok "$R"; else bad "$R"; fi

DIFF=$(( P1 - P2 )); [ "$DIFF" -lt 0 ] && DIFF=$(( -DIFF ))
[ "$DIFF" -le 1 ] && ok "pass-count difference is $DIFF (limit 1)" || bad "pass counts differ by $DIFF"

# The report must carry the three numbers the milestone names.
python3 - "$R1" <<'PY'
import json,sys
d=json.load(open(sys.argv[1]))
s=d["summary"]
missing=[k for k in ("pass_rate","steps","tokens") if k not in s]
assert not missing, "summary lacks %s" % missing
kinds={t["kind"] for t in d["tasks"]}
lacking={"browser","ui","code"} - kinds
assert not lacking, "no task of kind %s" % sorted(lacking)
print("     kinds:", sorted(kinds), "| steps:", s["steps"], "| tokens:", s["tokens"])
PY
if [ $? -eq 0 ]; then
  ok "report carries pass_rate / steps / tokens, and all three kinds"
else
  bad "report is missing a required field or a task kind"
fi

echo
if [ "$FAILED" = 0 ]; then
  printf '%sM6 OK%s  reports: %s %s\n' "$GREEN" "$OFF" "$R1" "$R2"
else
  printf '%sM6 FAILED%s  reports: %s %s\n' "$RED" "$OFF" "$R1" "$R2"
  exit 1
fi
