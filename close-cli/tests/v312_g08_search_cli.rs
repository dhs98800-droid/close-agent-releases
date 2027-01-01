//! v3.1.2 G08: close session search CLI regressions.
//!
//! Drives the real close binary against a throwaway data root, seeded through
//! the shared close_gui::db::Db so the test sees exactly the same SQLite rows
//! the GUI uses.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use close_gui::db::Db;

fn unique_dir(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "close-cli-g08-{tag}-{}-{n}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn env_dirs(base: &Path) -> (PathBuf, PathBuf) {
    let home = base.join("home");
    let data = base.join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    (home, data)
}

fn run_in(home: &Path, data: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_close"));
    for key in [
        "HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy",
        "NO_PROXY", "no_proxy", "CLOSE_APP_SERVER", "CLOSE_CODE_API_KEY",
        "CLOSE_OPENAI_API_KEY", "CLOSE_THEME", "CLOSE_CODE_TOOLS_DIR",
    ] {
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

fn with_db(base: &Path, f: impl FnOnce(&Db)) -> (PathBuf, PathBuf) {
    let (home, data) = env_dirs(base);
    let db = Db::open_at(&data.join("close.db")).unwrap();
    f(&db);
    (home, data)
}

#[test]
fn cli_search_json_and_human_share_gui_envelope() {
    let base = unique_dir("envelope");
    let (home, data) = with_db(&base, |db| {
        db.create_session("abcdef12-0000-4000-8000-000000000001", "CLI search session", "2026-03-01T10:00:00Z")
            .unwrap();
        db.add_message(
            "abcdef12-0000-4000-8000-000000000001",
            "user",
            "the cli quantumkey phrase here",
            None,
            "2026-03-01T10:01:00Z",
        )
        .unwrap();
        db.add_message(
            "abcdef12-0000-4000-8000-000000000001",
            "assistant",
            "an answer without the term",
            None,
            "2026-03-01T10:02:00Z",
        )
        .unwrap();
        db.create_session("fedcba98-0000-4000-8000-000000000002", "quantumkey in title", "2026-03-02T10:00:00Z")
            .unwrap();
    });

    let o = run_in(&home, &data, &["session", "search", "quantumkey", "--json"]);
    assert_eq!(o.status.code(), Some(0), "stderr: {}", stderr(&o));
    let body: serde_json::Value = serde_json::from_str(&stdout(&o)).expect("valid json");
    assert_eq!(body["ok"], true);
    assert_eq!(body["query"], "quantumkey");
    assert_eq!(body["scope"], "all");
    assert_eq!(body["total_hits"], 1);
    assert_eq!(body["total_sessions"], 2);
    assert_eq!(body["has_more"], false);
    assert_eq!(body["index_status"], "ok");
    let groups = body["content_groups"].as_array().expect("content_groups");
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["session"]["id"], "abcdef12-0000-4000-8000-000000000001");
    let hit = &groups[0]["hits"][0];
    assert_eq!(hit["role"], "user");
    assert!(hit["message_id"].as_i64().unwrap() > 0);
    assert_eq!(hit["seq"], 1);
    let snippet = hit["snippet"].as_str().unwrap();
    assert!(snippet.contains("quantumkey"), "snippet: {snippet}");
    assert!(hit["highlights"].as_array().unwrap().len() >= 1);
    let title_matches = body["title_matches"].as_array().unwrap();
    assert_eq!(title_matches.len(), 1);
    assert_eq!(title_matches[0]["id"], "fedcba98-0000-4000-8000-000000000002");
    // The legacy sessions array and all fields match the HTTP envelope.
    let sessions = body["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 2);

    let mid = hit["message_id"].as_i64().unwrap();
    let human = run_in(&home, &data, &["session", "search", "quantumkey"]);
    assert_eq!(human.status.code(), Some(0), "stderr: {}", stderr(&human));
    let out = stdout(&human);
    assert!(out.contains("abcdef12"), "human output has the short session id: {out}");
    assert!(out.contains("CLI search session"), "human output has the session title: {out}");
    assert!(out.contains(&format!("#{mid}")), "human output has the message id: {out}");
    assert!(out.contains("Messages"), "human output groups message hits: {out}");
    assert!(out.contains("Titles"), "human output groups title matches: {out}");
    assert!(out.contains("quantumkey in title"), "human output lists title match: {out}");
    assert!(out.contains("quantumkey"), "human output shows the matching snippet: {out}");

    // --content excludes the title-only conversation; --title excludes hits.
    let content = run_in(&home, &data, &["session", "search", "quantumkey", "--content", "--json"]);
    assert_eq!(content.status.code(), Some(0), "stderr: {}", stderr(&content));
    let cbody: serde_json::Value = serde_json::from_str(&stdout(&content)).unwrap();
    assert_eq!(cbody["scope"], "content");
    assert_eq!(cbody["title_matches"].as_array().unwrap().len(), 0);
    let title = run_in(&home, &data, &["session", "search", "quantumkey", "--title", "--json"]);
    assert_eq!(title.status.code(), Some(0), "stderr: {}", stderr(&title));
    let tbody: serde_json::Value = serde_json::from_str(&stdout(&title)).unwrap();
    assert_eq!(tbody["scope"], "title");
    assert_eq!(tbody["content_groups"].as_array().unwrap().len(), 0);
    assert_eq!(tbody["total_hits"], 0);
}

#[test]
fn cli_search_handles_special_chars_empty_query_and_validation() {
    let base = unique_dir("special");
    let (home, data) = with_db(&base, |db| {
        db.create_session("11112222-0000-4000-8000-000000000001", "Special session", "2026-03-01T00:00:00Z")
            .unwrap();
        db.add_message(
            "11112222-0000-4000-8000-000000000001",
            "user",
            "literal alpha*beta (gamma) AND OR NOT near:field",
            None,
            "2026-03-01T00:01:00Z",
        )
        .unwrap();
    });

    for q in ["alpha*beta", "(gamma)", "AND", "near:field", "\"", "' OR 1=1 --", "***"] {
        let o = run_in(&home, &data, &["session", "search", q]);
        assert_eq!(o.status.code(), Some(0), "query {q:?} failed: {}", stderr(&o));
        let out = stdout(&o);
        assert!(!out.trim().is_empty(), "query {q:?} printed nothing");
    }
    let hit = run_in(&home, &data, &["session", "search", "alpha*beta", "--json"]);
    assert_eq!(hit.status.code(), Some(0), "stderr: {}", stderr(&hit));
    let body: serde_json::Value = serde_json::from_str(&stdout(&hit)).unwrap();
    assert_eq!(body["total_hits"], 1, "special-char literal search finds content: {body}");

    // Empty query keeps the conversation list behavior.
    let empty = run_in(&home, &data, &["session", "search", ""]);
    assert_eq!(empty.status.code(), Some(0), "stderr: {}", stderr(&empty));
    let out = stdout(&empty);
    assert!(out.contains("Special session"), "empty query lists conversations: {out}");
    assert!(out.contains("11112222"), "empty query prints short id: {out}");
    let empty_json = run_in(&home, &data, &["session", "search", "", "--json"]);
    let ebody: serde_json::Value = serde_json::from_str(&stdout(&empty_json)).unwrap();
    assert_eq!(ebody["ok"], true);
    assert_eq!(ebody["total_hits"], 0);
    assert_eq!(ebody["sessions"].as_array().unwrap().len(), 1);

    // Invalid time bounds fail loudly with a readable message.
    let bad = run_in(&home, &data, &["session", "search", "alpha*beta", "--since", "not-a-date"]);
    assert_ne!(bad.status.code(), Some(0), "bad --since must fail");
    let msg = format!("{}{}", stdout(&bad), stderr(&bad));
    assert!(msg.to_lowercase().contains("iso-8601"), "message should explain the date format: {msg}");
    let backwards = run_in(
        &home,
        &data,
        &["session", "search", "alpha*beta", "--since", "2026-02-01", "--until", "2026-01-01"],
    );
    assert_ne!(backwards.status.code(), Some(0));
    let msg = format!("{}{}", stdout(&backwards), stderr(&backwards));
    assert!(msg.contains("after"), "message should explain the reversed range: {msg}");
}

#[test]
fn cli_search_archive_filter_short_id_show_at_and_pagination() {
    let base = unique_dir("archive");
    let (home, data) = with_db(&base, |db| {
        db.create_session("aaaa1111-0000-4000-8000-000000000001", "Active cli", "2026-01-05T00:00:00Z")
            .unwrap();
        db.add_message(
            "aaaa1111-0000-4000-8000-000000000001",
            "user",
            "archivemark active one",
            None,
            "2026-01-05T00:01:00Z",
        )
        .unwrap();
        db.add_message(
            "aaaa1111-0000-4000-8000-000000000001",
            "assistant",
            "archivemark active two",
            None,
            "2026-01-05T00:02:00Z",
        )
        .unwrap();
        db.add_message(
            "aaaa1111-0000-4000-8000-000000000001",
            "user",
            "archivemark active three",
            None,
            "2026-01-05T00:03:00Z",
        )
        .unwrap();
        db.create_session("bbbb2222-0000-4000-8000-000000000002", "Archived cli", "2026-01-06T00:00:00Z")
            .unwrap();
        db.set_session_archived("bbbb2222-0000-4000-8000-000000000002", true).unwrap();
        db.add_message(
            "bbbb2222-0000-4000-8000-000000000002",
            "user",
            "archivemark archived target line",
            None,
            "2026-01-06T00:01:00Z",
        )
        .unwrap();
    });

    let default = run_in(&home, &data, &["session", "search", "archivemark", "--json"]);
    assert_eq!(default.status.code(), Some(0), "stderr: {}", stderr(&default));
    let dbody: serde_json::Value = serde_json::from_str(&stdout(&default)).unwrap();
    assert_eq!(dbody["total_hits"], 3);
    assert!(dbody["content_groups"]
        .as_array()
        .unwrap()
        .iter()
        .all(|g| g["session"]["id"] != "bbbb2222-0000-4000-8000-000000000002"));

    let archived = run_in(&home, &data, &["session", "search", "archivemark", "--archived", "--json"]);
    let abody: serde_json::Value = serde_json::from_str(&stdout(&archived)).unwrap();
    assert_eq!(abody["total_hits"], 4);
    assert!(abody["content_groups"]
        .as_array()
        .unwrap()
        .iter()
        .any(|g| g["session"]["id"] == "bbbb2222-0000-4000-8000-000000000002"));

    let only = run_in(&home, &data, &["session", "search", "archivemark", "--only-archived", "--json"]);
    assert_eq!(only.status.code(), Some(0), "stderr: {}", stderr(&only));
    let obody: serde_json::Value = serde_json::from_str(&stdout(&only)).unwrap();
    assert_eq!(obody["total_hits"], 1);
    assert_eq!(obody["content_groups"][0]["session"]["id"], "bbbb2222-0000-4000-8000-000000000002");
    let archived_msg_id = obody["content_groups"][0]["hits"][0]["message_id"].as_i64().unwrap();

    // Human output prints the short id and marks the archived row.
    let human = run_in(&home, &data, &["session", "search", "archivemark", "--only-archived"]);
    let out = stdout(&human);
    assert!(out.contains("bbbb2222"), "short id printed: {out}");
    assert!(out.contains("[archived]"), "archived marker printed: {out}");
    assert!(out.contains(&format!("#{archived_msg_id}")), "message id printed: {out}");

    // The printed short id resolves even for an archived conversation, and
    // --at opens the window around the hit message.
    let show_at = run_in(
        &home,
        &data,
        &["session", "show", "bbbb2222", "--at", &archived_msg_id.to_string()],
    );
    assert_eq!(show_at.status.code(), Some(0), "stderr: {}", stderr(&show_at));
    let shown = stdout(&show_at);
    assert!(shown.contains(&format!("#{archived_msg_id}")), "target message id shown: {shown}");
    assert!(shown.contains("<-"), "target message marked: {shown}");
    assert!(shown.contains("archivemark archived target line"), "target content shown: {shown}");
    let show_json = run_in(&home, &data, &["session", "show", "bbbb2222", "--json"]);
    assert_eq!(show_json.status.code(), Some(0), "stderr: {}", stderr(&show_json));
    let rows: serde_json::Value = serde_json::from_str(&stdout(&show_json)).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["id"], archived_msg_id);

    let missing_at = run_in(&home, &data, &["session", "show", "bbbb2222", "--at", "999999"]);
    assert_ne!(missing_at.status.code(), Some(0));
    let msg = format!("{}{}", stdout(&missing_at), stderr(&missing_at));
    assert!(msg.contains("999999"), "error names the missing message: {msg}");

    // Pagination and time range share the same conventions as the HTTP API.
    let page = run_in(
        &home,
        &data,
        &["session", "search", "archivemark", "--limit", "1", "--offset", "1", "--json"],
    );
    assert_eq!(page.status.code(), Some(0), "stderr: {}", stderr(&page));
    let pbody: serde_json::Value = serde_json::from_str(&stdout(&page)).unwrap();
    assert_eq!(pbody["total_hits"], 3);
    assert_eq!(pbody["limit"], 1);
    assert_eq!(pbody["offset"], 1);
    assert_eq!(pbody["has_more"], true);
    let hits: usize = pbody["content_groups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["hits"].as_array().unwrap().len())
        .sum();
    assert_eq!(hits, 1);
    let human_page = run_in(
        &home,
        &data,
        &["session", "search", "archivemark", "--limit", "1", "--offset", "0"],
    );
    assert!(stdout(&human_page).contains("--offset 1"), "human output hints next page");

    let ranged = run_in(
        &home,
        &data,
        &[
            "session",
            "search",
            "archivemark",
            "--archived",
            "--since",
            "2026-01-06",
            "--until",
            "2026-01-06",
            "--json",
        ],
    );
    let rbody: serde_json::Value = serde_json::from_str(&stdout(&ranged)).unwrap();
    assert_eq!(rbody["total_hits"], 1);
    assert_eq!(rbody["content_groups"][0]["session"]["id"], "bbbb2222-0000-4000-8000-000000000002");
}
