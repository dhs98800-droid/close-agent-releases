//! v4.0.0 (P2-2) — list_messages projection cache: unchanged sessions are
//! served by the cached signature (read-only SELECTs, no write lock), and any
//! event/message change invalidates the cache and re-projects correctly.

use std::time::{Duration, Instant};

use close_gui::db::Db;

fn seeded(tag: &str) -> (tempfile::TempDir, Db, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("cache-{tag}.db"));
    let db = Db::open_at(&path).unwrap();
    db.create_session("s", "Projection cache", "2026-01-01T00:00:00Z").unwrap();
    for (i, text) in ["first", "second", "third"].iter().enumerate() {
        db.add_message("s", if i % 2 == 0 { "user" } else { "assistant" }, text, None, &format!("2026-01-01T00:00:0{i}Z"))
            .unwrap();
    }
    (dir, db, path)
}

#[test]
fn cached_projection_is_correct_and_does_not_take_a_write_lock() {
    let (_dir, db, path) = seeded("lock");
    let first = db.list_messages("s").unwrap();
    assert_eq!(first.len(), 3);
    assert_eq!(first[0].content, "first");
    // Warm path: a second identical read returns the same rows.
    let again = db.list_messages("s").unwrap();
    assert_eq!(again.len(), 3);

    // Hold a RESERVED/write lock on another connection. In WAL mode reads are
    // still allowed; a BEGIN IMMEDIATE projection write inside list_messages
    // would block for the whole busy timeout and fail. The cached read returns
    // immediately with the correct rows.
    let writer = rusqlite::Connection::open(&path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE;").unwrap();
    let started = Instant::now();
    let cached = db.list_messages("s").expect("cached list_messages must succeed during a write lock");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cached list_messages took {:?} (it must not open a write transaction)",
        started.elapsed()
    );
    assert_eq!(cached.len(), 3);
    assert_eq!(cached[2].content, "third");
    writer.execute_batch("ROLLBACK;").unwrap();
}

#[test]
fn projection_cache_invalidates_on_new_events_and_fold() {
    let (_dir, db, path) = seeded("invalidate");
    assert_eq!(db.list_messages("s").unwrap().len(), 3);
    // Directly append a user/message event (bypassing Db::add_message) — the
    // signature changes and list_messages must re-project it.
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        let seq: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(seq), -1) + 1 FROM session_events WHERE session_id='s'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO session_events (session_id, seq, type, ts, data, surface_op) \
             VALUES ('s', ?1, 'user/message', '2026-01-01T00:00:09Z', ?2, 'append')",
            rusqlite::params![seq, serde_json::json!({"message":{"content":"late event"}}).to_string()],
        )
        .unwrap();
    }
    let rows = db.list_messages("s").unwrap();
    assert_eq!(rows.len(), 4, "late event must be projected: {rows:?}");
    assert!(rows.iter().any(|r| r.content == "late event"));

    // Compaction replacement folds old non-system rows out and invalidates.
    db.add_compaction_replacement(
        "s",
        "Compacted checkpoint: kept summary",
        "2026-01-01T00:00:10Z",
    )
    .unwrap();
    let folded = db.list_messages("s").unwrap();
    assert_eq!(folded.len(), 1, "folded projection must keep only the summary: {folded:?}");
    assert_eq!(folded[0].role, "system");
    assert!(folded[0].content.contains("kept summary"));
}
