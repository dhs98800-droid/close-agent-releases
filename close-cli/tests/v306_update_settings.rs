//! v3.0.6 — automatic updates are on by default, and the switch + its inputs
//! round trip through `close settings`.
//!
//! The CLI is a real process here (as in `v300_cli_parity.rs`), so what this
//! proves is the whole path: argv -> config.toml -> `settings show`. The GUI
//! writes the same keys through `POST /api/settings`, which shares the
//! validator (`close_core::update::apply_setting`), so a script and the pane
//! cannot disagree about a value or a refusal.

use std::path::PathBuf;
use std::process::{Command, Output};

fn run_in(dir: &PathBuf, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_close"))
        .args(args)
        .env("CLOSE_CODE_DATA_DIR", dir)
        .env("CLOSE_CODE_HOME", dir)
        .env("NO_COLOR", "1")
        .output()
        .expect("the close binary must run")
}

fn show(dir: &PathBuf) -> serde_json::Value {
    let o = run_in(dir, &["settings", "show", "--json"]);
    assert!(
        o.status.success(),
        "settings show failed: {}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    serde_json::from_slice(&o.stdout).expect("settings show --json")
}

fn temp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("close-cli-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).ok();
    dir
}

#[test]
fn the_auto_update_switch_is_on_and_round_trips() {
    let dir = temp("update-on");

    // Out of the box: ON, 6 h, no source, no key.
    let s = show(&dir);
    assert_eq!(s["auto-update"].as_str(), Some("on"), "a fresh install updates itself");
    assert_eq!(s["update-check-hours"].as_str(), Some("6 h"));
    assert_eq!(s["update-source"].as_str(), Some("none"));
    assert_eq!(s["update-pubkey"].as_str(), Some("none"));

    // Off, then on again — the switch the settings pane owns.
    let o = run_in(&dir, &["settings", "set", "auto-update", "off"]);
    assert!(o.status.success(), "set off failed: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(show(&dir)["auto-update"].as_str(), Some("off"));

    let o = run_in(&dir, &["settings", "set", "auto-update", "on"]);
    assert!(o.status.success(), "set on failed: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(show(&dir)["auto-update"].as_str(), Some("on"));

    // A word that is neither on nor off is refused, and the stored value stays.
    let o = run_in(&dir, &["settings", "set", "auto-update", "maybe"]);
    assert!(!o.status.success(), "an unknown value must fail");
    let err = format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(err.contains("auto-update"), "the refusal must name the key: {err}");
    assert_eq!(show(&dir)["auto-update"].as_str(), Some("on"), "a refusal stores nothing");
}

#[test]
fn the_check_frequency_is_configurable_and_bounded() {
    let dir = temp("update-hours");

    let o = run_in(&dir, &["settings", "set", "update-check-hours", "12"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(show(&dir)["update-check-hours"].as_str(), Some("12 h"));

    // 0 = back to the documented default.
    let o = run_in(&dir, &["settings", "set", "update-check-hours", "0"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(show(&dir)["update-check-hours"].as_str(), Some("6 h"));

    for bad in ["200", "daily", "-1"] {
        let o = run_in(&dir, &["settings", "set", "--", "update-check-hours", bad]);
        assert!(!o.status.success(), "`{bad}` must be refused");
        assert_eq!(
            show(&dir)["update-check-hours"].as_str(),
            Some("6 h"),
            "a refused `{bad}` changes nothing"
        );
    }
}

#[test]
fn the_update_source_and_the_public_key_are_written_where_the_app_reads_them() {
    let dir = temp("update-source");

    let o = run_in(&dir, &["settings", "set", "update-source", "https://dl.example.com/latest.json"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(
        show(&dir)["update-source"].as_str(),
        Some("https://dl.example.com/latest.json")
    );

    let o = run_in(&dir, &["settings", "set", "update-source", "owner/name"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(show(&dir)["update-source"].as_str(), Some("github:owner/name"));

    let o = run_in(&dir, &["settings", "set", "update-source", "ftp://nope"]);
    assert!(!o.status.success(), "a scheme the loader cannot use must be refused");
    assert_eq!(show(&dir)["update-source"].as_str(), Some("github:owner/name"));

    // The public key goes to <config>/update/trusted-keys.txt, the file the
    // updater reads; `show` reports only a prefix.
    let key = "a".repeat(64);
    let o = run_in(&dir, &["settings", "set", "update-pubkey", &key]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let written = std::fs::read_to_string(dir.join("update").join("trusted-keys.txt"))
        .expect("trusted-keys.txt must exist");
    assert_eq!(written.trim(), key, "the file holds exactly the key");
    assert_eq!(
        show(&dir)["update-pubkey"].as_str(),
        Some("aaaaaaaaaaaa… (1 key)"),
        "show reports a prefix, never the whole key"
    );

    // Junk is refused and the anchor stays.
    let o = run_in(&dir, &["settings", "set", "update-pubkey", "nope"]);
    assert!(!o.status.success());
    let still = std::fs::read_to_string(dir.join("update").join("trusted-keys.txt")).expect("kept");
    assert_eq!(still.trim(), key);

    // `none` removes it, which is how a user revokes a key.
    let o = run_in(&dir, &["settings", "set", "update-pubkey", "none"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(show(&dir)["update-pubkey"].as_str(), Some("none"));
}
