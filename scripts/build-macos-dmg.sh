#!/usr/bin/env bash
# =============================================================================
# Close Agent — macOS DMG packaging (Apple Silicon, self-use, unsigned)
#
# Why this exists instead of `cargo tauri build --bundles dmg`:
# tauri's bundle_dmg.sh drives Finder through AppleScript to place the app
# icon and the Applications link. On a machine where Finder automation is not
# granted (or where Finder is in a weird state) that step fails with
#     execution error: ... cannot be set to "{180, 170}". (-10006)
# and the whole DMG step aborts. The app bundle itself is fine; only the
# cosmetic layout fails.
#
# This script builds the same DMG without Finder: stage the .app plus the
# Applications symlink, then `hdiutil create` a compressed read-only image.
# The result is a normal, double-clickable DMG — it just does not carry the
# custom background art.
#
# Usage: scripts/build-macos-dmg.sh [output-dmg]
# =============================================================================
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

APP="${CLOSE_APP_NAME:-$(sed -n 's/.*"productName"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' close-app/tauri.conf.json | head -1)}"
[ -n "$APP" ] || { echo "ERROR: no \"productName\" in close-app/tauri.conf.json" >&2; exit 1; }
VER="$(grep -m1 -E '^version[[:space:]]*=' Cargo.toml | sed -E 's/.*"([0-9][^"]*)".*/\1/')"
# `cargo tauri build --target <triple>` writes under target/<triple>/release,
# a plain `cargo tauri build` writes under target/release. Accept all of them
# and let the caller pin it with CLOSE_BUNDLE_DIR (build.sh passes the triple it
# just built, so a cross-target build can never repackage the host's bundle).
if [ -n "${CLOSE_BUNDLE_DIR:-}" ]; then
  BUNDLE="$CLOSE_BUNDLE_DIR"
elif [ -n "${CLOSE_TRIPLE:-}" ] && [ -d "$ROOT/target/$CLOSE_TRIPLE/release/bundle" ]; then
  BUNDLE="$ROOT/target/$CLOSE_TRIPLE/release/bundle"
else
  # No pin: pick the bundle that actually contains the app, newest first.
  BUNDLE=""
  for cand in "$ROOT"/target/*/release/bundle "$ROOT/target/release/bundle"; do
    [ -d "$cand/macos/$APP.app" ] || continue
    if [ -z "$BUNDLE" ] || [ "$cand" -nt "$BUNDLE" ]; then BUNDLE="$cand"; fi
  done
  [ -n "$BUNDLE" ] || BUNDLE="$ROOT/target/release/bundle"
fi
SRC_APP="$BUNDLE/macos/$APP.app"

# Architecture label straight from the built binary — never assumed. A fat
# binary is labelled universal, so one DMG name covers both Mac families.
# (Defined as a function: bash 3.2 — macOS's /bin/bash — mis-parses a `case`
# written directly inside a command substitution.)
dmg_arch_label() {
  local app="$1" a
  if ! command -v lipo >/dev/null 2>&1; then echo "macos"; return; fi
  a="$(lipo -archs "$app/Contents/MacOS/"* 2>/dev/null | tr ' ' '\n' | sort -u | paste -sd, -)"
  case "$a" in
    *arm64*x86_64*|*x86_64*arm64*) echo "universal" ;;
    arm64|aarch64) echo "aarch64" ;;
    x86_64|amd64) echo "x86_64" ;;
    *) echo "macos" ;;
  esac
}
# Does an architecture list (from `lipo -archs`) include the host's arch?
# Empty/unknown list returns 0 so the real run below decides. Used instead of
# matching a localized "bad CPU type" error message.
arch_list_supports_host() { # <archs> <host-arch>
  local archs="$1" host="$2" a
  [ -n "$archs" ] || return 0
  for a in $archs; do
    [ "$a" = "$host" ] && return 0
    case "$a:$host" in
      aarch64:arm64|arm64:aarch64) return 0 ;;
    esac
  done
  return 1
}
ARCH_LABEL="$(dmg_arch_label "$SRC_APP")"
OUT="${1:-$BUNDLE/dmg/${APP}_${VER}_${ARCH_LABEL}.dmg}"

if [ ! -d "$SRC_APP" ]; then
  echo "ERROR: $SRC_APP not found — run 'cargo tauri build --bundles app' first." >&2
  exit 1
fi

echo "== Close Agent macOS DMG =="
echo "   app : $SRC_APP"
echo "   out : $OUT"

STAGE="$(mktemp -d)/stage"
mkdir -p "$STAGE"
cleanup() {
  # Detach the volume if it is still mounted, then drop the staging dir.
  if [ -n "${MNT:-}" ] && [ -d "$MNT" ]; then
    hdiutil detach "$MNT" -force >/dev/null 2>&1 || true
  fi
  rm -rf "$(dirname "$STAGE")"
}
trap cleanup EXIT

# --- re-sign the bundle (ad-hoc) --------------------------------------------
# Nested executables (python/bin/python3, close-cli/close) were copied into
# the bundle by the build. (No ollama/ payload any more: removed in 1.0.120.)
# Copying a Mach-O out of another signed
# bundle invalidates its signature, and macOS then kills it at exec time with
# "Killed: 9". A deep ad-hoc sign fixes the nested code before we ship.
if command -v codesign >/dev/null 2>&1; then
  echo "   re-signing (ad-hoc, deep)"
  if ! codesign --force --deep --sign - "$SRC_APP" >/dev/null 2>&1; then
    echo "ERROR: ad-hoc re-sign failed. Nested binaries (python, close-cli) keep the" >&2
    echo "       signature of whatever bundle they came from, and macOS kills them at" >&2
    echo "       exec time (Killed: 9). This DMG would ship a broken app (SCR-008)." >&2
    exit 1
  fi
fi

# --- stage ------------------------------------------------------------------
# ditto preserves symlinks + metadata; cp -R would flatten python's lib
# symlinks on some versions.
if command -v ditto >/dev/null 2>&1; then
  ditto "$SRC_APP" "$STAGE/$APP.app"
else
  cp -R "$SRC_APP" "$STAGE/"
fi
ln -s /Applications "$STAGE/Applications"

# The EULA lives inside the bundle; put a copy next to the app too, so the
# DMG shows it even if the bundle is moved around.
if [ -f "$ROOT/close-app/licenses/EULA.rtf" ]; then
  cp "$ROOT/close-app/licenses/EULA.rtf" "$STAGE/EULA.rtf"
fi

# --- create the image -------------------------------------------------------
mkdir -p "$(dirname "$OUT")"
rm -f "$OUT"
hdiutil create \
  -volname "$APP" \
  -srcfolder "$STAGE" \
  -ov -format UDZO \
  -imagekey zlib-level=9 \
  "$OUT" >/dev/null

echo "   created: $OUT ($(du -h "$OUT" | cut -f1))"

# --- verify -----------------------------------------------------------------
MNT="$(mktemp -d)/mnt"
mkdir -p "$MNT"
hdiutil attach -nobrowse -quiet "$OUT" -mountpoint "$MNT"
if [ ! -d "$MNT/$APP.app" ]; then
  echo "ERROR: the mounted DMG does not contain $APP.app" >&2
  exit 1
fi
echo "   verified: $APP.app present, Resources:"
du -sh "$MNT/$APP.app/Contents/Resources"/* 2>/dev/null | sed 's/^/     /'

# A bundle whose python cannot exec is broken on first use, so prove it here.
# Exception: a foreign-architecture DMG (e.g. x86_64 built on Apple Silicon)
# cannot run unless Rosetta 2 is installed — that is the host's limitation, not
# a broken bundle, so warn and keep the artifact.
PY="$MNT/$APP.app/Contents/Resources/python/bin/python3"
if [ ! -x "$PY" ]; then
  echo "ERROR: the bundle carries no runnable python at $PY - the app cannot start." >&2
  echo "       Run the resource staging step before cargo tauri build (SCR-008)." >&2
  hdiutil detach "$MNT" -force >/dev/null 2>&1 || true
  exit 1
fi
HOST_ARCH="$(uname -m)"
PY_ARCHS="$(lipo -archs "$PY" 2>/dev/null || true)"
if out="$("$PY" -V 2>&1)"; then
  echo "   python: $out"
elif [ -n "$PY_ARCHS" ] && ! arch_list_supports_host "$PY_ARCHS" "$HOST_ARCH"; then
  echo "   warn: python is $PY_ARCHS and this host is $HOST_ARCH (cannot run without emulation); skipped runtime check"
else
  echo "   ERROR: bundled python cannot run ($out)" >&2
  hdiutil detach "$MNT" -force >/dev/null 2>&1 || true
  exit 1
fi
hdiutil detach "$MNT" -force >/dev/null 2>&1 || true

# --- auto-update asset (app-bundle-zip) -------------------------------------
# The updater never consumes a .dmg: it swaps a ZIP of `Close Agent.app` on the
# same volume. Produce it beside the DMG from the same signed bundle so the
# release manifest has a real macOS update unit.
ZIP_OUT="$(dirname "$OUT")/Close-Agent-${VER}-macos-${ARCH_LABEL}.zip"
bash scripts/package-macos-app-zip.sh "$SRC_APP" "$ZIP_OUT" \
  || { echo "ERROR: macOS update asset packaging failed" >&2; exit 1; }

echo ""
echo "== DONE =="
echo "  dmg: $OUT"
echo "  update zip: $ZIP_OUT"
