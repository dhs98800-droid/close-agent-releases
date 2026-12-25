#!/usr/bin/env bash
# =============================================================================
# Close Agent 1.1.4 — Linux artifact verification and post-processing
# =============================================================================
#
#   bash scripts/build-linux-packages.sh [--triple T] [--dist DIR] [--require deb,appimage]
#
# Why this exists: until v1.1.4 the Linux chain stopped at "did Tauri exit 0?".
# The shared tauri.conf.json says `bundle.targets = ["app"]`, which Linux cannot
# build, and no script looked inside whatever came out. A .deb that installs no
# desktop entry, or one whose bundled close-cli/ is empty, is a green build and a
# broken install.
#
# What it checks, per artifact:
#   deb      control fields (Package/Version/Depends), data payload
#            (/usr/bin/<app>, resources/close-cli/close, resources/python/…),
#            the .desktop entry (Exec must not be an absolute path, Icon set)
#   appimage ELF header, executable bit, embedded AppDir marker
#
# It never signs, never uploads and never launches the GUI — the WebKitGTK that
# a real launch test needs belongs to the target distro, not to the build host.
# =============================================================================
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

TRIPLE=""
DIST=""
REQUIRE="deb,appimage"
GRN=$'\033[32m'; RED=$'\033[31m'; YEL=$'\033[33m'; OFF=$'\033[0m'
say()  { printf '%s\n' "$*"; }
step() { printf '\n%s==> %s%s\n' "$GRN" "$*" "$OFF"; }
warn() { printf '%swarn: %s%s\n' "$YEL" "$*" "$OFF"; }
PROBLEMS=0
bad()  { printf '%sFAIL%s %s\n' "$RED" "$OFF" "$*" >&2; PROBLEMS=$((PROBLEMS + 1)); }

missing_value() { printf 'ERROR: %s requires a value (try --help)\n' "$1" >&2; exit 2; }
while [ $# -gt 0 ]; do
  case "$1" in
    --triple)  [ $# -ge 2 ] || missing_value "--triple";  TRIPLE="$2"; shift 2 ;;
    --dist)    [ $# -ge 2 ] || missing_value "--dist";    DIST="$2"; shift 2 ;;
    --require) [ $# -ge 2 ] || missing_value "--require"; REQUIRE="$2"; shift 2 ;;
    -h|--help) sed -n '2,30p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) printf 'unknown argument: %s (try --help)\n' "$1" >&2; exit 2 ;;
  esac
done

VERSION="$(grep -m1 '^version' Cargo.toml | sed 's/.*"\(.*\)".*/\1/')"
APP_NAME="$(sed -n 's/.*"productName": "\([^"]*\)".*/\1/p' close-app/tauri.conf.json)"
[ -n "$APP_NAME" ] || APP_NAME="Close Agent"

if [ -z "$TRIPLE" ]; then
  case "$(uname -s)-$(uname -m)" in
    Linux-x86_64|Linux-amd64)  TRIPLE="x86_64-unknown-linux-gnu" ;;
    Linux-aarch64|Linux-arm64) TRIPLE="aarch64-unknown-linux-gnu" ;;
    *) printf 'cannot infer a Linux triple on this host; pass --triple\n' >&2; exit 2 ;;
  esac
fi

BUNDLE="$ROOT/target/$TRIPLE/release/bundle"
step "Linux artifacts — $APP_NAME $VERSION ($TRIPLE)"
say "  bundle dir: $BUNDLE"
say "  required:   $REQUIRE"

if [ ! -d "$BUNDLE" ]; then
  printf '\n%sno bundle directory. Build first:  bash build.sh --target linux-x86_64%s\n' \
    "$RED" "$OFF" >&2
  exit 1
fi

want() { case ",$REQUIRE," in *",$1,"*) return 0 ;; *) return 1 ;; esac; }
have() { command -v "$1" >/dev/null 2>&1; }

TMP=""
cleanup() { if [ -n "$TMP" ]; then rm -rf "$TMP"; fi; }
trap cleanup EXIT

# A Debian package is an `ar` archive holding control.tar.* + data.tar.*.
deb_pick_member() { # <deb> <data|control> <out-file>
  local deb="$1" which="$2" out="$3" member=""
  if have dpkg-deb; then
    if [ "$which" = "data" ]; then
      dpkg-deb --fsys-tarfile "$deb" > "$out" 2>/dev/null && [ -s "$out" ] && return 0
    else
      dpkg-deb --ctrl-tarfile "$deb" > "$out" 2>/dev/null && [ -s "$out" ] && return 0
    fi
  fi
  # No dpkg-deb (a maintainer verifying a downloaded artifact on macOS, say).
  # `ar` is NOT portable enough for this: BSD ar refuses to read a GNU-style
  # archive cleanly and writes its own `__.SYMDEF` member, which silently turns
  # "no data.tar.*" into a false failure. Parse the ar container directly.
  have python3 || return 1
  python3 - "$deb" "$which" "$out" <<'PY'
import sys

deb, which, out = sys.argv[1], sys.argv[2], sys.argv[3]
blob = open(deb, "rb").read()
if not blob.startswith(b"!<arch>\n"):
    sys.exit(1)
off, size_total = 8, len(blob)
found = None
while off + 60 <= size_total:
    header = blob[off:off + 60]
    name = header[0:16].decode("latin1").strip().rstrip("/")
    try:
        size = int(header[48:58].decode("latin1").strip() or 0)
    except ValueError:
        sys.exit(1)
    if name.startswith(which + ".tar"):
        found = blob[off + 60:off + 60 + size]
        break
    off += 60 + size + (size % 2)
if not found:
    sys.exit(1)
open(out, "wb").write(found)
PY
}

check_desktop_entry() { # <desktop-file> <label>
  local f="$1" label="$2" exec="" icon=""
  if [ ! -s "$f" ]; then bad "$label: empty .desktop entry"; return; fi
  grep -q '^Type=Application' "$f" || bad "$label: .desktop has no Type=Application"
  exec="$(sed -n 's/^Exec=//p' "$f" | head -1)"
  icon="$(sed -n 's/^Icon=//p' "$f" | head -1)"
  if [ -z "$exec" ]; then bad "$label: .desktop has no Exec="; fi
  case "$exec" in
    /*) bad "$label: Exec=$exec is an absolute path (breaks on any other install prefix)" ;;
  esac
  if [ -z "$icon" ]; then bad "$label: .desktop has no Icon="; fi
  grep -q '^Name=' "$f" || bad "$label: .desktop has no Name="
  say "  ok   $label: .desktop entry (Exec=$exec Icon=$icon)"
}

# ------------------------------------------------------------------------- deb
step "[1/3] deb"
seen_deb=0
for deb in "$BUNDLE"/deb/*.deb; do
  if [ ! -e "$deb" ]; then continue; fi
  seen_deb=$((seen_deb + 1))
  say "  package: $(basename "$deb") ($(du -h "$deb" | cut -f1))"

  TMP="$(mktemp -d)"
  DATA="$TMP/data.tar"
  CTRL="$TMP/control.tar"
  LIST="$TMP/data.list"

  if ! deb_pick_member "$deb" data "$DATA"; then
    bad "$(basename "$deb"): no data.tar.* inside the archive"
    rm -rf "$TMP"; TMP=""; continue
  fi
  if ! tar -tf "$DATA" > "$LIST" 2>/dev/null; then
    bad "$(basename "$deb"): data archive is unreadable"
    rm -rf "$TMP"; TMP=""; continue
  fi

  grep -Eq 'usr/bin/[^/]*close' "$LIST" \
    || bad "$(basename "$deb"): no /usr/bin/*close* binary"
  grep -q 'resources/close-cli/close' "$LIST" \
    || bad "$(basename "$deb"): bundled close-cli/close is not in the package"
  grep -q 'resources/close-mcp/close-mcp\|resources/close-cli/close-mcp' "$LIST" \
    || warn "$(basename "$deb"): close-mcp not found in the payload (MCP features degrade)"
  if grep -q 'resources/python/' "$LIST"; then
    say "  ok   python payload present"
  else
    warn "python payload absent — installs fine, Python-backed features stay off"
  fi

  if deb_pick_member "$deb" control "$CTRL"; then
    mkdir -p "$TMP/ctl"
    if ! { tar -xf "$CTRL" -C "$TMP/ctl" ./control 2>/dev/null || tar -xf "$CTRL" -C "$TMP/ctl" control 2>/dev/null; }; then
      bad "$(basename "$deb"): control archive has no ./control"
    else
      CONTROL="$TMP/ctl/control"
      pkg="$(sed -n 's/^Package: //p' "$CONTROL" | head -1)"
      ver="$(sed -n 's/^Version: //p' "$CONTROL" | head -1)"
      dep="$(sed -n 's/^Depends: //p' "$CONTROL" | head -1)"
      say "  control: Package=$pkg Version=$ver"
      if [ -n "$pkg" ]; then say "  ok   Package field"; else bad "$(basename "$deb"): control has no Package"; fi
      case "$ver" in
        "$VERSION"*) say "  ok   Version matches Cargo.toml ($VERSION)" ;;
        *) bad "$(basename "$deb"): Version=$ver does not match Cargo.toml ($VERSION)" ;;
      esac
      case "$dep" in
        *webkit2gtk*) say "  ok   Depends names webkit2gtk" ;;
        *) bad "$(basename "$deb"): Depends does not name webkit2gtk ($dep)" ;;
      esac
    fi
  else
    bad "$(basename "$deb"): no control.tar.* inside the archive"
  fi

  # `|| true`: under `set -o pipefail` a no-match grep would end the script at
  # the assignment instead of reporting the missing desktop entry.
  entry="$( { grep -E '(^|/)applications/[^/]*\.desktop$' "$LIST" || true; } | head -1)"
  if [ -n "$entry" ]; then
    mkdir -p "$TMP/fs"
    rel="$(printf '%s' "$entry" | sed 's|^\./||')"
    tar -xf "$DATA" -C "$TMP/fs" "$rel" 2>/dev/null \
      || tar -xf "$DATA" -C "$TMP/fs" "$entry" 2>/dev/null || true
    found="$(find "$TMP/fs" -name '*.desktop' 2>/dev/null | head -1)"
    if [ -n "$found" ]; then
      check_desktop_entry "$found" "$(basename "$deb")"
    else
      bad "$(basename "$deb"): .desktop is listed but could not be extracted"
    fi
  else
    bad "$(basename "$deb"): no /usr/share/applications/*.desktop in the package"
  fi
  rm -rf "$TMP"; TMP=""
done

if [ "$seen_deb" -eq 0 ]; then
  if want deb; then bad "no .deb under bundle/deb (tauri.linux.conf.json asks for one)"; fi
else
  say "  ok   $seen_deb deb package(s)"
fi

# -------------------------------------------------------------------- appimage
step "[2/3] appimage"
seen_ai=0
for ai in "$BUNDLE"/appimage/*.AppImage; do
  if [ ! -e "$ai" ]; then continue; fi
  seen_ai=$((seen_ai + 1))
  say "  package: $(basename "$ai") ($(du -h "$ai" | cut -f1))"
  if head -c 4 "$ai" | od -An -c | grep -q '177   E   L   F'; then
    say "  ok   ELF header"
  else
    bad "$(basename "$ai"): not an ELF image (a type-2 AppImage is an ELF)"
  fi
  if [ ! -x "$ai" ]; then chmod +x "$ai"; warn "$(basename "$ai") was not executable; chmod +x applied"; fi
  size="$(wc -c < "$ai" | tr -d ' ')"
  if [ "$size" -lt 5000000 ]; then
    bad "$(basename "$ai"): only $size bytes — that is not a bundled app"
  fi
  if grep -aq 'AppRun' "$ai"; then
    say "  ok   AppDir runtime marker found"
  else
    warn "$(basename "$ai"): no AppRun marker; run it on the target distro to be sure"
  fi
  say "  note: this script does not launch the AppImage (needs the distro's WebKitGTK)"
done
if [ "$seen_ai" -eq 0 ]; then
  if want appimage; then bad "no .AppImage under bundle/appimage (tauri.linux.conf.json asks for one)"; fi
else
  say "  ok   $seen_ai AppImage(s)"
fi

# --------------------------------------------------------------------- summary
step "[3/3] summary"
if [ -n "$DIST" ]; then
  mkdir -p "$DIST"
  for f in "$BUNDLE"/deb/*.deb "$BUNDLE"/appimage/*.AppImage; do
    if [ ! -e "$f" ]; then continue; fi
    cp -f "$f" "$DIST/"
    say "  copied $(basename "$f") -> $DIST"
  done
fi

if [ "$PROBLEMS" -ne 0 ]; then
  printf '\n%s%d problem(s) with the Linux artifacts.%s\n' "$RED" "$PROBLEMS" "$OFF" >&2
  printf 'A .deb that installs but has no desktop entry or no close-cli is a green build and a broken install.\n' >&2
  exit 1
fi

for f in "$BUNDLE"/deb/*.deb "$BUNDLE"/appimage/*.AppImage; do
  if [ ! -e "$f" ]; then continue; fi
  if have shasum; then shasum -a 256 "$f"; else sha256sum "$f"; fi
done > "$BUNDLE/SHA256SUMS" 2>/dev/null || true
if [ -s "$BUNDLE/SHA256SUMS" ]; then say "  wrote $BUNDLE/SHA256SUMS"; fi

say ""
say "Linux artifacts OK: $APP_NAME $VERSION ($TRIPLE)"
