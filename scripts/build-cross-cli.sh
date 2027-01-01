#!/usr/bin/env bash
# =============================================================================
# Close Agent - cross-compile the standalone CLI executables
# =============================================================================
#
# Usage: scripts/build-cross-cli.sh <linux-x86_64|linux-aarch64|windows-x86_64> [out-dir]
#        scripts/build-cross-cli.sh all [out-dir]
#
# Produces, for each chosen target, the `close` CLI/TUI executable and (unless
# CLOSE_CROSS_SKIP_MCP=1) the `close-mcp` companion:
#   Close-Agent-<version>-linux-x86_64-cli
#   Close-Agent-<version>-linux-x86_64-mcp
#   Close-Agent-<version>-linux-aarch64-cli
#   Close-Agent-<version>-linux-aarch64-mcp
#   Close-Agent-<version>-windows-x64-cli.exe
#   Close-Agent-<version>-windows-x64-mcp.exe
#
# Toolchain: rustup target + cargo-zigbuild + zig (zig also serves as CC/AR for
# the C/asm crates). zig is resolved like cargo-zigbuild resolves it: a real
# executable on PATH, ZIG_BIN=/path/to/zig, or the ziglang PyPI package
# (`python3 -m ziglang`). Set CARGO_TARGET_DIR to reuse a target cache. No
# system cross toolchain or libssl-dev is needed: reqwest uses rustls and
# libdbus is built vendored.
#
# The target's rust-std must be present under
#   `rustc --print target-libdir --target <triple>`
# If it is missing: rustup target add <triple>. This check reads the sysroot
# directly, so it also works when `rustup target list` state is stale.
#
# Optional environment:
#   CLOSE_CROSS_SKIP_MCP=1      build only the `close` binary
#   CARGO_NET_OFFLINE=true      use only the local cargo cache
#   CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16
#                               faster prototype builds (same code path)
#
# This is the producer named by docs/release-format.toml [update_assets] for
# linux-x86_64, linux-aarch64 and windows-x86_64. Every copied binary is
# checked with scripts/verify-binary-arch.py before the build reports success.
# Packing is scripts/package-cli-release.sh.
# =============================================================================
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"

WHICH="${1:-}"
OUT="${2:-$ROOT/dist}"
VER="$(grep -m1 -E '^version[[:space:]]*=' Cargo.toml | sed -E 's/.*"([0-9][^"]*)".*/\1/')"
[ -n "$VER" ] || { echo "ERROR: cannot read the workspace version from Cargo.toml" >&2; exit 1; }

case "$WHICH" in
  linux-x86_64)   TARGETS=("linux-x86_64") ;;
  linux-aarch64)  TARGETS=("linux-aarch64") ;;
  windows-x86_64) TARGETS=("windows-x86_64") ;;
  all)            TARGETS=("linux-x86_64" "linux-aarch64" "windows-x86_64") ;;
  *) echo "usage: scripts/build-cross-cli.sh <linux-x86_64|linux-aarch64|windows-x86_64|all> [out-dir]" >&2; exit 2 ;;
esac

# Resolve zig the way cargo-zigbuild does: ZIG_BIN, then a PATH executable,
# then the ziglang PyPI package. ZIGRUN is the command prefix the CC/AR
# wrappers exec; ZIG_DIR is prepended to PATH only when zig is a real binary
# (cargo-zigbuild needs it on PATH in that mode).
ZIG_MODE=exe
ZIG="${ZIG_BIN:-}"
if [ -z "$ZIG" ]; then ZIG="$(command -v zig || true)"; fi
if [ -z "$ZIG" ] || [ ! -x "$ZIG" ]; then
  if python3 -c 'import ziglang' >/dev/null 2>&1; then
    ZIG_MODE=python
  else
    echo "ERROR: zig not found (set ZIG_BIN, put zig on PATH, or: pip install ziglang)" >&2
    exit 1
  fi
fi
if [ "$ZIG_MODE" = python ]; then
  ZIG_DIR=""
  ZIGRUN="python3 -m ziglang"
else
  ZIG_DIR="$(cd "$(dirname "$ZIG")" && pwd)"
  ZIGRUN="\"$ZIG\""
fi
command -v cargo-zigbuild >/dev/null 2>&1 || { echo "ERROR: cargo-zigbuild not installed" >&2; exit 1; }
command -v rustc >/dev/null 2>&1 || { echo "ERROR: rustc not found" >&2; exit 1; }
TOOLS="$(mktemp -d)"
trap 'rm -rf "$TOOLS"' EXIT
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
JOBS="${CARGO_BUILD_JOBS:-$(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4)}"
mkdir -p "$OUT"

build_one() {
  local which="$1"
  local triple arch target_flag out_cli out_mcp cc_var ar_var libdir bin src_cli src_mcp
  case "$which" in
    linux-x86_64)
      triple=x86_64-unknown-linux-gnu; arch=x86_64; target_flag=x86_64-linux-gnu
      out_cli="Close-Agent-${VER}-linux-x86_64-cli"; out_mcp="Close-Agent-${VER}-linux-x86_64-mcp" ;;
    linux-aarch64)
      triple=aarch64-unknown-linux-gnu; arch=aarch64; target_flag=aarch64-linux-gnu
      out_cli="Close-Agent-${VER}-linux-aarch64-cli"; out_mcp="Close-Agent-${VER}-linux-aarch64-mcp" ;;
    windows-x86_64)
      triple=x86_64-pc-windows-gnu; arch="windows-x64"; target_flag=x86_64-windows-gnu
      out_cli="Close-Agent-${VER}-windows-x64-cli.exe"; out_mcp="Close-Agent-${VER}-windows-x64-mcp.exe" ;;
    *) echo "ERROR: unknown target $which" >&2; exit 2 ;;
  esac

  libdir="$(rustc --print target-libdir --target "$triple" 2>/dev/null || true)"
  if [ -z "$libdir" ] || ! ls "$libdir"/libstd-*.rlib >/dev/null 2>&1; then
    echo "ERROR: rust-std for $triple is not installed. Run: rustup target add $triple" >&2
    exit 1
  fi

  cc_var="CC_${triple//-/_}"
  ar_var="AR_${triple//-/_}"
  mkdir -p "$TOOLS/$triple"
  cat > "$TOOLS/$triple/zigcc" <<EOF
#!/bin/bash
# map the rust triple cc-rs passes to the zig triple
has=0; args=()
for a in "\$@"; do
  case "\$a" in
    --target=$triple*) a="--target=$target_flag"; has=1 ;;
    --target=*|-target) has=1 ;;
  esac
  args+=("\$a")
done
if [ \$has = 1 ]; then exec $ZIGRUN cc "\${args[@]}"; fi
exec $ZIGRUN cc -target $target_flag "\${args[@]}"
EOF
  cat > "$TOOLS/$triple/zigar" <<EOF
#!/bin/sh
exec $ZIGRUN ar "\$@"
EOF
  chmod +x "$TOOLS/$triple/zigcc" "$TOOLS/$triple/zigar"

  if [ -n "$ZIG_DIR" ]; then
    PATH_ARG="PATH=$ZIG_DIR:$PATH"
  else
    PATH_ARG="PATH=$PATH"
  fi
  local env_args=(
    "$cc_var=$TOOLS/$triple/zigcc"
    "$ar_var=$TOOLS/$triple/zigar"
    "$PATH_ARG"
    "CARGO_BUILD_JOBS=$JOBS"
    "CARGO_TARGET_DIR=$TARGET_DIR"
  )

  echo "==> close ($which)  triple=$triple"
  env "${env_args[@]}" cargo zigbuild -p close-cli --bin close --release --target "$triple" --locked

  if [ "${CLOSE_CROSS_SKIP_MCP:-0}" != "1" ]; then
    echo "==> close-mcp ($which)  triple=$triple"
    env "${env_args[@]}" cargo zigbuild -p close-mcp --bin close-mcp --release --target "$triple" --locked
  fi

  bin="$TARGET_DIR/$triple/release"
  if [ "$which" = windows-x86_64 ]; then
    src_cli="$bin/close.exe"; src_mcp="$bin/close-mcp.exe"
  else
    src_cli="$bin/close"; src_mcp="$bin/close-mcp"
  fi
  [ -f "$src_cli" ] || { echo "ERROR: build finished without $src_cli" >&2; exit 1; }
  # A zero exit status is not proof of the right architecture: a stale binary
  # or a host-arch link would silently ship. Check the header before reporting.
  python3 "$ROOT/scripts/verify-binary-arch.py" "$src_cli" "$triple"
  cp -f "$src_cli" "$OUT/$out_cli"
  if [ "$which" != windows-x86_64 ]; then chmod +x "$OUT/$out_cli"; fi
  echo "cli: $OUT/$out_cli ($(wc -c < "$OUT/$out_cli" | tr -d ' ') bytes)"
  if [ "${CLOSE_CROSS_SKIP_MCP:-0}" != "1" ] && [ -f "$src_mcp" ]; then
    python3 "$ROOT/scripts/verify-binary-arch.py" "$src_mcp" "$triple"
    cp -f "$src_mcp" "$OUT/$out_mcp"
    if [ "$which" != windows-x86_64 ]; then chmod +x "$OUT/$out_mcp"; fi
    echo "mcp: $OUT/$out_mcp ($(wc -c < "$OUT/$out_mcp" | tr -d ' ') bytes)"
  fi
  (shasum -a 256 "$OUT/$out_cli" "$OUT/$out_mcp" 2>/dev/null || sha256sum "$OUT/$out_cli" "$OUT/$out_mcp" 2>/dev/null || true) | grep -v 'No such file'
}

for t in "${TARGETS[@]}"; do
  build_one "$t"
done
