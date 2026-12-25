#!/usr/bin/env bash
# =============================================================================
# Close Agent — universal (Apple Silicon + Intel) macOS DMG
#
#   bash scripts/build-macos-universal-dmg.sh            # uses existing builds
#   bash scripts/build-macos-universal-dmg.sh --build    # builds both triples
#   bash scripts/build-macos-universal-dmg.sh [out.dmg]  # custom output path
#
# One DMG that runs natively on both Mac families: every core executable is
# merged with `lipo` into a fat binary. There is no inference engine to merge
# since 1.0.120, so both Mac families are covered by the fat core executables
# alone. Product name, version and targets come from the project
# config — nothing here is hardcoded.
# =============================================================================
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

GRN=$'\033[32m'; YEL=$'\033[33m'; OFF=$'\033[0m'
step() { printf '\n%s==> %s%s\n' "$GRN" "$*" "$OFF"; }
warn() { printf '%swarn: %s%s\n' "$YEL" "$*" "$OFF"; }
die()  { printf '\nERROR: %s\n' "$*" >&2; exit 1; }

BUILD=0
OUT_ARG=""
for a in "$@"; do
  case "$a" in
    --build) BUILD=1 ;;
    -h|--help) sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    -*) die "unknown option: $a" ;;
    *)  OUT_ARG="$a" ;;
  esac
done

command -v lipo >/dev/null 2>&1 || die "lipo not found — install the Xcode Command Line Tools"
command -v python3 >/dev/null 2>&1 || die "python3 not found — required for the universal release gate"

APP="$(sed -n 's/.*"productName"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' close-app/tauri.conf.json | head -1)"
[ -n "$APP" ] || die "no \"productName\" in close-app/tauri.conf.json"
VER="$(grep -m1 -E '^version[[:space:]]*=' Cargo.toml | sed -E 's/.*"([0-9][^"]*)".*/\1/')"

# Rust target triple for an os/arch pair (standard naming, not product config).
rust_triple() {
  local os="$1" arch="$2" a
  case "$arch" in
    aarch64|arm64) a="aarch64" ;;
    x86_64|amd64)  a="x86_64" ;;
    *)             a="$arch" ;;
  esac
  case "$os" in
    macos) echo "$a-apple-darwin" ;;
    *)     echo "" ;;
  esac
}

# macOS rows of build/targets.toml -> "id<TAB>triple"
MACOS_TARGETS="$(awk '
  /^\[\[target\]\]/ { id=""; os=""; arch="" }
  /^id *=/   { split($0,a,"\""); id=a[2] }
  /^os *=/   { split($0,b,"\""); os=b[2] }
  /^arch *=/ { split($0,c,"\""); arch=c[2]; if (os=="macos" && id!="" ) print id "\t" arch }
' build/targets.toml)"

[ -n "$MACOS_TARGETS" ] || die "build/targets.toml declares no macOS target"
COUNT="$(printf '%s\n' "$MACOS_TARGETS" | grep -c . || true)"
[ "$COUNT" -ge 2 ] || die "a universal DMG needs two macOS targets; build/targets.toml declares $COUNT"

if [ "$BUILD" -eq 1 ]; then
  while IFS=$'\t' read -r id _arch; do
    [ -n "$id" ] || continue
    step "build.sh --target $id"
    bash build.sh --target "$id"
  done <<< "$MACOS_TARGETS"
fi

# Locate the built .app of every macOS target.
APPS=()
while IFS=$'\t' read -r id arch; do
  [ -n "$id" ] || continue
  triple="$(rust_triple macos "$arch")"
  [ -n "$triple" ] || die "no triple for target '$id'"
  app="target/$triple/release/bundle/macos/$APP.app"
  [ -d "$app" ] || die "missing $app — run: bash build.sh --target $id"
  bundle_version="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$app/Contents/Info.plist" 2>/dev/null || true)"
  [ "$bundle_version" = "$VER" ] || die "$app has version '$bundle_version', expected '$VER'; rebuild both targets with the SAME source"
  APPS+=("$app")
done <<< "$MACOS_TARGETS"

STAGE_ROOT="${TMPDIR:-/tmp}/close-universal-$$"
STAGE_APP="$STAGE_ROOT/macos/$APP.app"
mkdir -p "$(dirname "$STAGE_APP")"
cleanup() { rm -rf "$STAGE_ROOT"; }
trap cleanup EXIT

step "merging ${#APPS[@]} slices into one universal app"
BASE="${APPS[0]}"
ditto "$BASE" "$STAGE_APP"
merged=0; kept=0
for other in "${APPS[@]:1}"; do
  while IFS= read -r -d '' f; do
    rel="${f#"$other/"}"
    dst="$STAGE_APP/$rel"
    src_base="$BASE/$rel"
    if [ ! -f "$src_base" ]; then
      mkdir -p "$(dirname "$dst")"
      ditto "$f" "$dst"
      kept=$((kept+1)); continue
    fi
    cmp -s "$src_base" "$f" && { kept=$((kept+1)); continue; }
    case "$rel" in
      Contents/_CodeSignature/*|Contents/Resources/*.DS_Store|.DS_Store)
        kept=$((kept+1)); continue ;;
    esac
    a="$(lipo -archs "$src_base" 2>/dev/null || true)"
    b="$(lipo -archs "$f" 2>/dev/null || true)"
    if [ -z "$a" ] && [ -z "$b" ]; then
      warn "non-code resource differs; keeping the first target: $rel"
      kept=$((kept+1)); continue
    fi
    [ -n "$a" ] && [ -n "$b" ] || die "file type mismatch for $rel; refusing to mix the targets"
    case "$a" in *x86_64*arm64*|*arm64*x86_64*)
      kept=$((kept+1)); continue ;;
    esac
    case "$b" in *x86_64*arm64*|*arm64*x86_64*)
      ditto "$f" "$dst"
      merged=$((merged+1)); continue ;;
    esac
    # Identical thin vendor slices (Intel dylibs or arm64 mlx_metal libraries)
    # are kept; the final verifier decides whether their path legitimises them.
    [ "$a" != "$b" ] || { kept=$((kept+1)); continue; }
    if ! lipo -create "$src_base" "$f" -output "$dst" 2>/dev/null; then
      die "lipo failed for $rel; no DMG will be produced"
    fi
    merged=$((merged+1))
  done < <(find "$other" -type f -print0)
done
printf '  merged=%s untouched=%s\n' "$merged" "$kept"

OUT="${OUT_ARG:-target/universal/$APP-$VER-universal.dmg}"
mkdir -p target/universal
step "verifying EVERY Mach-O in the universal app"
# This is a hard release gate: a pretty log or a universal filename is not proof.
python3 scripts/verify-macos-universal.py "$STAGE_APP" \
  --version "$VER" --json "target/universal/$APP-$VER-universal-verification.json"

step "packaging"
CLOSE_BUNDLE_DIR="$STAGE_ROOT" CLOSE_APP_NAME="$APP" bash scripts/build-macos-dmg.sh "$OUT"
[ -f "$OUT" ] || die "DMG step returned without creating $OUT"
printf '  universal DMG: %s\n' "$OUT"
