#!/usr/bin/env bash
# One command to run the deep end-to-end scenario bench.
#
#   evals/scenarios/run.sh                     # all scenarios
#   evals/scenarios/run.sh --scenario kill     # one of them
#
# The CLI is built from THIS worktree into THIS worktree's own target dir
# (target/deep), so the bench cannot pick up a binary another checkout left
# behind. A binary handed in through CLOSE_BIN is used only if it is not older
# than the sources it is supposed to come from: a stale binary is an error, not
# a silent fallback. (CLOSE_ALLOW_STALE=1 is the deliberate escape hatch: it
# skips the freshness check and says so.)
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$here/../.." && pwd)"
target="${CLOSE_TARGET_DIR:-$repo/target/deep}"

# Anything newer than the binary means the binary does not describe these
# sources. Prints the first such file (relative to the repo) and nothing when
# the binary is up to date.
#
# A crate's tests/ (and benches/ examples/) are NOT sources of the binary: cargo
# does not relink for them. Counting them made the check impossible to satisfy —
# a fresh source package ships test files whose mtime is newer than whatever
# binary came with it, the rebuild is a 0.2 s no-op, and the post-build check
# refused with EXIT=2 forever ("the build did not pick these sources up"), which
# is exactly the state a third party hit on the first command. The check still
# refuses a genuinely stale binary; it just no longer counts a file that cannot
# change it.
stale_after() { # $1 = binary path
  local bin="$1"
  find "$repo" \
    \( -name target -o -name .git -o -name node_modules \) -prune -o \
    \( -path "$repo/tests" -o -path "$repo/*/tests" \
       -o -path "$repo/*/benches" -o -path "$repo/*/examples" \) -prune -o \
    \( -name '*.rs' -o -name Cargo.toml -o -name Cargo.lock \) -type f \
    -newer "$bin" -print -quit 2>/dev/null
}

# The report records which tree the binary came from, so a later reader can
# reproduce it without trusting this shell's state.
export CLOSE_TARGET_DIR="$target"
# The build below is the one that starves a machine: eight-way cargo on a
# 18-core box has taken load past 350. Whoever runs the bench gets the project's
# own limit unless they deliberately raise it.
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-2}"

if [ -n "${CLOSE_BIN:-}" ]; then
  export CLOSE_BIN_SOURCE=given
  if [ ! -x "$CLOSE_BIN" ]; then
    echo "CLOSE_BIN=$CLOSE_BIN is not an executable file." >&2
    echo "  build one from this worktree (evals/scenarios/run.sh with no CLOSE_BIN does that), or drop CLOSE_BIN." >&2
    exit 2
  fi
  newer="$(stale_after "$CLOSE_BIN")"
  if [ -n "$newer" ] && [ "${CLOSE_ALLOW_STALE:-0}" != "1" ]; then
    echo "refusing to run a stale binary: $CLOSE_BIN" >&2
    echo "  newer than it: ${newer#$repo/}" >&2
    echo "  rebuild it from this worktree, or set CLOSE_ALLOW_STALE=1 if you really mean to measure an old build." >&2
    exit 2
  fi
  bin="$CLOSE_BIN"
else
  export CLOSE_BIN_SOURCE=built
  bin="$target/debug/close"
  newer="$(stale_after "$bin" 2>/dev/null || true)"
  if [ -x "$bin" ] && [ -z "$newer" ]; then
    : # up to date
  else
    if [ -n "$newer" ]; then
      echo "rebuilding: $bin is older than ${newer#$repo/}" >&2
    else
      echo "building the CLI into $target ..." >&2
    fi
    ( cd "$repo" && CARGO_TARGET_DIR="$target" cargo build -p close-cli --bin close )
    if [ ! -x "$bin" ]; then
      echo "cargo finished but $bin is still missing -- refusing to guess which binary to run." >&2
      exit 2
    fi
    newer="$(stale_after "$bin")"
    if [ -n "$newer" ]; then
      echo "cargo finished but $bin is still older than ${newer#$repo/}:" >&2
      echo "  the build did not pick these sources up (shared target dir?). Refusing to measure a stale binary." >&2
      exit 2
    fi
  fi
fi

exec python3 "$here/run_scenarios.py" --bin "$bin" "$@"
