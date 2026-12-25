//! v3.0.3 R27 — a record that names no conversation belongs to NO list.
//!
//! subagents.jsonl gained a `session` field in 3.0. Before that every finished
//! sub-agent was in the file but belonged to no conversation. R26 returned
//! those records in EVERY conversation's list (flagged `session_unknown`), so
//! an earlier chat's finished work — "Done · two", "Done · one" — showed up in
//! a brand-new conversation.
//!
//! R27: the per-conversation list contains ONLY records that name that
//! conversation. Records that name none are counted separately, listed only on
//! demand, and removed only when the user clears them.

use std::path::PathBuf;
use std::sync::Mutex;

/// CLOSE_CODE_DATA_DIR decides where subagents.jsonl lives, so the tests here
/// must not run at the same time.
static ENV: Mutex<()> = Mutex::new(());

fn data_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "close-subagent-history-{}-{}",
        tag,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("data root");
    std::env::set_var(close_core::paths::ENV_DATA_DIR, &root);
    root
}

fn record(task: &str, session: Option<&str>) -> String {
    let mut v = serde_json::json!({
        "task_id": task,
        "task": "inspect the repo",
        "status": "done",
        "step": 2,
        "tool_calls": 3,
        "finished_at_ms": 1_700_000_000_000u64,
        "report_path": String::new(),
        "log": [],
    });
    if let Some(s) = session {
        v["session"] = serde_json::json!(s);
    }
    serde_json::to_string(&v).unwrap()
}

/// Criterion: two conversations, one record that names neither — both lists
/// stay empty, and the record is counted apart instead of being shown.
#[test]
fn a_record_without_a_session_is_in_no_conversation_list() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let root = data_root("scope");
    let body = format!(
        "{}\n{}\n{}\n",
        record("old-1", None),
        record("old-2", None),
        record("mine", Some("s1"))
    );
    std::fs::write(root.join("subagents.jsonl"), body).expect("write history");

    let mine = close_core::tools::spawn_agent::finished_history_for("s1");
    assert_eq!(mine.len(), 1, "only s1's own record: {mine:?}");
    assert_eq!(mine[0]["task_id"], "mine");
    assert!(
        mine[0].get("session_unknown").is_none(),
        "a record that belongs to nobody is never claimed as this chat's: {mine:?}"
    );

    let other = close_core::tools::spawn_agent::finished_history_for("s2");
    assert!(
        other.is_empty(),
        "a new conversation must not inherit the finished work of an older one: {other:?}"
    );

    assert_eq!(close_core::tools::spawn_agent::unknown_session_count(), 2);
    let unknown = close_core::tools::spawn_agent::unknown_session_records();
    assert_eq!(unknown.len(), 2, "{unknown:?}");
    assert!(
        unknown.iter().all(|r| r["task_id"] != serde_json::json!("mine")),
        "the record that names s1 is not an unknown-session record: {unknown:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// Clearing the unknown-session records keeps every record that names a
/// conversation, in its original order, and is idempotent. Nothing is
/// migrated: the file changes only when the user asks.
#[test]
fn clearing_unknown_records_keeps_every_record_that_names_a_conversation() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let root = data_root("clear");
    let body = format!(
        "{}\n{}\n{}\n",
        record("old-1", None),
        record("mine", Some("s1")),
        record("old-2", None)
    );
    let path = root.join("subagents.jsonl");
    std::fs::write(&path, body).expect("write history");

    let removed = close_core::tools::spawn_agent::clear_unknown_session_records()
        .expect("clear the unknown-session records");
    assert_eq!(removed, 2, "both no-session records went");
    assert_eq!(close_core::tools::spawn_agent::unknown_session_count(), 0);

    let kept = std::fs::read_to_string(&path).expect("history still exists");
    let ids: Vec<String> = kept
        .lines()
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).expect("valid line");
            v["task_id"].as_str().unwrap_or("").to_string()
        })
        .collect();
    assert_eq!(ids, vec!["mine"], "everything that names a chat is kept: {kept}");
    assert_eq!(
        close_core::tools::spawn_agent::finished_history_for("s1").len(),
        1,
        "s1 still has its finished sub-agent"
    );

    let again = close_core::tools::spawn_agent::clear_unknown_session_records()
        .expect("second clear");
    assert_eq!(again, 0, "clearing twice removes nothing more");

    let _ = std::fs::remove_dir_all(&root);
}