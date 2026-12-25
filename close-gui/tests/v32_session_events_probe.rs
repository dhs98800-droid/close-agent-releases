//! v3.2 old-tree red probe.
//!
//! Uses ONLY APIs that exist in the 3.1.1 baseline (Db::open_at,
//! create_session, add_message) plus raw SQL through rusqlite, so this file
//! compiles unchanged on the unfixed tree and fails there on behaviour:
//! the baseline has no append-only session_events log, no projection link
//! columns and no append-only trigger.

use close_gui::db::Db;
use rusqlite::Connection;

#[test]
fn session_events_log_exists_links_projection_and_is_append_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("probe.db");
    let db = Db::open_at(&path).unwrap();
    let ts = "2026-01-01T00:00:00Z";
    db.create_session("s", "Probe", ts).unwrap();
    db.add_message("s", "user", "hello probe", None, ts).unwrap();
    db.add_message("s", "assistant", "hi", None, ts).unwrap();

    let conn = Connection::open(&path).unwrap();
    let table: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='session_events'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(table, 1, "v3.2 append-only session_events log is missing");

    let user_events: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM session_events WHERE session_id='s' AND type='user/message'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(user_events, 1, "user message must be a logged event");

    let linked: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM messages WHERE session_id='s' AND event_seq IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(linked, 2, "projected messages must link back to event seq");

    let upd = conn.execute("UPDATE session_events SET data='{}' WHERE session_id='s'", []);
    assert!(upd.is_err(), "session_events UPDATE must be refused by trigger");
    let del = conn.execute("DELETE FROM session_events WHERE session_id='s'", []);
    assert!(del.is_err(), "session_events DELETE must be refused by trigger");
}
