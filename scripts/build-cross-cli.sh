#!/usr/bin/env bash
# =============================================================================
# Close Agent — cross-compile the standalone `close` CLI executable
# =============================================================================
#
# Usage: scripts/build-cross-cli.sh <linux-x86_64|windows-x86_64> [out-dir]
#
# Produces the auto-update `executable` asset for that platform:
#   Close-Agent-<version>-linux-x86_64-cli      (ELF x86-64)
#   Close-Agent-<version>-windows-x64-cli.exe   (PE32+ console x86-64)
#
# Toolchain: rustup target + cargo-zigbuild + zig (zig also serves as CC/AR for
# the C/asm crates). Set ZIG_BIN=/path/to/zig, or put zig on PATH, and set
# CARGO_TARGET_DIR to reuse a target cache. No system cross toolchain or
# libssl-dev is needed: reqwest uses rustls and libdbus is built vendored.
#
# This is the producer named by docs/release-format.toml [update_assets] for
# linux-x86_64 and windows-x86_64.
# =============================================================================
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

WHICH="${1:-}"
OUT="${2:-$ROOT/dist}"
VER="$(grep -m1 -E '^version[[:space:]]*=' Cargo.toml | sed -E 's/.*"([0-9][^"]*)".*/\1/')"
[ -n "$VER" ] || { echo "ERROR: cannot read the workspace version from Cargo.toml" >&2; exit 1; }

case "$WHICH" in
  linux-x86_64)
    TRIPLE=x86_64-unknown-linux-gnu
    OUT_NAME="Close-Agent-${VER}-linux-x86_64-cli"
    CC_VAR=CC_x86_64_unknown_linux_gnu
    AR_VAR=AR_x86_64_unknown_linux_gnu
    TARGET_FLAG=x86_64-linux-gnu
    ;;
  windows-x86_64)
    TRIPLE=x86_64-pc-windows-gnu
    OUT_NAME="Close-Agent-${VER}-windows-x64-cli.exe"
    CC_VAR=CC_x86_64_pc_windows_gnu
    AR_VAR=AR_x86_64_pc_windows_gnu
    TARGET_FLAG=x86_64-windows-gnu
    ;;
  *) echo "usage: scripts/build-cross-cli.sh <linux-x86_64|windows-x86_64> [out-dir]" >&2; exit 2 ;;
esac

ZIG="${ZIG_BIN:-}"
if [ -z "$ZIG" ]; then ZIG="$(command -v zig || true)"; fi
[ -n "$ZIG" ] && [ -x "$ZIG" ] || { echo "ERROR: zig not found (set ZIG_BIN or put zig on PATH)" >&2; exit 1; }
command -v cargo-zigbuild >/dev/null 2>&1 || { echo "ERROR: cargo-zigbuild not installed" >&2; exit 1; }
rustup target list --installed | grep -q "^$TRIPLE$" || { echo "ERROR: rustup target add $TRIPLE" >&2; exit 1; }

TOOLS="$(mktemp -d)"
trap 'rm -rf "$TOOLS"' EXIT
cat > "$TOOLS/zigcc" <<EOF
#!/bin/bash
# map the rust triple cc-rs passes to the zig triple
has=0; args=()
for a in "\$@"; do
  case "\$a" in
    --target=$TRIPLE*) a="--target=$TARGET_FLAG"; has=1 ;;
    --target=*|-target) has=1 ;;
  esac
  args+=("\$a")
done
if [ \$has = 1 ]; then exec "$ZIG" cc "\${args[@]}"; fi
exec "$ZIG" cc -target $TARGET_FLAG "\${args[@]}"
EOF
cat > "$TOOLS/zigar" <<EOF
#!/bin/sh
exec "$ZIG" ar "\$@"
EOF
chmod +x "$TOOLS/zigcc" "$TOOLS/zigar"

mkdir -p "$OUT"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
JOBS="${CARGO_BUILD_JOBS:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)}"
env "$CC_VAR=$TOOLS/zigcc" "$AR_VAR=$TOOLS/zigar" \
  PATH="$(dirname "$ZIG"):$PATH" CARGO_BUILD_JOBS="$JOBS" CARGO_TARGET_DIR="$TARGET_DIR" \
  cargo zigbuild -p close-cli --bin close --release --target "$TRIPLE"

BIN_DIR="$TARGET_DIR/$TRIPLE/release"
if [ "$WHICH" = windows-x86_64 ]; then SRC="$BIN_DIR/close.exe"; else SRC="$BIN_DIR/close"; fi
[ -f "$SRC" ] || { echo "ERROR: build finished without $SRC" >&2; exit 1; }
cp -f "$SRC" "$OUT/$OUT_NAME"
if [ "$WHICH" != windows-x86_64 ]; then chmod +x "$OUT/$OUT_NAME"; fi
echo "executable asset: $OUT/$OUT_NAME ($(wc -c < "$OUT/$OUT_NAME" | tr -d ' ') bytes)"
shasum -a 256 "$OUT/$OUT_NAME" 2>/dev/null || sha256sum "$OUT/$OUT_NAME"
