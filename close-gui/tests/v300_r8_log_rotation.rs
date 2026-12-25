//! v3.0 R8-H6: the log cannot grow without bound, and CLOSE_LOG_DIR decides
//! where it lives.
//!
//! Rotation used to be checked once at start-up, so a long run still filled the
//! disk. This test runs in its own process (a tracing subscriber is global) and
//! writes far more than the limit.

use std::path::PathBuf;

#[test]
fn the_log_rotates_at_the_limit_and_keeps_one_previous_file() {
    let dir = std::env::temp_dir().join(format!("close_r8_logs_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("CLOSE_LOG_DIR", &dir);
    std::env::set_var("RUST_LOG", "warn");

    let path = close_gui::logging::init_file_logging().expect("file logging installs");
    assert_eq!(path, dir.join("close-app.log"), "CLOSE_LOG_DIR decides the location");

    // 12 MB of log lines: past the 8 MB limit with room to spare.
    let payload = "x".repeat(200);
    for i in 0..60_000 {
        tracing::warn!(n = i, payload = %payload, "rotation fixture line");
    }
    // Flush whatever the writer still holds.
    tracing::info!("done");

    let current = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let rotated: PathBuf = path.with_extension("log.1");
    let previous = std::fs::metadata(&rotated).map(|m| m.len()).unwrap_or(0);

    assert!(
        current <= close_gui::logging::MAX_BYTES + 64 * 1024,
        "the live file stays at or under the limit (got {current} bytes)"
    );
    assert!(previous > 0, "the previous generation is kept at {}", rotated.display());
    let total = current + previous;
    assert!(
        total <= 2 * (close_gui::logging::MAX_BYTES + 64 * 1024),
        "two generations at most, so disk use is bounded (got {total} bytes)"
    );
}
