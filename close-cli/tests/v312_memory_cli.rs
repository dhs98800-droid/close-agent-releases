//! v3.1.2 — close memory CLI end to end against an isolated data root.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("close-cli-memory-{tag}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_in(base: &Path, args: &[&str]) -> Output {
    let home = base.join("home");
    let data = base.join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    for key in ["CLOSE_CODE_API_KEY", "CLOSE_OPENAI_API_KEY", "CLOSE_APP_SERVER"] {
        cmd.env_remove(key);
    }
    cmd.args(args)
        .env("NO_COLOR", "1")
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", data)
        .output()
        .expect("the close binary must run")
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).to_string()
}
fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).to_string()
}

#[test]
fn memory_cli_add_list_search_remove_round_trip() {
    let base = unique_dir("roundtrip");
    let o = run_in(&base, &["memory", "add", "validation drink is lapsang-88", "--id", "drink", "--scope", "global", "--tags", "pref,drink", "--json"]);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", stderr(&o));
    let body: serde_json::Value = serde_json::from_str(&stdout(&o)).expect("json");
    assert_eq!(body["ok"], true);
    assert_eq!(body["id"], "drink");
    assert_eq!(body["scope"], "global");
    assert_eq!(body["replaced"], false);

    // Update in place.
    let o = run_in(&base, &["memory", "add", "validation drink is lapsang-89", "--id", "drink", "--scope", "global", "--json"]);
    let body: serde_json::Value = serde_json::from_str(&stdout(&o)).expect("json");
    assert_eq!(body["replaced"], true);

    // Cross-session entry from another conversation id.
    let o = run_in(&base, &["memory", "add", "deploy uses blue-green", "--scope", "session:sess-A", "--json"]);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", stderr(&o));

    let o = run_in(&base, &["memory", "search", "lapsang", "--json"]);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", stderr(&o));
    let body: serde_json::Value = serde_json::from_str(&stdout(&o)).expect("json");
    assert_eq!(body["entries"].as_array().unwrap().len(), 1);
    assert_eq!(body["entries"][0]["id"], "drink");

    // Default search is cross-session.
    let o = run_in(&base, &["memory", "search", "blue-green", "--json"]);
    let body: serde_json::Value = serde_json::from_str(&stdout(&o)).expect("json");
    assert_eq!(body["entries"][0]["scope"]["kind"], "session");
    assert_eq!(body["entries"][0]["scope"]["id"], "sess-A");

    // Human list output.
    let o = run_in(&base, &["memory", "list", "--scope", "global"]);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", stderr(&o));
    assert!(stdout(&o).contains("[global] drink"), "{}", stdout(&o));
    assert!(stdout(&o).contains("lapsang-89"));

    let o = run_in(&base, &["memory", "remove", "drink", "--json"]);
    let body: serde_json::Value = serde_json::from_str(&stdout(&o)).expect("json");
    assert_eq!(body["removed"], true);
    let o = run_in(&base, &["memory", "remove", "drink", "--json"]);
    let body: serde_json::Value = serde_json::from_str(&stdout(&o)).expect("json");
    assert_eq!(body["removed"], false);

    // Invalid scope fails loudly.
    let o = run_in(&base, &["memory", "add", "x", "--scope", "bogus"]);
    assert_ne!(o.status.code(), Some(0));
    assert!(stderr(&o).contains("unknown scope"), "{}", stderr(&o));
}

#[test]
fn memory_cli_derives_id_and_accepts_comma_tags() {
    let base = unique_dir("derive");
    let o = run_in(&base, &["memory", "add", "CI uses cargo nextest", "--scope", "global", "--tags", "build,ci", "--json"]);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", stderr(&o));
    let body: serde_json::Value = serde_json::from_str(&stdout(&o)).expect("json");
    let id = body["id"].as_str().unwrap();
    assert!(id.starts_with("mem-"), "{id}");
    let o = run_in(&base, &["memory", "list", "--json"]);
    let body: serde_json::Value = serde_json::from_str(&stdout(&o)).expect("json");
    assert_eq!(body["entries"][0]["tags"], serde_json::json!(["build", "ci"]));
}
