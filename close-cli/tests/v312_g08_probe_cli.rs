//! v3.1.2 G08 reverse probe (CLI surface).
//! Uses only baseline symbols, so it compiles and fails on the old tree.

use std::path::PathBuf;
use std::process::Command;

use close_gui::db::Db;

fn unique_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "close-cli-g08-probe-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_in(home: &std::path::Path, data: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_close"))
        .args(args)
        .env("NO_COLOR", "1")
        .env("CLOSE_CODE_HOME", home)
        .env("CLOSE_CODE_DATA_DIR", data)
        .output()
        .expect("close binary runs")
}

#[test]
fn probe_cli_search_prints_snippet_location_and_json_envelope() {
    let base = unique_dir("json");
    let home = base.join("home");
    let data = base.join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    let msg_id;
    {
        let db = Db::open_at(&data.join("close.db")).unwrap();
        db.create_session("aaaa1111-0000-4000-8000-000000000001", "Probe title", "2026-03-01T00:00:00Z")
            .unwrap();
        msg_id = db
            .add_message(
                "aaaa1111-0000-4000-8000-000000000001",
                "user",
                "the cliprobeneedle appears inside the message body",
                None,
                "2026-03-01T00:01:00Z",
            )
            .unwrap();
    }
    let json_out = run_in(&home, &data, &["session", "search", "cliprobeneedle", "--json"]);
    assert_eq!(
        json_out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&json_out.stderr)
    );
    let body: serde_json::Value =
        serde_json::from_slice(&json_out.stdout).expect("search --json is valid JSON");
    let groups = body["content_groups"]
        .as_array()
        .unwrap_or_else(|| panic!("content_groups missing from CLI JSON: {body}"));
    assert_eq!(groups.len(), 1, "{body}");
    let hit = &groups[0]["hits"][0];
    assert_eq!(hit["message_id"], msg_id, "message id is in the JSON hit: {body}");
    assert!(
        hit["snippet"].as_str().unwrap_or("").contains("cliprobeneedle"),
        "snippet is in the JSON hit: {body}"
    );
    assert_eq!(body["total_hits"], 1, "{body}");

    let human = run_in(&home, &data, &["session", "search", "cliprobeneedle"]);
    assert_eq!(
        human.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&human.stderr)
    );
    let out = String::from_utf8_lossy(&human.stdout);
    assert!(out.contains("aaaa1111"), "short session id printed: {out}");
    assert!(out.contains(&format!("#{msg_id}")), "message id printed: {out}");
    assert!(out.contains("cliprobeneedle"), "matching snippet printed: {out}");
}
