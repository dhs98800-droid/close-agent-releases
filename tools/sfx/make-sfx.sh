#!/usr/bin/env bash
# Build a single-file, fully self-contained Windows exe:
#   <sfx-stub.exe> + [MAGIC 8B][len u64 LE][payload.zip]
# The stub extracts the payload to %LOCALAPPDATA%\CloseAgent\1.0.69 and launches it.
set -euo pipefail

STUB="$1"          # path to close-sfx.exe
PAYLOAD_ZIP="$2"   # path to the full windows app zip
OUT="$3"           # output single-file exe

[ -f "$STUB" ]       || { echo "missing stub: $STUB"; exit 1; }
[ -f "$PAYLOAD_ZIP" ] || { echo "missing payload: $PAYLOAD_ZIP"; exit 1; }

cp "$STUB" "$OUT"
cat "$PAYLOAD_ZIP" >> "$OUT"

# tail: magic(8) + len(u64 LE)
python3 - "$OUT" "$PAYLOAD_ZIP" <<'PY'
import struct, sys
out, payload = sys.argv[1], sys.argv[2]
n = __import__('os').path.getsize(payload)
with open(out, 'ab') as f:
    f.write(b'CLSFX001')
    f.write(struct.pack('<Q', n))
print(f"payload={n} bytes")
PY

echo "built: $OUT ($(du -h "$OUT" | cut -f1))"
