#!/bin/sh
# =============================================================================
# Close Agent @VERSION@ - Linux command-line installer (@ARCH@)
#
# Installs the standalone close CLI/TUI (and close-mcp when present) on any
# glibc Linux distribution. No package manager is required.
#
#   sh install.sh
#       install to /opt/close-agent and link /usr/local/bin/close
#   PREFIX=$HOME/.local/share/close-agent BINDIR=$HOME/.local/bin sh install.sh
#       install without root
#   sh install.sh --uninstall
#       remove the links this script made and the installed directory
#
# User data (~/.close-code, ~/.local/share/close) is never touched.
# =============================================================================
set -eu
VERSION="@VERSION@"
ARCH="@ARCH@"
SRC_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
PREFIX="${PREFIX:-/opt/close-agent}"
BINDIR="${BINDIR:-/usr/local/bin}"
ACTION="${1:-install}"

say() { printf '%s\n' "$*"; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

[ -f "$SRC_DIR/close" ] || die "close binary not found next to install.sh"

uninstall() {
  for name in close close-mcp; do
    link="$BINDIR/$name"
    if [ -L "$link" ]; then
      target="$(readlink "$link" 2>/dev/null || true)"
      case "$target" in
        "$PREFIX"/*)
          rm -f "$link"
          say "removed $link"
          ;;
      esac
    fi
  done
  case "$PREFIX" in
    ""|"/"|"/usr"|"/usr/local"|"/opt") die "refusing to remove PREFIX=$PREFIX" ;;
  esac
  if [ -d "$PREFIX" ]; then
    rm -rf "$PREFIX"
    say "removed $PREFIX"
  fi
  say "user data (~/.close-code, ~/.local/share/close) was not touched"
}

if [ "$ACTION" = "--uninstall" ] || [ "$ACTION" = "uninstall" ]; then
  uninstall
  exit 0
fi

[ "$(uname -s)" = "Linux" ] || say "warning: this package is built for Linux ($ARCH); current kernel is $(uname -s)"
if [ "$(uname -m)" != "$ARCH" ]; then
  say "warning: this package is built for $ARCH; current machine is $(uname -m)"
fi

mkdir -p "$PREFIX" "$BINDIR" 2>/dev/null || die "cannot create $PREFIX / $BINDIR (run with sudo, or set PREFIX and BINDIR)"
cp -f "$SRC_DIR/close" "$PREFIX/close"
chmod 755 "$PREFIX/close"
if [ -f "$SRC_DIR/close-mcp" ]; then
  cp -f "$SRC_DIR/close-mcp" "$PREFIX/close-mcp"
  chmod 755 "$PREFIX/close-mcp"
fi
for f in README.md LICENSE build-info.json; do
  if [ -f "$SRC_DIR/$f" ]; then
    cp -f "$SRC_DIR/$f" "$PREFIX/$f"
  fi
done
ln -sf "$PREFIX/close" "$BINDIR/close"
if [ -f "$PREFIX/close-mcp" ]; then
  ln -sf "$PREFIX/close-mcp" "$BINDIR/close-mcp"
fi

say "Close Agent $VERSION installed"
say "  binary : $PREFIX/close"
say "  command: $BINDIR/close"
case ":$PATH:" in
  *":$BINDIR:"*) ;;
  *) say "note: $BINDIR is not on PATH; add it to your shell profile" ;;
esac
say "Run: close --version"
