#!/usr/bin/env bash
# =============================================================================
# Close Agent 1.0.79 — unified build entry point (macOS / Linux)
# =============================================================================
#
# One source ZIP builds every supported target. You do not need to know which
# script to call: this one detects the host, reads build/targets.toml and
# build/runtime-manifest.toml, stages the right runtime resources, builds the
# CLI + MCP, and bundles the app.
#
#   bash build.sh                       # build for this host (.app only)
#   bash build.sh --target macos-aarch64
#   bash build.sh --app-only            # only bundle/macos/ — the default
#   bash build.sh --with-dmg            # ALSO produce a .dmg (opt-in)
#   bash build.sh --check               # validate prerequisites only, no build
#   bash build.sh --skip-bundle         # compile only (no .app / .dmg)
#
# On Windows use build.ps1 instead.
#
# =============================================================================
# DEPENDENCIES YOU MUST FILL IN
# =============================================================================
# Rust crates are fetched by Cargo (see Cargo.toml / Cargo.lock).
# The BUILD TOOLCHAIN must already be installed on this machine:
#   * Rust stable (rustup)                  https://rustup.rs
#   * Xcode Command Line Tools (macOS)      xcode-select --install
#   * cargo-tauri 2.x                       cargo install tauri-cli --version '^2'
#
# The APP RUNTIME resources (python, webview2) are NOT in this ZIP.
# Fill them in build/runtime-manifest.toml: every entry with `source = "FILL-ME"`
# must be replaced. This script names each missing entry and stops BEFORE
# compiling anything.
# =============================================================================
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$ROOT"

APP_NAME="Close Agent"
VERSION="$(grep -m1 '^version' Cargo.toml | sed 's/.*"\(.*\)".*/\1/')"
MANIFEST="build/runtime-manifest.toml"
TARGETS="build/targets.toml"
RES="close-app/resources"

RED=$'\033[31m'; GRN=$'\033[32m'; YEL=$'\033[33m'; OFF=$'\033[0m'
say()  { printf '%s\n' "$*"; }
step() { printf '\n%s==> %s%s\n' "$GRN" "$*" "$OFF"; }
warn() { printf '%swarn: %s%s\n' "$YEL" "$*" "$OFF"; }
die()  { printf '\n%sERROR: %s%s\n' "$RED" "$*" "$OFF" >&2; exit 1; }

# Read `key = value` from the [[target]] block whose id is $1.
#
# v1.1.3 (task D): build.sh used to carry its OWN copy of the id -> triple map in
# a `case` statement, so adding a target here meant editing two files that could
# disagree. build/targets.toml is now the only source for triple / kind /
# runtime_profile, and `tests/build_config.rs` asserts those fields exist.
target_field() {
  awk -v t="$1" -v k="$2" '
    /^\[\[target\]\]/ { id=""; next }
    /^id *=/ {
      v=$0; sub(/^[^=]*=[ ]*/,"",v); gsub(/"/,"",v); id=v; next
    }
    $0 ~ "^"k" *=" {
      if (id==t) {
        v=$0; sub(/^[^=]*=[ ]*/,"",v); gsub(/"/,"",v)
        sub(/[ \t]*#.*$/,"",v); print v; exit
      }
    }
  ' "$TARGETS"
}

TARGET_ID=""
CHECK_ONLY=0
SKIP_BUNDLE=0
ALLOW_UNVERIFIED=0
# v3.0 R11-E: producing a .dmg is now OPT-IN.
#
# R10 ran this script to get an .app and got an 80 MB .dmg as a side effect:
# the DMG step was unconditional, so "build the app" quietly also meant
# "package a disk image". The default now stops at bundle/macos/, and the
# disk image is a deliberate extra.
WITH_DMG=0
APP_ONLY=0
while [ $# -gt 0 ]; do
  case "$1" in
    --target)
      [ $# -ge 2 ] || die "--target needs a value (e.g. --target macos-aarch64)"
      TARGET_ID="$2"; shift 2 ;;
    --check)       CHECK_ONLY=1; shift ;;
    --skip-bundle) SKIP_BUNDLE=1; shift ;;
    --app-only)    APP_ONLY=1; shift ;;
    --with-dmg)    WITH_DMG=1; shift ;;
    --allow-unverified) ALLOW_UNVERIFIED=1; shift ;;
    -h|--help)     sed -n '2,40p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *)             die "unknown argument: $1 (try --help)" ;;
  esac
done
# --app-only names the default (a bare build already stops at the .app); it is
# kept as an explicit compatibility switch, but asking for both the app-only
# default and the optional .dmg is a contradiction, not a silent preference.
if [ "$APP_ONLY" -eq 1 ] && [ "$WITH_DMG" -eq 1 ]; then
  die "--app-only conflicts with --with-dmg: a .dmg is opt-in, so drop --app-only"
fi

host_os() {
  case "$(uname -s)" in
    Darwin) echo macos ;;
    Linux)  echo linux ;;
    MINGW*|MSYS*|CYGWIN*) echo windows ;;
    *) echo unknown ;;
  esac
}
host_arch() {
  case "$(uname -m)" in
    arm64|aarch64) echo aarch64 ;;
    x86_64|amd64)  echo x86_64 ;;
    *) echo unknown ;;
  esac
}

if [ -z "$TARGET_ID" ]; then
  TARGET_ID="$(host_os)-$(host_arch)"
  [ "$TARGET_ID" = "macos-arm64" ] && TARGET_ID="macos-aarch64"
fi

[ -f "$TARGETS" ] || die "missing $TARGETS"
grep -q "^id = \"$TARGET_ID\"" "$TARGETS" \
  || die "target '$TARGET_ID' is not declared in $TARGETS. Declared: $(grep -o '^id = "[^"]*"' "$TARGETS" | sed 's/id = //' | tr '\n' ' ')"

# ------------------------------------------------------------- verified gate
# A target whose layout exists but has never been built end-to-end declares
# nothing platform-specific in runtime-manifest.toml. Building it would then
# succeed *silently* and produce an app with no bundled runtime — the failure
# only shows up after install. Refuse instead, and say exactly why.
TARGET_VERIFIED="$(target_field "$TARGET_ID" verified)"
TARGET_KIND="$(target_field "$TARGET_ID" kind)"
RUNTIME_PROFILE="$(target_field "$TARGET_ID" runtime_profile)"
if [ "$TARGET_VERIFIED" != "true" ]; then
  if [ "$ALLOW_UNVERIFIED" -eq 1 ]; then
    warn "target $TARGET_ID is marked verified = false in $TARGETS; building anyway (--allow-unverified)"
  elif [ "$CHECK_ONLY" -eq 1 ]; then
    # `--check` answers "what do I still need for this target?". Refusing it for
    # an unverified target made the one mode that is safe before a real build
    # (it compiles nothing) useless for exactly the targets that need it.
    warn "target $TARGET_ID is verified = false; checking prerequisites only (nothing will be built)"
  else
    die "target $TARGET_ID is marked verified = false in $TARGETS.
       Nothing in build/runtime-manifest.toml is pinned for it, so the bundle
       would ship WITHOUT its runtime and only fail after install.
       Complete a real build + install test for this target first, then set
       verified = true. To build it anyway: --allow-unverified"
  fi
fi

SIDECAR=0
[ "$TARGET_KIND" = "sidecar" ] && SIDECAR=1

TRIPLE="$(target_field "$TARGET_ID" triple)"
if [ -z "$TRIPLE" ]; then
  # Only reached by a targets.toml older than v1.1.3. Kept so an existing tree
  # still builds, but `cargo test -p close-core --test build_config` insists on
  # the field, because a missing triple here is a silent wrong-platform build.
  warn "target '$TARGET_ID' has no `triple` field in $TARGETS; using the legacy map"
  case "$TARGET_ID" in
    macos-aarch64)  TRIPLE="aarch64-apple-darwin" ;;
    macos-x86_64)   TRIPLE="x86_64-apple-darwin" ;;
    windows-x86_64) TRIPLE="x86_64-pc-windows-msvc" ;;
    linux-x86_64)   TRIPLE="x86_64-unknown-linux-gnu" ;;
    *) die "no toolchain mapping for '$TARGET_ID' in build.sh or $TARGETS" ;;
  esac
fi

RUNTIME_REL="$(awk -v t="$TARGET_ID" '
  /^id *=/          { split($0,a,"\""); id=a[2] }
  /^runtime_dir *=/ { split($0,a,"\""); if (id==t) { print a[2]; exit } }
' "$TARGETS")"
[ -n "$RUNTIME_REL" ] || RUNTIME_REL="$TARGET_ID"
PLATFORM_DIR="$RES/platforms/$RUNTIME_REL"

step "Close Agent $VERSION — target $TARGET_ID ($TRIPLE)"

# ------------------------------------------------------- reproducible paths
# rustc records the source location of every panic site, so a plain build bakes
# /Users/<name>/.cargo/registry/... into the shipped binaries. Remap those
# prefixes so the app carries no absolute path from the machine that built it
# (and so two machines can reproduce the same bytes). Derived from the
# environment at build time — nothing here is hardcoded.
REMAP_CARGO="${CARGO_HOME:-$HOME/.cargo}"
REMAP_SRC="$(pwd -P)"
REMAP_FLAGS="--remap-path-prefix=$REMAP_CARGO=/cargo --remap-path-prefix=$REMAP_SRC=/close-agent-src"
export RUSTFLAGS="${RUSTFLAGS:+$RUSTFLAGS }$REMAP_FLAGS"
say "  remap  $REMAP_CARGO -> /cargo"
say "         $REMAP_SRC -> /close-agent-src"

# ------------------------------------------------------------- toolchain check
step "[1/6] Toolchain"
command -v cargo >/dev/null 2>&1 \
  || die "cargo not found. Install Rust stable from https://rustup.rs and re-open the terminal."
command -v rustc >/dev/null 2>&1 \
  || die "rustc not found. Install Rust stable from https://rustup.rs."
say "  cargo  $(cargo --version | awk '{print $2}')"
say "  rustc  $(rustc --version | awk '{print $2}')"

if [ "$(host_os)" = macos ]; then
  xcode-select -p >/dev/null 2>&1 \
    || die "Xcode Command Line Tools missing. Run: xcode-select --install"
  say "  xcode  $(xcode-select -p)"
fi

if [ "$SKIP_BUNDLE" -eq 0 ] && [ "$SIDECAR" -eq 0 ]; then
  cargo tauri --version >/dev/null 2>&1 \
    || die "cargo-tauri not found. Install it with: cargo install tauri-cli --version '^2'"
  say "  tauri  $(cargo tauri --version | awk '{print $2}')"
fi

if [ "$SIDECAR" -eq 1 ]; then
  # A sidecar target has no Tauri step, and its triple is Tier 3: `rustup target
  # add` has no std for it and fails. Say so instead of trying.
  say "  sidecar: no Tauri bundle; $TRIPLE is a Tier 3 target (see build/harmonyos.md)"
elif command -v rustup >/dev/null 2>&1; then
  if ! rustup target list --installed | grep -qx "$TRIPLE"; then
    if [ "$CHECK_ONLY" -eq 1 ]; then
      # A check must not mutate the machine (and must not sit on a 60 MB
      # download to answer "what do I still need?"). Report and continue.
      warn "rust target $TRIPLE is not installed; a real build would add it"
    else
      warn "rust target $TRIPLE is not installed; adding it now"
      rustup target add "$TRIPLE" || die "could not add rust target $TRIPLE"
    fi
  fi
fi
say "  target $TRIPLE"

# ---------------------------------------------------------- runtime resources
step "[2/6] Runtime resources ($MANIFEST)"
[ -f "$MANIFEST" ] || die "missing $MANIFEST"

entries="$(awk -v t="$TARGET_ID" '
  function flush() {
    if (name != "" && (tgt == t || tgt == "*")) printf "%s\t%s\t%s\t%s\n", name, (src == "" ? "-" : src), req, (dest == "" ? name : dest)
    name=""; src=""; req="false"; tgt=""; dest=""
  }
  /^\[\[runtime\]\]/ { flush(); next }
  /^name *=/     { split($0,a,"\""); name=a[2] }
  /^target *=/   { split($0,a,"\""); tgt=a[2] }
  /^source *=/   { split($0,a,"\""); src=a[2] }
  /^required *=/ { split($0,a,"="); req=(index($0,"true")>0 ? "true" : "false") }
  /^dest *=/     { split($0,a,"\""); dest=a[2] }
  END { flush() }
' "$MANIFEST")"

# v3.0.6 (BLD-010): build.ps1 already refused a manifest that declares nothing
# for the requested target; this script went on to stage nothing and "build" an
# app with no runtime. Same refusal, same words.
[ -n "$entries" ] || die "build/runtime-manifest.toml has no [[runtime]] entry for target $TARGET_ID.
       Add the entries for this target, or check the target id (declared ids:
       $(grep -o '^id = "[^"]*"' "$TARGETS" | sed 's/id = //' | tr '\n' ' '))"

# v3.0.6 (BLD-002): a build that needs a local payload used to EDIT this tracked
# file, point an entry at a directory on the build machine, and remember to put
# it back. A release tree was found shipping source = "dir:/tmp/r21-python" that
# way. The override now lives in the environment, so the committed manifest can
# stay FILL-ME:
#
#   CLOSE_RUNTIME_SOURCE_PYTHON=dir:/tmp/r21-python bash build.sh
#
# (name uppercased, '-' -> '_'). The inside-the-repository guard below still runs
# on the overridden value.
if env | grep -q '^CLOSE_RUNTIME_SOURCE_'; then
  entries="$(printf '%s\n' "$entries" | while IFS="$(printf '\t')" read -r o_name o_src o_req o_dest; do
    [ -n "$o_name" ] || continue
    o_var="CLOSE_RUNTIME_SOURCE_$(printf '%s' "$o_name" | tr 'a-z-' 'A-Z_')"
    o_val="${!o_var:-}"
    if [ -n "$o_val" ]; then
      printf '  note: %s overrides source for %s -> %s\n' "$o_var" "$o_name" "$o_val" >&2
      o_src="$o_val"
    fi
    printf '%s\t%s\t%s\t%s\n' "$o_name" "$o_src" "$o_req" "$o_dest"
  done)"
fi

# ── runtime lock (v1.0.95, audit BUG-04) ────────────────────────────────────
# v1.0.98 (audit P1-1): the counters are initialised HERE, before the lock
# check. They used to be reset to 0 three lines below it, which silently threw
# away the verdict — `CLOSE_REQUIRE_PINNED=1` could never stop a build.
missing_required=0
missing_optional=()
LOCK="build/runtime-lock/${TARGET_ID}.json"
# v3.0.6 (BLD-003, CI-001): this block used to count '"sha256": ""' over the
# whole lock, so the two `bundled` resources (close-cli / close-mcp - compiled by
# this very build, with no upstream artifact to pin) were counted as unpinned.
# The count could therefore never reach zero and CLOSE_REQUIRE_PINNED=1 could
# never be satisfied: a gate that cannot pass is not a gate. The rule now lives
# in ONE place, scripts/check-pin.py, which both entry points and both release
# workflows call; the grep count is gone.
if [ -f "$LOCK" ]; then
  say "  lock: $LOCK"
else
  printf '  %snote%s no %s — falling back to the manifest\n' "$YEL" "$OFF" "$LOCK"
fi
if command -v python3 >/dev/null 2>&1; then
  pin_rc=0
  if [ "${CLOSE_REQUIRE_PINNED:-0}" = "1" ]; then
    pin_out="$(python3 scripts/check-pin.py "$TARGET_ID" --require 2>&1)" || pin_rc=$?
  else
    pin_out="$(python3 scripts/check-pin.py "$TARGET_ID" 2>&1)" || pin_rc=$?
  fi
  printf '%s\n' "$pin_out" | sed 's/^/  /'
  if [ "$pin_rc" -eq 1 ]; then
    printf '  %sFAIL%s the lock and the manifest disagree - fix the data, not the gate\n' "$RED" "$OFF"
    missing_required=1
  elif [ "$pin_rc" -eq 2 ]; then
    printf '  %sFAIL%s required resources are unpinned and CLOSE_REQUIRE_PINNED=1\n' "$RED" "$OFF"
    missing_required=1
  fi
elif [ "${CLOSE_REQUIRE_PINNED:-0}" = "1" ]; then
  die "CLOSE_REQUIRE_PINNED=1 needs python3 to evaluate scripts/check-pin.py"
else
  printf '  %snote%s python3 not found - pin state not evaluated\n' "$YEL" "$OFF"
fi

while IFS=$'\t' read -r name src req r_dest; do
  [ -n "${name:-}" ] || continue
  [ "$src" = "-" ] && src=""
  case "$src" in
    bundled)
      say "  $name: compiled by this build" ;;
    FILL-ME|"")
      # Two ways to satisfy an entry: edit the manifest, or drop the files
      # straight into the target's payload directory. Both are accepted.
      # v1.0.98: accept the payload under EITHER key. Staging (§3) resolves
      # `dest` as well as `name`; checking only `name` here made the report lie
      # about a resource that would in fact have been bundled.
      if [ -n "$(ls -A "$PLATFORM_DIR/$name" 2>/dev/null | grep -v '^\.' || true)" ]; then
        say "  $name: present at $PLATFORM_DIR/$name"
      elif [ -n "$(ls -A "$PLATFORM_DIR/$r_dest" 2>/dev/null | grep -v '^\.' || true)" ]; then
        say "  $name: present at $PLATFORM_DIR/$r_dest"
      elif [ "$req" = "true" ]; then
        printf '  %sMISSING%s %s (required) — set source in %s, or put files in %s\n' \
          "$RED" "$OFF" "$name" "$MANIFEST" "$PLATFORM_DIR/$name/"
        missing_required=1
      else
        printf '  %smissing%s %s (optional)\n' "$YEL" "$OFF" "$name"
        missing_optional+=("$name")
      fi ;;
    dir:*)
      # v3.0 R11-E: a source INSIDE this repository is a self-inflicted wound.
      #
      # R10 pointed `source` at close-app/resources/python — a directory the
      # staging step itself deletes and re-creates. `cp` then reported
      # "identical", the payload was emptied, and the app shipped without its
      # runtime. The repository is the INPUT; staged resources are the output,
      # and one must never be the other.
      src_dir="${src#dir:}"
      src_real="$(cd "$src_dir" 2>/dev/null && pwd -P || true)"
      root_real="$(pwd -P)"
      case "$src_real" in
        "$root_real"|"$root_real"/*)
          die "runtime-manifest.toml: $name has source = \"dir:$src_dir\", which is INSIDE this repository ($root_real).
       That path cannot be a runtime source: staging deletes and re-creates
       close-app/resources/<dest>, so pointing at the repo staging area makes
       \`cp\` report \"identical\" and the bundle ship without the resource.
       Download the runtime OUTSIDE the repository (or use source = \"url:…\"/ \"FILL-ME\"
       with the payload under close-app/resources/platforms/$TARGET_ID/)." ;;
      esac
      if [ -d "$src_dir" ]; then
        say "  $name: from $src_dir"
      else
        printf '  %sMISSING%s %s: source dir %s does not exist\n' "$RED" "$OFF" "$name" "${src#dir:}"
        # v3.0.6 (BLD-005): this was '[ "$req" = "true" ] && missing_required=1',
        # whose FALSE branch returns 1 - the last command of the case branch, of
        # the loop body - and 'set -e' then killed the whole build. Every optional
        # 'dir:' resource that was simply absent aborted staging, which is the
        # opposite of what required = false promises.
        if [ "$req" = "true" ]; then
          missing_required=1
        else
          missing_optional+=("$name")
        fi
      fi ;;
    url:*|oss:*)
      # v1.0.98: same fix as the FILL-ME branch — `dest` is a real staging key.
      if [ -n "$(ls -A "$PLATFORM_DIR/$name" 2>/dev/null | grep -v '^\.' || true)" ]; then
        say "  $name: present at $PLATFORM_DIR/$name"
      elif [ -n "$(ls -A "$PLATFORM_DIR/$r_dest" 2>/dev/null | grep -v '^\.' || true)" ]; then
        say "  $name: present at $PLATFORM_DIR/$r_dest"
      else
        printf '  %sMISSING%s %s: run  bash scripts/fetch-runtime-resources.sh --target %s\n' "$RED" "$OFF" "$name" "$TARGET_ID"
        if [ "$req" = "true" ]; then
          missing_required=1
        else
          missing_optional+=("$name")
        fi
      fi ;;
    *)
      die "unknown source form for $name: $src" ;;
  esac
done <<< "$entries"

if [ "$missing_required" -ne 0 ]; then
  cat >&2 <<EOF

${RED}Build stopped: runtime resources are not configured.${OFF}

Everything this target needs is listed in
  $MANIFEST      (look for target = "$TARGET_ID")

For each entry showing FILL-ME, set either
  source = "dir:/absolute/path/to/the/binary"
or
  source = "url:https://example.com/archive.tar.gz"
then re-run:  bash build.sh --target $TARGET_ID

You can also drop the files straight into
  $PLATFORM_DIR/<name>/
See $PLATFORM_DIR/README.md for the exact layout.
EOF
  exit 2
fi

if [ "${#missing_optional[@]}" -gt 0 ]; then
  warn "optional resources absent: ${missing_optional[*]} — the build works but that feature degrades"
fi

if [ "$CHECK_ONLY" -eq 1 ]; then
  step "Check complete — all required prerequisites are present."
  exit 0
fi

# --------------------------------------------------------------- resource stage
step "[3/6] Staging resources for $TARGET_ID"
# v1.0.97: staging is driven by the MANIFEST, not by a hard-coded list.
#
# Two defects this replaces:
#   1. the destination was always `resources/<name>`, so the documented `dest`
#      field was dead — a resource that declared `dest = "tokenizers/deepseek"`
#      landed in `resources/tokenizer-deepseek` instead;
#   2. only `python` and `ollama` were staged, so every other resource type
#      (the tokenizer vocabulary, and anything added later) silently never
#      reached the bundle even when it was present on disk.
stage_one() {
  local name="$1" dest="$2" src out
  # v3.0.6 (BLD-001): `dest` is data from a data file, and the line below used
  # to hand it straight to `rm -rf`. dest = "." emptied close-app/resources/
  # (deleting the seven tracked READMEs the source package ships) and
  # dest = "../.." deleted files outside the repository. The resolver refuses
  # every escape shape and prints the path it vouched for, so the deletion
  # target is never a string concatenated from the manifest.
  if ! out="$(bash "$ROOT/scripts/validate-runtime-dest.sh" "$dest" "$RES" 2>&1)"; then
    die "runtime-manifest.toml: dest \"$dest\" (resource '$name') is not a safe staging path:
       $out"
  fi
  rm -rf "$out"
  mkdir -p "$out"
  src="$(printf '%s\n' "$entries" | awk -F'\t' -v n="$name" '$1==n{print $2; exit}')"
  case "$src" in
    "-"|"") rmdir "$out" 2>/dev/null || true; return 0 ;;
    bundled) rmdir "$out" 2>/dev/null || true; return 0 ;;
    dir:*)
      # A source directory that vanished between the check and staging is not a
      # reason to abort a build that promised to survive it.
      if [ -d "${src#dir:}" ]; then cp -R "${src#dir:}/." "$out/" ; fi ;;
    url:*|oss:*|FILL-ME)
      # The fetch script stages per resource NAME under the platform dir.
      if [ -d "$PLATFORM_DIR/$name" ] && [ -n "$(ls -A "$PLATFORM_DIR/$name" 2>/dev/null)" ]; then
        cp -R "$PLATFORM_DIR/$name/." "$out/"
      elif [ -d "$PLATFORM_DIR/$dest" ] && [ -n "$(ls -A "$PLATFORM_DIR/$dest" 2>/dev/null)" ]; then
        cp -R "$PLATFORM_DIR/$dest/." "$out/"
      fi ;;
  esac
  if [ -n "$(ls -A "$out" 2>/dev/null)" ]; then
    say "  staged $name -> resources/$dest"
  else
    rmdir "$out" 2>/dev/null || true
  fi
}
# The resolver requires an existing root, and create-then-validate is the wrong
# order for a path that is about to be deleted: create the root only.
mkdir -p "$RES"
while IFS="$(printf '\t')" read -r r_name r_src r_req r_dest; do
  [ -n "$r_name" ] || continue
  stage_one "$r_name" "${r_dest:-$r_name}"
done <<EOF_ENTRIES
$entries
EOF_ENTRIES

# v1.0.98 (audit P0-10): the bundle maps these directories by name. Tauri fails
# the build when a mapped path does not exist, so an optional resource that is
# simply absent (no webview2 outside Windows, say) must still leave an empty dir
# rather than aborting the bundle.
for keep in python cli tokenizers webview2; do
  mkdir -p "$RES/$keep"
done

# ------------------------------------------------------------------- compile
step "[4/6] Compiling CLI and MCP service"

if [ "$SIDECAR" -eq 1 ]; then
  # v1.1.3 (task D): the slot exists, the build does not. `harmonyos-arm64` is
  # declared so the manifest/lock/triple are honest and `--check` can validate
  # it, but a .hap is an ArkTS artifact built by DevEco/Hvigor, and the Rust side
  # is a cdylib loaded in-process (no execve from inside a .hap).
  cat >&2 <<EOF

${RED}Build stopped: '$TARGET_ID' is a sidecar target and has no build implementation.${OFF}

  What exists today: the slot in build/targets.toml, its runtime payload
  directory, its manifest entries and its lock. That is P0.
  What does not: compiling anything for it (P1).

  If you build the Rust side by hand, remember that $TRIPLE is a Tier 3
  rustc target with NO precompiled std — stable fails with "can't find crate
  for `std`". The only supported invocation is:

    rustup component add rust-src --toolchain nightly
    cargo +nightly build --target $TRIPLE -Z build-std=std,panic_abort

  CI MUST NOT attempt this on stable. Architecture and fill-in points:
  build/harmonyos.md
EOF
  exit 3
fi

mkdir -p "$RES/cli"
cargo build --release --locked -p close-cli -p close-mcp --target "$TRIPLE"
BIN_DIR="target/$TRIPLE/release"
# v3.0.6 (BLD-006): this used to fall back to target/release when the per-triple
# directory was missing. On a cross build target/release holds binaries built for
# the HOST, so the bundle shipped a working executable for the wrong
# architecture and only failed after install ("Exec format error").
[ -d "$BIN_DIR" ] || die "no $BIN_DIR after 'cargo build --target $TRIPLE'.
       A cross build writes there; target/release holds the HOST build and must
       never be copied into a bundle for $TRIPLE."
CLI_NAME="close"; MCP_NAME="close-mcp"
case "$TARGET_ID" in windows-*) CLI_NAME="close.exe"; MCP_NAME="close-mcp.exe" ;; esac
for b in "$CLI_NAME" "$MCP_NAME"; do
  [ -f "$BIN_DIR/$b" ] || die "missing $BIN_DIR/$b (cargo reported success, the file did not appear)"
done
# The triple is a promise about the binary's architecture. -b keeps the output
# to one line and works for Mach-O, ELF and PE alike.
WANT_ARCH=""
case "$TRIPLE" in
  aarch64-*|arm64-*) WANT_ARCH="arm64" ;;
  x86_64-*)          WANT_ARCH="x86_64" ;;
esac
if [ -n "$WANT_ARCH" ] && command -v file >/dev/null 2>&1; then
  for b in "$CLI_NAME" "$MCP_NAME"; do
    have="$(file -b "$BIN_DIR/$b" 2>/dev/null | tr 'A-Z' 'a-z' || true)"
    got=""
    case "$have" in
      *x86_64*|*x86-64*) got="x86_64" ;;
      *arm64*|*aarch64*) got="arm64" ;;
    esac
    if [ -n "$got" ] && [ "$got" != "$WANT_ARCH" ]; then
      die "$BIN_DIR/$b is a $got binary but $TRIPLE is $WANT_ARCH - refusing to bundle it"
    fi
  done
  say "  arch: $CLI_NAME and $MCP_NAME are $WANT_ARCH (file(1))"
fi
cp -f "$BIN_DIR/$CLI_NAME" "$RES/cli/$CLI_NAME"
cp -f "$BIN_DIR/$MCP_NAME" "$RES/cli/$MCP_NAME"
chmod +x "$RES/cli/$CLI_NAME" "$RES/cli/$MCP_NAME" 2>/dev/null || true

# v1.1.10: `close app` resolves the bundle through this sidecar; without it the
# lookup falls back to /Applications, which is wrong for a relocated install.
# (The PATH shim uses a different file — `~/.config/close/launcher.json`,
# written by the app on first launch, so moving the .app keeps `close` working.)
# The bundle that ships this file is the installed one.
CORE_VERSION="$(sed -n 's/^pub const CORE_VERSION: &str = "\(.*\)";/\1/p' close-core/src/lib.rs | head -1)"
[ -n "$CORE_VERSION" ] || die "cannot read CORE_VERSION from close-core/src/lib.rs"
# v3.0.6 (BLD-007): install.json tells 'close app' where the INSTALLED app is.
# close-cli/src/main.rs::resolve_app_bundle requires the value to be a directory
# and only the macOS arm launches it ('open -a'); elsewhere it spawns
# CLOSE_APP_BIN from PATH. So writing "/Applications/Close Agent.app" into a
# Windows or Linux bundle recorded a macOS fact about a platform that has no such
# path - and build.ps1 wrote nothing at all, so the two entry points disagreed.
case "$TARGET_ID" in
  macos-*)
    printf '{"app":"/Applications/Close Agent.app","version":"%s"}\n' "$CORE_VERSION" > "$RES/cli/install.json"
    say "  $RES/cli/install.json  (version $CORE_VERSION)" ;;
  *)
    rm -f "$RES/cli/install.json"
    say "  install.json: not written for $TARGET_ID (macOS-only sidecar; see close-cli/src/main.rs)" ;;
esac

# version gate: a 1.1.9 bundle once shipped a 1.1.7 CLI because only the bundle
# step was re-run after the version bump. Compare the manifest first, then the
# binary itself whenever the target can run on this host (a cross build cannot).
PKG_VERSION="$(grep -m1 '^version' close-cli/Cargo.toml | sed 's/.*"\(.*\)".*/\1/')"
[ "$PKG_VERSION" = "$CORE_VERSION" ] \
  || die "close-cli is $PKG_VERSION but CORE_VERSION is $CORE_VERSION"
HOST_TRIPLE="$(rustc -vV | sed -n 's/^host: //p')"
if [ "$TRIPLE" = "$HOST_TRIPLE" ]; then
  BIN_VERSION="$("$RES/cli/$CLI_NAME" --version 2>/dev/null | awk '{print $NF}')"
  [ "$BIN_VERSION" = "$CORE_VERSION" ] \
    || die "the built CLI reports '$BIN_VERSION' but this bundle is $CORE_VERSION"
  say "  version gate: CLI + bundle both $CORE_VERSION (host-runnable, checked by --version)"
else
  say "  version gate: manifest $CORE_VERSION (cross build, --version not runnable here)"
fi
say "  $RES/cli/$CLI_NAME"
say "  $RES/cli/$MCP_NAME"

step "[5/6] Building the desktop app"
# v3.0 R13-D: prove which commit is inside an installed .app.
#
# R12 was installed twice, once on the wrong build, because nothing inside the
# bundle said which source it came from. This file is written BEFORE compiling
# (so it ships inside the bundle and is covered by the signature) and is read
# back with one command:
#
#   cat "/Applications/Close Agent.app/Contents/Resources/build-info.json"
#
# It is deliberately not "the version": the version face does not move between
# rounds, the commit does.
GIT_HASH="$(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
GIT_DIRTY="clean"
if [ -n "$(git -C "$ROOT" status --porcelain 2>/dev/null | head -1)" ]; then
  GIT_DIRTY="tree-was-dirty-when-built"
fi
cat > "$RES/build-info.json" <<JSON
{
  "version": "$VERSION",
  "git_hash": "$GIT_HASH",
  "git_dirty": "$GIT_DIRTY",
  "built_at": "$(date -u +%Y-%m-%dT%H:%M:%SZ)",
  "built_by": "build.sh",
  "target": "$TRIPLE"
}
JSON
say "  $RES/build-info.json  ($GIT_HASH)"
if [ "$SKIP_BUNDLE" -eq 1 ]; then
  cargo build --release --locked --workspace --target "$TRIPLE"
  say "  (bundle skipped)"
else
  if [ "$(host_os)" = macos ]; then
    cargo tauri build --target "$TRIPLE" --bundles app
  else
    cargo tauri build --target "$TRIPLE"
  fi
fi

step "[6/6] Result"
if [ "$SKIP_BUNDLE" -eq 0 ]; then
  # v3.0 R11-E: the .dmg is produced only when it was ASKED for. --app-only
  # and the bare default both stop at bundle/macos/.
  if [ "$WITH_DMG" -eq 1 ] && [ "$(host_os)" = macos ]; then
    CLOSE_TRIPLE="$TRIPLE" bash scripts/build-macos-dmg.sh \
      || die "DMG step failed; --with-dmg was requested, so this build is not a success"
  elif [ "$(host_os)" = macos ]; then
    say "  bundle: bundle/macos/${APP_NAME}.app (no .dmg; pass --with-dmg for one)"
  fi
  # v1.1.3 (task D): Linux no longer ends at "tauri exited 0". The bundler emits
  # deb + AppImage (tauri.linux.conf.json); this step opens both and refuses a
  # package with no desktop entry, no close-cli payload or a wrong version.
  if [ "$(host_os)" = linux ]; then
    bash scripts/build-linux-packages.sh --triple "$TRIPLE" \
      || die "Linux artifact verification failed (see the FAIL lines above)"
  fi
  if [ -d "target/$TRIPLE/release/bundle" ]; then
    find "target/$TRIPLE/release/bundle" -maxdepth 2 \
      \( -name "*.dmg" -o -name "*.exe" -o -name "*.deb" -o -name "*.rpm" -o -name "*.AppImage" -o -name "*.hap" \) 2>/dev/null \
      | while read -r f; do say "  artifact: $f"; done
  fi
fi
say ""
say "Done: $APP_NAME $VERSION ($TARGET_ID)"
