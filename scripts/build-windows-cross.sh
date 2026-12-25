#!/usr/bin/env bash
# =============================================================================
# Close Agent — Windows x64 cross-compilation + portable package assembly
#
# Runs on macOS (or Linux) and produces a fully self-contained Windows build:
#
#   <out>/Close Agent 1.0.68/                     portable directory
#   <out>/Close-Agent-1.0.68-windows-x64.zip      portable package
#   <out>/Close-Agent-1.0.68-windows-x64.exe      single-file self-extractor
#
# Self-containment means:
#   * the CRT is linked statically (no VC++ redistributable required),
#   * the Python runtime is bundled (no inference engine since 1.0.120),
#   * the WebView2 Evergreen Standalone Installer is bundled, so the app
#     installs its own UI runtime offline on a machine that has none.
#
# Prerequisites:
#   rustup target add x86_64-pc-windows-msvc
#   cargo install cargo-xwin
#   a host-runnable resource compiler (llvm-rc or x86_64-w64-mingw32-windres)
#   environment variables RC / AR pointing at them
# =============================================================================
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

OUT="${1:-$ROOT/release}"
VER="$(grep -m1 -E '^version[[:space:]]*=' Cargo.toml | sed -E 's/.*"([0-9][^"]*)".*/\1/')"
TARGET=x86_64-pc-windows-msvc
STAGE="$OUT/Close Agent $VER"
ZIP_OUT="$OUT/Close-Agent-$VER-windows-x64.zip"
EXE_OUT="$OUT/Close-Agent-$VER-windows-x64.exe"

# WebView2 Evergreen Standalone Installer (x64). Cached outside the source
# tree because it is a 205 MB binary that does not belong in git or in the
# release source packages.
WV2_CACHE="${CLOSE_WEBVIEW2_CACHE:-$ROOT/../cache}"
WV2_NAME="MicrosoftEdgeWebView2RuntimeInstallerX64.exe"
WV2_URL="https://go.microsoft.com/fwlink/?linkid=2124701"

echo "== Close Agent Windows cross-compilation =="
echo "   root : $ROOT"
echo "   out  : $OUT"
echo "   ver  : $VER"

# --- 0. toolchain checks ----------------------------------------------------
command -v cargo >/dev/null || { echo "ERROR: cargo not found (see https://rustup.rs)" >&2; exit 1; }
cargo xwin --version >/dev/null 2>&1 || {
  echo "ERROR: cargo-xwin is not installed: cargo install cargo-xwin" >&2; exit 1; }
rustup target list --installed | grep -q "$TARGET" || {
  echo "ERROR: missing target: rustup target add $TARGET" >&2; exit 1; }
: "${RC:?RC must point at llvm-rc or windres}"
: "${AR:?AR must point at llvm-ar or lib.exe}"

# --- 1. cross-compile (static CRT => no VC++ runtime on the target) --------
echo "-- [1/6] cargo xwin build (release, crt-static)"
RUSTFLAGS="-C target-feature=+crt-static" \
  cargo xwin build --release --target "$TARGET"

BIN="$ROOT/target/$TARGET/release"

# The CLI goes into the resource directory keeping its `.exe` suffix: the
# portable layout below and build.ps1 both expect `close.exe` / `close-mcp.exe`,
# and the version gate in build.sh looks for the suffixed name on Windows.
mkdir -p "$ROOT/close-app/resources/cli"
cp -f "$BIN/close.exe"     "$ROOT/close-app/resources/cli/close.exe"
cp -f "$BIN/close-mcp.exe" "$ROOT/close-app/resources/cli/close-mcp.exe"

# --- 2. assemble the portable directory -------------------------------------
echo "-- [2/6] assembling the portable directory"
rm -rf "$STAGE"
mkdir -p "$STAGE/close-cli" "$STAGE/WebView2"
cp "$BIN/close-app.exe" "$STAGE/Close Agent.exe"
cp "$BIN/close.exe"      "$STAGE/close-cli/close.exe"
cp "$BIN/close-mcp.exe"  "$STAGE/close-cli/close-mcp.exe"

# --- 3. runtime resources (python) ------------------------------------------
# These are runtime payloads, not source: they are large and platform
# specific. Reuse an existing Windows portable package when available.
echo "-- [3/6] filling in the python/ runtime resources"
SRC_ZIP="${CLOSE_WIN_RUNTIME_ZIP:-}"
if [ -z "$SRC_ZIP" ]; then
  for cand in \
    "$ROOT/../Close-Agent-$VER-windows-x64.zip" \
    "$ROOT/release/Close-Agent-$VER-windows-x64.zip" \
    "$ROOT/../../Close-Agent-1.0.68-windows-x64.zip"; do
    [ -f "$cand" ] && { SRC_ZIP="$cand"; break; }
  done
fi
if [ -n "$SRC_ZIP" ] && [ -f "$SRC_ZIP" ]; then
  TMP="$(mktemp -d)"
  unzip -q "$SRC_ZIP" -d "$TMP"
  SRCDIR="$(find "$TMP" -maxdepth 1 -mindepth 1 -type d | head -1)"
  [ -d "$SRCDIR/python" ] && cp -R "$SRCDIR/python" "$STAGE/"
  rm -rf "$TMP"
  echo "   source: $SRC_ZIP"
elif [ -n "${CLOSE_WIN_RUNTIME_DIR:-}" ] && [ -d "$CLOSE_WIN_RUNTIME_DIR/python" ]; then
  # A directory holding the extracted `python/` payload. This is
  # the cheap path: re-zipping 270 MB of runtime just to read it back is
  # pointless when the payload is already on disk.
  cp -R "$CLOSE_WIN_RUNTIME_DIR/python" "$STAGE/"
  echo "   source: $CLOSE_WIN_RUNTIME_DIR (directory)"
else
  echo "   WARNING: no python/ runtime resources found." >&2
  echo "            Set CLOSE_WIN_RUNTIME_DIR=<dir with python/>" >&2
  echo "            or CLOSE_WIN_RUNTIME_ZIP=<a Windows portable zip>, and re-run." >&2
fi

# --- 4. WebView2 Evergreen Standalone Installer ------------------------------
# Bundling the full standalone installer (not the 1.8 MB bootstrapper) is
# what makes the package installable OFFLINE on machines without the
# runtime. The single-file exe runs it silently when the runtime is absent.
echo "-- [4/6] bundling the WebView2 Evergreen Standalone Installer"
mkdir -p "$WV2_CACHE"
WV2_SRC="$WV2_CACHE/$WV2_NAME"
if [ ! -f "$WV2_SRC" ]; then
  echo "   downloading $WV2_NAME (about 205 MB)..."
  curl -fL --retry 3 --retry-delay 3 -o "$WV2_SRC.part" "$WV2_URL"
  mv "$WV2_SRC.part" "$WV2_SRC"
fi
cp "$WV2_SRC" "$STAGE/WebView2/$WV2_NAME"
echo "   bundled: $(du -h "$STAGE/WebView2/$WV2_NAME" | cut -f1)"

# --- 5. package --------------------------------------------------------------
echo "-- [5/6] packing the portable zip"
cd "$OUT"
rm -f "$ZIP_OUT"
zip -r -q -X "$ZIP_OUT" "Close Agent $VER"

# --- 6. single-file self-extracting exe -------------------------------------
echo "-- [6/6] packing the single-file self-extracting exe"
if [ -f "$ROOT/tools/sfx/src/main.rs" ]; then
  (
    cd "$ROOT/tools/sfx"
    RUSTFLAGS="-C target-feature=+crt-static" \
      cargo xwin build --release --target "$TARGET"
  )
  SFX_STUB="$ROOT/tools/sfx/target/$TARGET/release/close-sfx.exe"
  if [ -f "$SFX_STUB" ]; then
    bash "$ROOT/tools/sfx/make-sfx.sh" "$SFX_STUB" "$ZIP_OUT" "$EXE_OUT"
  else
    echo "   skipped: the SFX stub failed to build" >&2
  fi
else
  echo "   skipped: tools/sfx/ not found" >&2
fi

# --- 7. deliverable gate -----------------------------------------------------
# A package is only done when every part of it exists. The script used to print
# DONE and exit 0 even with no python runtime, no SFX exe and a failed zip, so a
# CI job or a human read a missing deliverable as a successful build (SCR-007).
MISSING=0
for want in "$ZIP_OUT" "$EXE_OUT"; do
  if [ ! -f "$want" ]; then echo "MISSING: $want" >&2; MISSING=1; fi
done
if [ ! -d "$STAGE/python" ]; then
  echo "MISSING: $STAGE/python (the runtime the portable build promises)" >&2; MISSING=1
fi
if [ ! -f "$STAGE/WebView2/$WV2_NAME" ]; then
  echo "MISSING: $STAGE/WebView2/$WV2_NAME (offline WebView2 installer)" >&2; MISSING=1
fi
if [ ! -f "$STAGE/close.exe" ] && [ ! -f "$STAGE/Close Agent.exe" ]; then
  echo "MISSING: the app executable in $STAGE" >&2; MISSING=1
fi
if [ "$MISSING" -ne 0 ]; then
  echo "" >&2
  echo "== FAILED: the package is incomplete (see MISSING above) ==" >&2
  exit 1
fi
echo ""
echo "== DONE =="
echo "  zip : $ZIP_OUT"
echo "  exe : $EXE_OUT"
exit 0
