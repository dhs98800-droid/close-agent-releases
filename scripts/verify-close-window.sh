#!/usr/bin/env bash
# Run the real-window close contract test (close-app/tests/v3_close_window.rs).
#
# That test builds/spawns the real close-app binary, which opens a real Tauri
# window (WebviewWindowBuilder) and closes it through CLOSE_QA_CLOSE_AFTER_MS.
# It stays #[ignore]d by default because the default suite must not take over
# the screen or require an interactive desktop session. This script is the
# explicit manual / display-equipped CI entry point named by the test module.
#
# Usage: bash scripts/verify-close-window.sh
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
# The ignored test locates the binary at <repo>/target/debug/close-app.
export CARGO_TARGET_DIR="$ROOT/target"
cargo build --workspace --bins
exec cargo test -p close-app --test v3_close_window -- --ignored --nocapture
