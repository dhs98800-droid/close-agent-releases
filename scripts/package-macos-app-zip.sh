#!/usr/bin/env bash
# =============================================================================
# Close Agent — package a built macOS .app as the auto-update asset
# =============================================================================
#
#   bash scripts/package-macos-app-zip.sh <path/to/Close Agent.app> [output.zip]
#
# Produces Close-Agent-<version>-macos-<arch>.zip (kind "app-bundle-zip" in
# docs/release-format.toml): a ZIP whose root holds `<ProductName>.app/`.
# This is the update unit the updater verifies by sha256 and swaps in whole.
# The .dmg stays the manual installer; it is never the update asset.
#
# The archive is verified (root entry present, integrity readable) before exit.
# =============================================================================
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

APP_PATH="${1:-}"
OUT="${2:-}"
[ -n "$APP_PATH" ] || { echo "usage: scripts/package-macos-app-zip.sh <app.app> [output.zip]" >&2; exit 2; }
[ -d "$APP_PATH" ] || { echo "ERROR: no .app bundle at $APP_PATH" >&2; exit 2; }

APP_NAME="$(basename "$APP_PATH")"
case "$APP_NAME" in
  *.app) ;;
  *) echo "ERROR: $APP_PATH is not a .app bundle" >&2; exit 2 ;;
esac
VER="$(grep -m1 -E '^version[[:space:]]*=' Cargo.toml | sed -E 's/.*"([0-9][^"]*)".*/\1/')"
[ -n "$VER" ] || { echo "ERROR: cannot read the workspace version from Cargo.toml" >&2; exit 1; }

arch_label() {
  local app="$1" a
  if ! command -v lipo >/dev/null 2>&1; then echo "aarch64"; return; fi
  a="$(lipo -archs "$app/Contents/MacOS/"* 2>/dev/null | tr ' ' '\n' | sort -u | paste -sd, -)"
  case "$a" in
    *arm64*x86_64*|*x86_64*arm64*) echo "universal" ;;
    arm64|aarch64) echo "aarch64" ;;
    x86_64|amd64) echo "x86_64" ;;
    *) echo "aarch64" ;;
  esac
}
ARCH="$(arch_label "$APP_PATH")"
if [ -z "$OUT" ]; then
  OUT="$ROOT/dist/Close-Agent-${VER}-macos-${ARCH}.zip"
fi
mkdir -p "$(dirname "$OUT")"
rm -f "$OUT"

# ditto keeps symlinks and permissions (python's lib symlinks, executable bits).
if command -v ditto >/dev/null 2>&1; then
  ditto -c -k --sequesterRsrc --keepParent "$APP_PATH" "$OUT"
else
  (cd "$(dirname "$APP_PATH")" && zip -qry "$OUT" "$APP_NAME")
fi

# Verify the archive opens and carries the app at its root.
top="$(unzip -Z1 "$OUT" 2>/dev/null | head -1 || true)"
case "$top" in
  "$APP_NAME/"*) ;;
  *) echo "ERROR: $OUT does not start with $APP_NAME/ (got: $top)" >&2; exit 1 ;;
esac
if command -v unzip >/dev/null 2>&1; then
  unzip -tqq "$OUT" >/dev/null || { echo "ERROR: $OUT fails unzip integrity" >&2; exit 1; }
fi
[ -s "$OUT" ] || { echo "ERROR: $OUT is empty" >&2; exit 1; }

echo "update asset: $OUT ($(du -h "$OUT" | cut -f1), root $APP_NAME/)"
