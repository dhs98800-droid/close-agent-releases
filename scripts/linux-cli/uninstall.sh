#!/bin/sh
# Remove the Close Agent Linux command-line install made by install.sh.
# Honours PREFIX and BINDIR, the same way install.sh does.
set -eu
DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
exec sh "$DIR/install.sh" --uninstall
