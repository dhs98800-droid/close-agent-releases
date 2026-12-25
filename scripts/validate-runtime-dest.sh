#!/usr/bin/env bash
# =============================================================================
# validate-runtime-dest.sh — the only place a manifest `dest` becomes a path
# =============================================================================
# build.sh / build.ps1 each do `rm -rf <resources>/<dest>` before staging a
# runtime resource. `dest` comes from build/runtime-manifest.toml, a data file,
# so it is untrusted input:
#
#   dest = "."      deletes every tracked file under close-app/resources/
#                   (including the READMEs the source package ships)
#   dest = "../.."  walks out of the repository and deletes whatever it reaches
#
# Neither is a typo a reviewer notices in a diff, and the same file already
# guarded the `dir:` SOURCE against living inside the repository — the
# destination needed the same guard and did not have it.
#
# Usage:  bash scripts/validate-runtime-dest.sh <dest> <resources-root>
#   exit 0   prints the resolved absolute staging path on stdout
#   exit 1   prints the reason on stderr, and nothing has been deleted
#
# The four rules:
#   1. non-empty
#   2. no ".." component
#   3. not absolute (no leading "/", no drive letter, no backslash)
#   4. the resolved real path is still inside <resources-root>
#
# Rule 4 is checked twice on purpose: lexically first (so a bad dest creates
# nothing at all, not even a directory on the way out), then again through
# symlinks, because `dest = "python"` where `python` is a symlink to /tmp is
# the same escape spelled differently.
set -euo pipefail

dest="${1-}"
root="${2-}"

refuse() { printf '%s\n' "$*" >&2; exit 1; }

[ -n "$dest" ] || refuse "empty dest"
[ -n "$root" ] || refuse "empty resources root"

case "$dest" in
  /*)        refuse "absolute path: $dest" ;;
  [A-Za-z]:*) refuse "absolute path (drive letter): $dest" ;;
  *\\*)      refuse "backslash in dest (a Windows separator is an escape on POSIX): $dest" ;;
esac

[ -d "$root" ] || refuse "resources root does not exist: $root"
root_real="$(cd "$root" && pwd -P)"

# Walk the components. Each must be a plain name; each existing prefix must
# resolve inside the root, so a symlinked component cannot move the target.
cur="$root_real"
rest="$dest"
while [ -n "$rest" ]; do
  case "$rest" in
    */*) part="${rest%%/*}"; rest="${rest#*/}" ;;
    *)   part="$rest";        rest="" ;;
  esac
  case "$part" in
    "") refuse "empty path component (double slash): $dest" ;;
    .)  refuse "\".\" is the resources root itself — staging it would delete every tracked file under $root_real" ;;
    ..) refuse "\"..\" escapes the resources root: $dest" ;;
  esac
  cur="$cur/$part"
  if [ -L "$cur" ]; then
    link_real="$(cd "$cur" 2>/dev/null && pwd -P)" \
      || refuse "symlink component resolves nowhere: $part"
    case "$link_real/" in
      "$root_real"/*) : ;;
      *) refuse "symlink component \"$part\" resolves outside the resources root ($link_real)" ;;
    esac
  fi
done

target="$root_real/$dest"
if [ -e "$target" ]; then
  target_real="$(cd "$target" && pwd -P)"
  [ "$target_real" != "$root_real" ] \
    || refuse "\"$dest\" resolves to the resources root itself — staging would delete every tracked file under $root_real"
  case "$target_real/" in
    "$root_real"/*) : ;;
    *) refuse "\"$dest\" resolves outside the resources root ($target_real)" ;;
  esac
  printf '%s\n' "$target_real"
else
  printf '%s\n' "$target"
fi
