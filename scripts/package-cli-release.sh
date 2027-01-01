#!/usr/bin/env bash
# =============================================================================
# Close Agent - package one cross-built CLI target into release artifacts
# =============================================================================
#
# Usage: scripts/package-cli-release.sh <linux-x86_64|linux-aarch64|windows-x86_64> \
#            [--from DIR] [--out DIR]
#
# Input (from scripts/build-cross-cli.sh, default --from is <repo>/dist):
#   Close-Agent-<ver>-linux-<arch>-cli       (+ -mcp when built)
#   Close-Agent-<ver>-windows-x64-cli.exe    (+ -mcp.exe when built)
#
# Output (into --out, default <repo>/dist):
#   Close-Agent-<ver>-linux-<arch>.tar.gz
#   Close-Agent-<ver>-linux-<arch>.deb        (python3 stdlib builder)
#   Close-Agent-<ver>-windows-x86_64.zip
#   SHA256SUMS.txt                            (recomputed for every Close-Agent-*)
#
# Templates live in scripts/linux-cli/ and scripts/windows-cli/. Everything is
# plain ASCII English. No signing and no upload happen here.
#
# Optional environment:
#   SOURCE_DATE_EPOCH=<unix seconds>   reproducible mtimes/timestamps
#   CLOSE_DEB_BUILDER=python|dpkg|auto choose the .deb builder (default auto:
#                                      dpkg-deb when available, else python3)
# =============================================================================
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

TARGET="${1:-}"
[ -n "$TARGET" ] || { echo "usage: scripts/package-cli-release.sh <linux-x86_64|linux-aarch64|windows-x86_64> [--from DIR] [--out DIR]" >&2; exit 2; }
shift
FROM="$ROOT/dist"
OUT="$ROOT/dist"
while [ $# -gt 0 ]; do
  case "$1" in
    --from) FROM="${2:-}"; shift 2 ;;
    --out) OUT="${2:-}"; shift 2 ;;
    -h|--help) sed -n '2,24p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done
case "$TARGET" in
  linux-x86_64|linux-aarch64|windows-x86_64) ;;
  *) echo "ERROR: unknown target $TARGET" >&2; exit 2 ;;
esac

VER="$(grep -m1 -E '^version[[:space:]]*=' Cargo.toml | sed -E 's/.*"([0-9][^"]*)".*/\1/')"
[ -n "$VER" ] || { echo "ERROR: cannot read the workspace version" >&2; exit 1; }
GIT_HASH="$(git -C "$ROOT" rev-parse --short=12 HEAD 2>/dev/null || echo unknown)"
if [ -n "$(git -C "$ROOT" status --porcelain 2>/dev/null || true)" ]; then GIT_DIRTY=true; else GIT_DIRTY=false; fi

# Reproducible packaging (v5.3.1, B-10): set SOURCE_DATE_EPOCH and every
# generated artifact uses that instant instead of the wall clock - file
# mtimes (touch), tar mtimes, gzip -n, the fixed zip timestamps and
# build-info.json - so the same inputs yield byte-identical outputs.
# Without SOURCE_DATE_EPOCH the build records the current time and is NOT
# claimed reproducible.
EPOCH="${SOURCE_DATE_EPOCH:-$(date -u +%s)}"
# Export the resolved epoch so external builders (dpkg-deb) are reproducible
# even when the caller did not set SOURCE_DATE_EPOCH themselves.
export SOURCE_DATE_EPOCH="$EPOCH"
DEB_BUILDER="${CLOSE_DEB_BUILDER:-auto}"
case "$DEB_BUILDER" in
  auto|python|dpkg) ;;
  *) echo "ERROR: CLOSE_DEB_BUILDER must be auto, python or dpkg (got $DEB_BUILDER)" >&2; exit 2 ;;
esac
read -r BUILT_AT TOUCH_TS ZIP_EPOCH <<EOF_VARS
$(python3 - "$EPOCH" <<'PY_EPOCH'
import sys, time
epoch = int(sys.argv[1])
# built_at and zip timestamps are UTC (gmtime); touch -t reads LOCAL time,
# so TOUCH_TS must be formatted from localtime(epoch) to land on the epoch.
print(time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(epoch)),
      time.strftime("%Y%m%d%H%M.%S", time.localtime(epoch)),
      epoch)
PY_EPOCH
)
EOF_VARS
command -v python3 >/dev/null 2>&1 || { echo "ERROR: python3 is required for zip/deb packaging" >&2; exit 1; }
verify_arch() { # <binary> <triple>
  python3 "$ROOT/scripts/verify-binary-arch.py" "$1" "$2"
}
mkdir -p "$OUT"
FROM="$(cd "$FROM" && pwd)"
OUT="$(cd "$OUT" && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

render() { # <template> <dest>
  sed -e "s|@VERSION@|$VER|g" \
      -e "s|@ARCH@|$ARCH|g" \
      -e "s|@TRIPLE@|$TRIPLE|g" \
      -e "s|@GIT_HASH@|$GIT_HASH|g" "$1" > "$2"
}

write_build_info() { # <dest>
  cat > "$1" <<JSON
{
  "version": "$VER",
  "target": "$TRIPLE",
  "git_hash": "$GIT_HASH",
  "git_dirty": "$GIT_DIRTY",
  "built_at": "$BUILT_AT",
  "built_by": "scripts/package-cli-release.sh",
  "package": "cli"
}
JSON
}

if [ "$TARGET" = "windows-x86_64" ]; then
  ARCH=x64
  TRIPLE=x86_64-pc-windows-gnu
  SRC_CLI="$FROM/Close-Agent-$VER-windows-x64-cli.exe"
  SRC_MCP="$FROM/Close-Agent-$VER-windows-x64-mcp.exe"
  [ -f "$SRC_CLI" ] || { echo "ERROR: missing $SRC_CLI (run scripts/build-cross-cli.sh windows-x86_64)" >&2; exit 1; }
  verify_arch "$SRC_CLI" "$TRIPLE"
  [ -f "$SRC_MCP" ] && verify_arch "$SRC_MCP" "$TRIPLE"
  STAGE="close-agent-$VER-windows-x86_64"
  mkdir -p "$TMP/$STAGE"
  cp -f "$SRC_CLI" "$TMP/$STAGE/close.exe"
  [ -f "$SRC_MCP" ] && cp -f "$SRC_MCP" "$TMP/$STAGE/close-mcp.exe"
  render "$ROOT/scripts/windows-cli/README.txt" "$TMP/$STAGE/README.txt"
  cp -f "$ROOT/scripts/windows-cli/install.ps1" "$TMP/$STAGE/install.ps1"
  cp -f "$ROOT/LICENSE" "$TMP/$STAGE/LICENSE"
  write_build_info "$TMP/$STAGE/build-info.json"
  find "$TMP/$STAGE" -exec touch -t "$TOUCH_TS" {} +
  ZIP="$OUT/Close-Agent-$VER-windows-x86_64.zip"
  ZIP_EPOCH="$ZIP_EPOCH" python3 - "$TMP" "$ZIP" "$STAGE" <<'PY'
import os, sys, time, zipfile
root, out, stage = sys.argv[1], sys.argv[2], sys.argv[3]
base = os.path.join(root, stage)
when = time.gmtime(int(os.environ.get("ZIP_EPOCH", "0")))[:6]
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    for dirpath, dirnames, filenames in os.walk(base):
        dirnames.sort()
        for fn in sorted(filenames):
            full = os.path.join(dirpath, fn)
            rel = os.path.relpath(full, root).replace(os.sep, "/")
            zi = zipfile.ZipInfo(rel, date_time=when)
            zi.external_attr = 0o644 << 16
            zi.compress_type = zipfile.ZIP_DEFLATED
            with open(full, "rb") as fh:
                z.writestr(zi, fh.read())
print(out)
PY
  echo "package: $ZIP ($(wc -c < "$ZIP" | tr -d ' ') bytes)"
else
  case "$TARGET" in
    linux-x86_64)  ARCH=x86_64;  TRIPLE=x86_64-unknown-linux-gnu; DEB_ARCH=amd64 ;;
    linux-aarch64) ARCH=aarch64; TRIPLE=aarch64-unknown-linux-gnu; DEB_ARCH=arm64 ;;
  esac
  SRC_CLI="$FROM/Close-Agent-$VER-linux-$ARCH-cli"
  SRC_MCP="$FROM/Close-Agent-$VER-linux-$ARCH-mcp"
  [ -f "$SRC_CLI" ] || { echo "ERROR: missing $SRC_CLI (run scripts/build-cross-cli.sh $TARGET)" >&2; exit 1; }
  verify_arch "$SRC_CLI" "$TRIPLE"
  [ -f "$SRC_MCP" ] && verify_arch "$SRC_MCP" "$TRIPLE"
  STAGE="close-agent-$VER-linux-$ARCH"
  mkdir -p "$TMP/$STAGE"
  cp -f "$SRC_CLI" "$TMP/$STAGE/close"
  chmod 755 "$TMP/$STAGE/close"
  if [ -f "$SRC_MCP" ]; then
    cp -f "$SRC_MCP" "$TMP/$STAGE/close-mcp"
    chmod 755 "$TMP/$STAGE/close-mcp"
  fi
  render "$ROOT/scripts/linux-cli/README.md" "$TMP/$STAGE/README.md"
  render "$ROOT/scripts/linux-cli/install.sh" "$TMP/$STAGE/install.sh"
  cp -f "$ROOT/scripts/linux-cli/uninstall.sh" "$TMP/$STAGE/uninstall.sh"
  chmod 755 "$TMP/$STAGE/install.sh" "$TMP/$STAGE/uninstall.sh"
  cp -f "$ROOT/LICENSE" "$TMP/$STAGE/LICENSE"
  write_build_info "$TMP/$STAGE/build-info.json"
  find "$TMP/$STAGE" -exec touch -t "$TOUCH_TS" {} +

  TAR="$OUT/Close-Agent-$VER-linux-$ARCH.tar.gz"
  # Sorted entry list, no directory traversal order, gzip -n (no name/mtime
  # in the gzip header): the archive depends only on the staged bytes.
  ( cd "$TMP" && find "$STAGE" -print | LC_ALL=C sort \
      | COPYFILE_DISABLE=1 tar --no-recursion --no-xattrs -cf - -T - | gzip -n > "$TAR" )
  echo "package: $TAR ($(wc -c < "$TAR" | tr -d ' ') bytes)"

  DEB="$OUT/Close-Agent-$VER-linux-$ARCH.deb"
  use_dpkg=0
  if [ "$DEB_BUILDER" = dpkg ]; then
    command -v dpkg-deb >/dev/null 2>&1 || { echo "ERROR: CLOSE_DEB_BUILDER=dpkg but dpkg-deb is not installed" >&2; exit 1; }
    use_dpkg=1
  elif [ "$DEB_BUILDER" = auto ] && command -v dpkg-deb >/dev/null 2>&1; then
    use_dpkg=1
  fi
  if [ "$use_dpkg" = 1 ]; then
    DEBROOT="$TMP/debroot"
    mkdir -p "$DEBROOT/DEBIAN" "$DEBROOT/opt/close-agent" "$DEBROOT/usr/bin"
    cp -f "$TMP/$STAGE/close" "$DEBROOT/opt/close-agent/close"
    [ -f "$TMP/$STAGE/close-mcp" ] && cp -f "$TMP/$STAGE/close-mcp" "$DEBROOT/opt/close-agent/close-mcp"
    for f in README.md LICENSE build-info.json; do cp -f "$TMP/$STAGE/$f" "$DEBROOT/opt/close-agent/$f"; done
    find "$DEBROOT" -exec touch -t "$TOUCH_TS" {} +
    ln -sf /opt/close-agent/close "$DEBROOT/usr/bin/close"
    [ -f "$TMP/$STAGE/close-mcp" ] && ln -sf /opt/close-agent/close-mcp "$DEBROOT/usr/bin/close-mcp"
    BYTES="$(du -sk "$DEBROOT/opt" | awk '{print $1}')"
    cat > "$DEBROOT/DEBIAN/control" <<CTRL
Package: close-agent
Version: $VER
Section: devel
Priority: optional
Architecture: $DEB_ARCH
Maintainer: NullVektor <noreply@nullvektor.invalid>
Installed-Size: $BYTES
Description: Close Agent command-line front end (close CLI/TUI)
 Standalone close CLI and terminal UI with the close-mcp companion.
 The desktop GUI is an optional front end and is not included.
CTRL
    dpkg-deb --build --root-owner-group "$DEBROOT" "$DEB" >/dev/null
  else
    python3 "$ROOT/scripts/make-deb.py" "$TMP/$STAGE" "close-agent" "$VER" "$DEB_ARCH" "$DEB"
  fi
  echo "package: $DEB ($(wc -c < "$DEB" | tr -d ' ') bytes)"
fi

(
  cd "$OUT"
  rm -f SHA256SUMS.txt
  for f in Close-Agent-*; do
    [ -f "$f" ] || continue
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$f"; else shasum -a 256 "$f"; fi
  done > SHA256SUMS.txt
)
echo "checksums: $OUT/SHA256SUMS.txt"
cat "$OUT/SHA256SUMS.txt"
