//! v5.3.0: the sandbox tier a user picks survives a restart of the CLI.
//!
//! The write happens in the settings sheet (the TUI), the read happens in
//! every later process. This test drives the REAL binary against throwaway
//! config and data roots, so the user's own ~/.close-code/config.toml is
//! never touched.

use std::path::PathBuf;
use std::process::Command;

fn scratch(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base = std::env::temp_dir().join(format!(
        "close-cli-v530-{tag}-{}-{nanos}",
        std::process::id()
    ));
    let home = base.join("home");
    let data = base.join("data");
    let workspace = base.join("workspace");
    for dir in [&home, &data, &workspace] {
        std::fs::create_dir_all(dir).unwrap();
    }
    (base, home, data)
}

#[test]
fn the_sandbox_tier_is_read_back_by_a_new_process() {
    let (base, home, data) = scratch("sandbox-persist");
    let workspace = base.join("workspace");

    // The settings sheet writes the tier to disk (the same write the TUI
    // performs when the user picks a tier).
    let mut cfg = close_core::config::Config::default();
    cfg.tools.sandbox = "read-only".to_string();
    cfg.save(&home.join("config.toml")).expect("the config is written");

    // A NEW process reads it back.
    let out = Command::new(env!("CARGO_BIN_EXE_close"))
        .args(["sandbox", "show"])
        .current_dir(&workspace)
        .env("CLOSE_CODE_HOME", &home)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("NO_COLOR", "1")
        .output()
        .expect("the close binary runs");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("read-only"),
        "the saved tier must be read back by the next process: {stdout}"
    );
    let _ = std::fs::remove_dir_all(&base);
}
