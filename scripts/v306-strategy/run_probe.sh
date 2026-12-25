#!/usr/bin/env bash
# Drive ONE real turn of close-agent against the scripted endpoint and keep the
# raw stdout/stderr. Usage: run_probe.sh <close-binary> <stdout-log> [port]
set -u
BIN="$1"
OUT="$2"
PORT="$3"
if [ -z "$PORT" ]; then PORT=18081; fi
HERE="$(cd "$(dirname "$0")" && pwd)"
HOME_DIR="$(mktemp -d /tmp/close-v306-home.XXXXXX)"
DATA_DIR="$(mktemp -d /tmp/close-v306-data.XXXXXX)"
WORK_DIR="$(mktemp -d /tmp/close-v306-work.XXXXXX)"
REQ_LOG="$OUT.requests.jsonl"
: > "$REQ_LOG"

python3 "$HERE/fake_openai.py" "$PORT" "$REQ_LOG" "$WORK_DIR/missing.txt" &
SRV=$!
trap 'kill "$SRV" 2>/dev/null' EXIT
sleep 0.7

{
  echo "=== binary: $BIN"
  echo "=== home: $HOME_DIR"
  echo "=== work: $WORK_DIR"
  echo "=== port: $PORT"
  CLOSE_CODE_HOME="$HOME_DIR" CLOSE_CODE_DATA_DIR="$DATA_DIR" \
    "$BIN" models add --name e2e --base-url "http://127.0.0.1:$PORT/v1" \
    --model fake-model --wire openai --activate
  cd "$WORK_DIR" || exit 1
  echo "=== turn starts"
  CLOSE_CODE_HOME="$HOME_DIR" CLOSE_CODE_DATA_DIR="$DATA_DIR" \
    "$BIN" ask "Read the missing file until it works. Do not ask the user." \
    --provider e2e --steps 12 --trace
} >"$OUT" 2>&1
echo "wrote $OUT"
echo "requests: $(wc -l < "$REQ_LOG" | tr -d ' ')"
