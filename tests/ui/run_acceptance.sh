#!/bin/bash
# Close Agent 1.0.108 — real-browser acceptance run.
#
# Builds the app server, serves the REAL frontend from it, and drives the page
# in WebKit (the same engine the desktop shell uses) via tests/ui/wkcheck.
# Every step leaves a PNG snapshot so the UI can be inspected after the run.
#
#   ./tests/ui/run_acceptance.sh [steps.json] [outdir]
#
# Requires: cargo, Xcode CLT (swiftc), python3.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"
SCENARIO="${1:-$ROOT/tests/ui/gen_steps.py}"
OUTDIR="${2:-/tmp/ws-accept-$(date +%H%M%S)}"
STEPS="$OUTDIR/steps.json"
PORT="${CLOSE_TEST_PORT:-8912}"
TOKEN="${CLOSE_TEST_TOKEN:-accept107}"
mkdir -p "$OUTDIR/shots"
# A scenario may be a JSON file or a generator (python) that resolves absolute
# fixture paths at run time — the repository must stay free of personal paths.
case "$SCENARIO" in
  *.py) python3 "$SCENARIO" "$STEPS" ;;
  *)    STEPS="$SCENARIO" ;;
esac
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH"
# v1.0.109: isolate the run. Without this the server opened the REAL database
# (~/.local/share/close) and replayed the user's actual history into the page —
# a privacy smell and a source of non-deterministic failures (25 historical
# reasoning blocks, for instance).
export CLOSE_CODE_DATA_DIR="$OUTDIR/data"
mkdir -p "$CLOSE_CODE_DATA_DIR"

echo "== build =="
# v3.0.6 (I-78): honour CARGO_TARGET_DIR, so a worktree/CI run reuses the build
# the rest of the job already paid for instead of rebuilding into ./target.
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
cargo build -p close-gui >/dev/null 2>&1 || { cargo build -p close-gui; exit 1; }

echo "== start server on $PORT =="
CLOSE_NO_BROWSER=1 CLOSE_API_TOKEN="$TOKEN" CLOSE_GUI_PORT="$PORT" \
  nohup "$TARGET_DIR/debug/close-gui" > "$OUTDIR/server.log" 2>&1 &
SRV=$!
trap 'kill $SRV 2>/dev/null || true; rm -rf "$ROOT/tests/fixtures/generated"' EXIT

# The real bound port may differ from the requested one when it is busy.
for i in $(seq 1 60); do
  if grep -qE "server started" "$OUTDIR/server.log" 2>/dev/null; then break; fi
  sleep 0.2
done
ACTUAL=$(python3 - "$OUTDIR/server.log" <<'PY'
import re,sys
for line in open(sys.argv[1], errors="replace"):
    m = re.search(r"server started.*?127\.0\.0\.1:(\d+)", line)
    if m:
        print(m.group(1)); break
PY
)
[ -n "$ACTUAL" ] || { echo "server did not start"; cat "$OUTDIR/server.log"; exit 1; }
echo "   app on $ACTUAL"

# wkcheck binary
if [ ! -x "$ROOT/tests/ui/wkcheck" ] || [ "$ROOT/tests/ui/wkcheck.swift" -nt "$ROOT/tests/ui/wkcheck" ]; then
  echo "== build harness =="
  xcrun swiftc -O "$ROOT/tests/ui/wkcheck.swift" -o "$ROOT/tests/ui/wkcheck"
fi

echo "== drive =="
# wkcheck's exit code is information: 2 means it could not even load the page.
# `|| true` threw that away, so a run that drove nothing could still succeed.
set +e
"$ROOT/tests/ui/wkcheck" \
  --url "http://127.0.0.1:$ACTUAL/#token=$TOKEN" \
  --steps "$STEPS" \
  --shots "$OUTDIR/shots" \
  --out "$OUTDIR/report.json" 2> "$OUTDIR/harness.err"
WKRC=$?
set -e
if [ "$WKRC" -ne 0 ]; then
  echo "harness exited $WKRC; tail of $OUTDIR/harness.err:" >&2
  tail -5 "$OUTDIR/harness.err" >&2 || true
fi

python3 - "$OUTDIR/report.json" "$WKRC" <<'PY'
import json,sys
path, harness_rc = sys.argv[1], int(sys.argv[2])
try:
    d=json.load(open(path))
except Exception as e:
    print("no report:",e); raise SystemExit(1)
steps=d.get("steps") or []
bad=0
for s in steps:
    name=s.get("name")
    if s.get("error"):
        bad+=1
        print(f"  FAIL {name}: {s['error'][:300]}")
    else:
        r=s.get("result")
        txt=json.dumps(r, ensure_ascii=False)
        print(f"  ok   {name}: {txt[:180]}")
print(f"steps={len(steps)} failures={bad}")
logs=[l for l in d.get("logs",[]) if l.get("level") in ("error","uncaught","rejection")]
if logs:
    print("JS ERRORS:")
    for l in logs[:10]:
        print("  ", l.get("text","")[:300])
# An empty report is what a crashed page leaves behind: zero steps, zero
# failures -- and, until now, exit 0.
if not steps:
    print("EMPTY REPORT: the harness recorded no step at all -- that is a failure")
    raise SystemExit(1)
if harness_rc != 0:
    print(f"HARNESS FAILED: wkcheck exited {harness_rc}")
    raise SystemExit(1)
raise SystemExit(1 if bad or logs else 0)
PY
echo "artifacts: $OUTDIR"
