//! v3.1.2 red probe (baseline-compatible): close memory subcommand.
use std::process::Command;

#[test]
fn baseline_cli_has_no_memory_subcommand() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_close"))
        .args(["memory", "list", "--json"])
        .env("CLOSE_CODE_HOME", &home)
        .env("CLOSE_CODE_DATA_DIR", &data)
        .env("CLOSE_CODE_KEYRING", "memory")
        .env("NO_COLOR", "1")
        .output()
        .expect("close runs");
    assert_eq!(out.status.code(), Some(0), "close memory list failed: {:?}", String::from_utf8_lossy(&out.stderr));
    let body: serde_json::Value = serde_json::from_slice(&out.stdout).expect("json output");
    assert_eq!(body["ok"], true);
}
