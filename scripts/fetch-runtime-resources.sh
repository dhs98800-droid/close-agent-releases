#!/usr/bin/env bash
# =============================================================================
# Close Agent 1.0.72 — prepare runtime resources from build/runtime-manifest.toml
# =============================================================================
#
# The manifest is the single source of truth for the non-Rust binaries a release
# needs (Python, the WebView2 bootstrapper; there has been no inference engine
# since 1.0.120). This script fills close-app/resources/platforms/<target>/<name>/
# for ONE target.
#
#   bash scripts/fetch-runtime-resources.sh --target macos-aarch64
#   bash scripts/fetch-runtime-resources.sh --target windows-x86_64
#   bash scripts/fetch-runtime-resources.sh --target macos-aarch64 --list
#
#   # import from a directory you already have (an installed app, a DMG, a
#   # manual download) — this is the "offline / bring your own" path:
#   bash scripts/fetch-runtime-resources.sh --target macos-aarch64 \
#        --from-dir python=/path/to/python --from-dir ollama=/path/to/ollama
#
# It never downloads anything implicitly: a `url:` / `oss:` entry is fetched only
# when you run this script. `build.sh` refuses to build when a required entry is
# still unresolved, and tells you to run this.
#
# v1.0.95 (audit BUG-04): the resolved answer for this target lives in
# build/runtime-lock/<target>.json. When the lock carries a `url` for a resource
# it WINS over the manifest, which is what lets the source ZIP ship
# `source = "FILL-ME"` while a release build resolves everything from the lock.
# Set CLOSE_REQUIRE_PINNED=1 (or pass --strict) and an entry with no pinned
# sha256 becomes a hard error instead of a warning — production must not download
# an unverified binary.
# =============================================================================
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
MANIFEST="build/runtime-manifest.toml"
CACHE="build/.cache"

RED=$'\033[31m'; GRN=$'\033[32m'; YEL=$'\033[33m'; OFF=$'\033[0m'
say()  { printf '%s\n' "$*"; }
step() { printf '\n%s==> %s%s\n' "$GRN" "$*" "$OFF"; }
warn() { printf '%swarn: %s%s\n' "$YEL" "$*" "$OFF"; }
die()  { printf '\n%sERROR: %s%s\n' "$RED" "$*" "$OFF" >&2; exit 1; }

TARGET_ID=""
LIST_ONLY=0
STRICT=0
UNRESOLVED_REQ=0
[ "${CLOSE_REQUIRE_PINNED:-0}" = "1" ] && STRICT=1
declare -a FROM_DIRS=()
while [ $# -gt 0 ]; do
  case "$1" in
    --target)
      [ $# -ge 2 ] || die "--target requires a value (e.g. --target macos-aarch64)"
      TARGET_ID="$2"; shift 2 ;;
    --list)     LIST_ONLY=1; shift ;;
    --strict)   STRICT=1; shift ;;
    --from-dir)
      [ $# -ge 2 ] || die "--from-dir requires a value (name=path)"
      FROM_DIRS+=("$2"); shift 2 ;;
    -h|--help)  sed -n '2,40p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *)          die "unknown argument: $1 (try --help)" ;;
  esac
done
[ -n "$TARGET_ID" ] || die "--target is required (e.g. --target macos-aarch64)"
# The container check needs the OS family, not the full target id.
case "$TARGET_ID" in
  macos-*)   TARGET_OS=macos ;;
  windows-*) TARGET_OS=windows ;;
  linux-*)   TARGET_OS=linux ;;
  *)         TARGET_OS=unknown ;;
esac

[ -f "$MANIFEST" ] || die "missing $MANIFEST"

# runtime_dir for this target (falls back to the target id itself)
RUNTIME_REL="$(awk -v t="$TARGET_ID" '
  /^id *=/          { split($0,a,"\""); id=a[2] }
  /^runtime_dir *=/ { split($0,a,"\""); if (id==t) { print a[2]; exit } }
' build/targets.toml)"
[ -n "$RUNTIME_REL" ] || RUNTIME_REL="$TARGET_ID"
DEST_ROOT="close-app/resources/platforms/$RUNTIME_REL"

# Columns, tab separated (same fields the manifest and lock define):
#   name  source  sha256  required  dest  version
# `dest` is the payload directory name (platform README: "each one is a
# subdirectory whose name matches the dest field"); it falls back to name.
entries="$(awk -v t="$TARGET_ID" '
  function flush() {
    # v1.0.98 (audit P0-4): `*` means every target.
    if (name != "" && (tgt == t || tgt == "*"))
      printf "%s\t%s\t%s\t%s\t%s\t%s\n", name, (src == "" ? "-" : src), (sha == "" ? "-" : sha), req, (dest == "" ? name : dest), (ver == "" ? "-" : ver)
    name=""; tgt=""; src=""; sha=""; req="false"; dest=""; ver=""
  }
  /^\[\[runtime\]\]/ { flush(); next }
  /^name *=/     { split($0,a,"\""); name=a[2] }
  /^target *=/   { split($0,a,"\""); tgt=a[2] }
  /^source *=/   { split($0,a,"\""); src=a[2] }
  /^sha256 *=/   { split($0,a,"\""); sha=a[2] }
  /^dest *=/     { split($0,a,"\""); dest=a[2] }
  /^version *=/  { split($0,a,"\""); ver=a[2] }
  /^required *=/ { req=(index($0,"true")>0 ? "true" : "false") }
  END { flush() }
' "$MANIFEST")"

# ── runtime lock (v1.0.95, audit BUG-04) ────────────────────────────────────
LOCK="build/runtime-lock/${TARGET_ID}.json"
lock_field() {   # name, field -> value ("" when absent, no lock, or no python3)
  [ -f "$LOCK" ] || return 0
  command -v python3 >/dev/null 2>&1 || return 0
  python3 - "$LOCK" "$1" "$2" <<'PY' 2>/dev/null || true
import json, sys
try:
    doc = json.load(open(sys.argv[1]))
except Exception:
    raise SystemExit(0)
for r in doc.get("resources", []):
    if r.get("name") == sys.argv[2]:
        print(r.get(sys.argv[3], "") or "")
        break
PY
}
lock_sha() { lock_field "$1" sha256; }

# SCR-004: can the lock be read at all?
#
# lock_field() has to stay quiet inside $(...), so its failure cannot be seen by
# the caller. This runs once, outside any substitution, and reports the state:
# 0 = no lock or a readable one, 2 = the lock exists but cannot be parsed (or
# python3 is missing). A broken lock used to look exactly like "nothing is
# pinned", and a required binary was ingested with no digest at all.
lock_state() {
  [ -f "$LOCK" ] || return 0
  command -v python3 >/dev/null 2>&1 || return 2
  python3 - "$LOCK" <<'PY' 2>/dev/null || return 2
import json, sys
try:
    json.load(open(sys.argv[1]))
except Exception:
    raise SystemExit(2)
PY
}
lock_url() { lock_field "$1" url; }

# A lock URL is authoritative; fall back to the manifest's `source` otherwise.
effective_source() {
  local nm="$1" src="$2" lu
  lu="$(lock_url "$nm")"
  if [ -n "$lu" ]; then printf 'url:%s' "$lu"; else printf '%s' "$src"; fi
}

LOCK_BROKEN=""
if ! lock_state; then
  LOCK_BROKEN="yes"
  warn "cannot read the runtime lock $LOCK (missing python3, or invalid JSON) - every digest below is unavailable"
fi

step "Runtime resources for $TARGET_ID"
printf '%-12s %-10s %-8s %-9s %s\n' RESOURCE VERSION REQUIRED SHA256 SOURCE
while IFS=$'\t' read -r name src sha req dest ver; do
  [ -n "${name:-}" ] || continue
  [ "$src" = "-" ] && src=""
  [ "$sha" = "-" ] && sha=""
  [ "$dest" = "-" ] && dest=""
  [ "$ver" = "-" ] && ver=""
  eff="$(effective_source "$name" "$src")"
  lsha="$(lock_sha "$name")"
  [ -n "$lsha" ] && sha="$lsha"
  printf '%-12s %-10s %-8s %-9s %s\n' "$name" "${ver:--}" "$req" "$([ -n "$sha" ] && echo pinned || echo UNPINNED)" "${eff:--}"
done <<< "$entries"

if [ "$LIST_ONLY" -eq 1 ]; then
  say ""
  say "Manifest: $MANIFEST"
  say "Payload target: $DEST_ROOT"
  exit 0
fi

# ── integrity checks: size, container, structure (v1.0.98, audit P1-5) ─────
# A digest alone answers "are these the bytes we published?". It does not answer
# "is this a Windows binary?" - the classic failure is a lock entry pointing at
# the wrong platform's archive, or a truncated download whose digest was never
# pinned. These three checks close that gap, and they run AFTER staging so the
# bytes that were just copied/downloaded are the bytes that get checked.
lock_size() {
  [ -f "$LOCK" ] || { echo ""; return; }
  python3 - "$LOCK" "$1" 2>/dev/null <<'PY' || echo ""
import json,sys
try:
    d=json.load(open(sys.argv[1]))
    for r in d.get("resources",[]):
        if r.get("name")==sys.argv[2]:
            print(int(r.get("size") or 0)); break
    else:
        print("")
except Exception:
    print("")
PY
}

dir_bytes() {  # total bytes of regular files under a directory (portable: BSD + GNU)
  local total=0 f size
  while IFS= read -r -d '' f; do
    size="$(wc -c < "$f" 2>/dev/null | tr -d '[:space:]')"
    [ -n "$size" ] || size=0
    total=$(( total + size ))
  done < <(find "$1" -type f -not -name 'README.md' -print0 2>/dev/null)
  printf '%s\n' "$total"
}

# First four bytes of a file, as hex, without needing `file`.
magic_of() { od -An -tx1 -N4 "$1" 2>/dev/null | tr -d ' \n'; }

container_ok() {  # file, expected os
  case "$2" in
    macos)   # Mach-O 64 (feedfacf) or universal (cafebabe) or 32-bit (feedface)
             case "$1" in cffaedfe|feedfacf|cafebabe|feedface|cefaedfe) return 0 ;; esac ;;
    windows) case "$1" in 4d5a*) return 0 ;; esac ;;                    # "MZ"
    linux)   case "$1" in 7f454c46) return 0 ;; esac ;;                  # ELF
    *) return 0 ;;
  esac
  return 1
}

# Is a downloaded/cached archive complete enough to unpack? Checks the
# container magic and, for archives we can list, that the container parses.
# This is what stops a truncated download from being unpacked when no sha256
# is pinned (non-strict mode).
archive_looks_valid() {  # path
  local f="$1" probe="$1" m
  [ -s "$f" ] || return 1
  m="$(magic_of "$f")"
  # Downloads are validated as <archive>.part before the atomic rename.
  case "$probe" in *.part) probe="${probe%.part}" ;; esac
  case "$probe" in
    *.tar.gz|*.tgz)
      case "$m" in 1f8b*) ;; *) return 1 ;; esac
      tar -tzf "$f" >/dev/null 2>&1 || return 1 ;;
    *.tar.xz)
      case "$m" in fd377a58*) ;; *) return 1 ;; esac
      tar -tJf "$f" >/dev/null 2>&1 || return 1 ;;
    *.zip)
      case "$m" in 504b0304|504b0506|504b0708) ;; *) return 1 ;; esac
      if command -v unzip >/dev/null 2>&1; then unzip -tq "$f" >/dev/null 2>&1 || return 1; fi ;;
    *.exe)
      case "$m" in 4d5a*) ;; *) return 1 ;; esac ;;
    *) return 0 ;;
  esac
  return 0
}

cache_size_ok() {  # archive, name
  local f="$1" nm="$2" want got
  want="$(lock_size "$nm")"
  if [ -n "$want" ] && [ "$want" -gt 0 ] 2>/dev/null; then
    got="$(wc -c < "$f" | tr -d '[:space:]')"
    [ "$got" = "$want" ] || return 1
  fi
  return 0
}

entry_dest() {  # resource name -> payload directory name (dest, fallback name)
  local nm="$1" d
  d="$(printf '%s\n' "$entries" | awk -F'\t' -v n="$nm" '$1==n { print $5; exit }')"
  [ -n "$d" ] && [ "$d" != "-" ] || d="$nm"
  printf '%s' "$d"
}

# Validate and clean only the destination subdirectory under DEST_ROOT. The
# resolver refuses ".", "..", absolute paths and escaping symlinks, so this can
# never delete outside the target's payload directory.
prepare_dest() {  # dest -> resolved path on stdout
  local dest="$1" out
  mkdir -p "$DEST_ROOT"
  out="$(bash "$ROOT/scripts/validate-runtime-dest.sh" "$dest" "$DEST_ROOT" 2>&1)" \
    || die "dest \"$dest\" is not a safe staging path: $out"
  rm -rf "$out"
  mkdir -p "$out"
  printf '%s' "$out"
}

verify_staged() {  # name, dest, target_os
  local nm="$1" dest="$2" os="$3" dir="$DEST_ROOT/$2" bad=0 f m want
  [ -d "$dir" ] || return 0
  want="$(lock_size "$nm")"
  if [ -n "$want" ] && [ "$want" -gt 0 ] 2>/dev/null; then
    local got; got="$(dir_bytes "$dir")"
    if [ "$got" != "$want" ]; then
      printf '  %sFAIL%s %s: staged size %s != pinned %s\n' "$RED" "$OFF" "$nm" "$got" "$want"
      bad=1
    else
      say "  size OK for $nm ($got bytes)"
    fi
  fi
  # Only executables are architecture-checked; a vocabulary JSON has no arch.
  while IFS= read -r f; do
    [ -n "$f" ] || continue
    m="$(magic_of "$f")"
    # A `#!` script (magic 2321, the CPython tarball ships its entry points
    # with the execute bit set) makes no claim about the platform it runs on,
    # so it is not an architecture check: only container images are.
    case "$m" in 2321*) continue ;; esac
    container_ok "$m" "$os" || {
      printf '  %sFAIL%s %s: %s is not a %s executable (magic %s)\n' \
        "$RED" "$OFF" "$nm" "$(basename "$f")" "$os" "$m"
      bad=1
    }
  done <<EOF_EXE
$(find "$dir" -type f -perm -u+x -size +1k 2>/dev/null | head -40)
EOF_EXE
  [ "$bad" -eq 0 ]
}

mkdir -p "$CACHE"

# ------------------------------------------------------------ --from-dir copy
# Each resource lives under DEST_ROOT/<dest>; replace that subdirectory (not
# the whole platform dir) so a re-import cannot accumulate stale files.
for spec in "${FROM_DIRS[@]:-}"; do
  [ -n "$spec" ] || continue
  name="${spec%%=*}"
  dir="${spec#*=}"
  [ "$name" != "$spec" ] || die "--from-dir expects name=path, got: $spec"
  [ -d "$dir" ] || die "--from-dir $name: '$dir' is not a directory"
  dest="$(entry_dest "$name")"
  out="$(prepare_dest "$dest")"
  cp -R "$dir/." "$out/"
  say "  copied $name <- $dir -> $DEST_ROOT/$dest"
done

# --------------------------------------------------------------- url fetch
while IFS=$'\t' read -r name src sha req dest ver; do
  [ -n "${name:-}" ] || continue
  [ "$src" = "-" ] && src=""
  [ "$sha" = "-" ] && sha=""
  [ "$dest" = "-" ] && dest=""
  [ "$ver" = "-" ] && ver=""
  [ -n "$dest" ] || dest="$name"
  src="$(effective_source "$name" "$src")"
  # the lock's digest wins over the manifest's when both exist
  ls_sha="$(lock_sha "$name")"
  [ -n "$ls_sha" ] && sha="$ls_sha"
  if [ -n "$LOCK_BROKEN" ] && [ "$req" = "true" ]; then
    die "the runtime lock $LOCK cannot be read, so '$name' has no pinned digest.
Fix or regenerate the lock (scripts/generate-runtime-lock.py) and run this again.
Refusing to unpack an unverified required binary into the resource tree."
  fi
  case "$src" in
    oss:*)
      [ -n "${CLOSE_OSS_BASE_URL:-}" ] \
        || die "$name uses oss: but CLOSE_OSS_BASE_URL is not set"
      url="${CLOSE_OSS_BASE_URL%/}/${src#oss:}"
      ;;
    url:*)
      url="${src#url:}"
      archive="$CACHE/${name}-${TARGET_ID}-$(basename "${url%%\?*}")"
      part="$archive.part"
      if [ -f "$archive" ]; then
        if cache_size_ok "$archive" "$name" && archive_looks_valid "$archive"; then
          say "  cached $name: $archive"
        else
          warn "cached archive for $name failed size/magic check; removing and downloading again"
          rm -f "$archive"
        fi
      fi
      if [ ! -f "$archive" ]; then
        say "  downloading $name ($ver) ..."
        rm -f "$part"
        if ! curl -fL --retry 3 --connect-timeout 20 -o "$part" "$url"; then
          rm -f "$part"
          die "download failed for $name: $url"
        fi
        # Validate the .part before it becomes the cache: an interrupted or
        # corrupt download must never be mistaken for a cached archive.
        if ! archive_looks_valid "$part"; then
          rm -f "$part"
          die "downloaded archive for $name is invalid or truncated: $url"
        fi
        mv -f "$part" "$archive"
      fi
      if [ -n "$sha" ]; then
        actual="$(shasum -a 256 "$archive" | awk '{print $1}')"
        if [ "$actual" != "$sha" ]; then
          rm -f "$archive"
          die "sha256 mismatch for $name
  expected: $sha
  actual:   $actual
The bad file was discarded (it will be downloaded again next run). Update
build/runtime-manifest.toml or the lock if the pinned digest is wrong."
        fi
        say "  sha256 OK for $name"
      elif [ "$STRICT" -eq 1 ]; then
        rm -f "$archive"
        die "$name has no pinned sha256 and strict mode is on.
Pin it in $LOCK (scripts/generate-runtime-lock.py) before a production build.
The unpinned download was discarded."
      else
        warn "$name has no pinned sha256 — integrity NOT verified"
      fi
      out="$(prepare_dest "$dest")"
      case "$archive" in
        *.tar.gz|*.tgz) tar -xzf "$archive" -C "$out" --strip-components=1 2>/dev/null \
                          || tar -xzf "$archive" -C "$out" ;;
        *.tar.xz)       tar -xJf "$archive" -C "$out" --strip-components=1 2>/dev/null \
                          || tar -xJf "$archive" -C "$out" ;;
        *.zip)          unzip -q -o "$archive" -d "$out" ;;
        *.exe)          cp -f "$archive" "$out/" ;;
        *)              die "do not know how to unpack $archive (expected .tar.gz/.tar.xz/.zip/.exe)" ;;
      esac
      say "  unpacked $name -> $DEST_ROOT/$dest"
      ;;
    dir:*)
      d="${src#dir:}"
      [ -d "$d" ] || die "dir: source for $name does not exist: $d"
      out="$(prepare_dest "$dest")"
      cp -R "$d/." "$out/"
      say "  copied $name <- $d"
      ;;
    bundled)
      : ;;
    FILL-ME|"")
      if [ "$req" = "true" ]; then
        UNRESOLVED_REQ=$((UNRESOLVED_REQ + 1))
        printf '  %sUNRESOLVED%s %s — set `source` in %s\n' "$RED" "$OFF" "$name" "$MANIFEST"
      else
        printf '  %soptional%s %s — set `source` if you want it bundled\n' "$YEL" "$OFF" "$name"
      fi
      ;;
  esac
done <<< "$entries"

# ── integrity checks, AFTER staging: verify the newly copied/unpacked bytes ─
integrity_bad=0
while IFS=$'\t' read -r v_nm v_src v_sha v_req v_dest v_ver; do
  [ -n "$v_nm" ] || continue
  [ -n "$v_dest" ] || v_dest="$v_nm"
  [ "$v_src" = "bundled" ] && continue
  [ -d "$DEST_ROOT/$v_dest" ] || continue
  verify_staged "$v_nm" "$v_dest" "$TARGET_OS" || integrity_bad=1
done <<EOF_V
$entries
EOF_V
if [ "$integrity_bad" -ne 0 ]; then
  die "integrity check failed for $TARGET_ID — see the FAIL lines above"
fi

if [ "$UNRESOLVED_REQ" -gt 0 ]; then
  say ""
  printf '%s%d required resource(s) are unresolved.%s\n' "$RED" "$UNRESOLVED_REQ" "$OFF"
  say "Edit $MANIFEST (or fill $LOCK) and run this again."
  exit 1
fi

step "Done"
say "Resources for $TARGET_ID live in: $DEST_ROOT"
say "Next:  bash build.sh --target $TARGET_ID"
