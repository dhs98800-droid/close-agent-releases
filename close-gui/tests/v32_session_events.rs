//! v3.2 session event log integration tests.
//!
//! Covers the five required pillars:
//! 1. append-only session_events log + projection (deriveMessages equivalent)
//! 2. lossless legacy messages migration + format version chain v0 -> v4
//! 3. write-ahead checkpoints before tool side effects / model requests
//! 4. crash recovery with unknown tool outcome semantics (never replayed)
//! 5. fork / replay / truncate / compaction / telemetry derived from the log

use std::path::{Path, PathBuf};

use close_gui::db::Db;
use close_gui::dto::AttachmentRef;
use close_gui::session_log::{
    self, SessionEvent, TOOL_NOT_STARTED, TOOL_OUTCOME_UNKNOWN,
};
use rusqlite::Connection;

fn open_temp() -> (tempfile::TempDir, PathBuf, Db) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("close.db");
    let db = Db::open_at(&path).unwrap();
    (dir, path, db)
}

fn raw(path: &Path) -> Connection {
    Connection::open(path).unwrap()
}

fn event_types(db: &Db, sid: &str) -> Vec<String> {
    db.session_events(sid, None, None, None)
        .unwrap()
        .into_iter()
        .map(|e| e.event_type)
        .collect()
}

fn build_legacy_v0_db(path: &Path) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE sessions (
            id TEXT PRIMARY KEY,
            title TEXT NOT NULL DEFAULT 'New chat',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );
        CREATE TABLE messages (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id TEXT NOT NULL,
            role TEXT NOT NULL,
            content TEXT NOT NULL,
            tool_calls TEXT,
            created_at TEXT NOT NULL,
            seq INTEGER NOT NULL DEFAULT 0,
            attachments TEXT,
            reasoning TEXT
        );
        CREATE INDEX idx_messages_session ON messages(session_id, id);
        CREATE VIRTUAL TABLE message_fts USING fts5(
            content, session_id UNINDEXED, role UNINDEXED, ts UNINDEXED, tokenize='trigram'
        );
        CREATE TABLE plans (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id TEXT NOT NULL,
            content TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'active',
            created_at TEXT NOT NULL
        );
        INSERT INTO sessions (id, title, created_at, updated_at)
            VALUES ('legacy', 'Legacy chat', '2026-01-01T00:00:00Z', '2026-01-02T00:00:00Z');
        INSERT INTO messages (id, session_id, role, content, tool_calls, created_at, seq, attachments, reasoning)
            VALUES (1, 'legacy', 'user', 'original question zebra77', NULL, '2026-01-01T00:00:01Z', 1, NULL, NULL);
        INSERT INTO messages (id, session_id, role, content, tool_calls, created_at, seq, attachments, reasoning)
            VALUES (2, 'legacy', 'assistant', 'let me check', NULL, '2026-01-01T00:00:02Z', 2, NULL, 'hidden chain of thought');
        INSERT INTO messages (id, session_id, role, content, tool_calls, created_at, seq, attachments, reasoning)
            VALUES (3, 'legacy', 'tool', 'run_shell ok',
                '[{"name":"run_shell","status":"ok","output_truncated":"args={} | 5ms","call_id":"c1","args":"{}","result":"done","error":null}]',
                '2026-01-01T00:00:03Z', 3, NULL, NULL);
        INSERT INTO messages (id, session_id, role, content, tool_calls, created_at, seq, attachments, reasoning)
            VALUES (4, 'legacy', 'assistant', 'final answer', NULL, '2026-01-01T00:00:04Z', 4, NULL, NULL);
        "#,
    )
    .unwrap();
}

#[test]
fn append_only_triggers_refuse_update_and_delete() {
    let (_dir, path, db) = open_temp();
    db.create_session("s", "T", "2026-01-01T00:00:00Z").unwrap();
    db.add_message("s", "user", "hello", None, "2026-01-01T00:00:01Z").unwrap();
    let conn = raw(&path);
    let upd = conn.execute("UPDATE session_events SET data = '{}' WHERE session_id = 's'", []);
    assert!(upd.is_err(), "session_events UPDATE must be refused");
    assert!(upd.unwrap_err().to_string().contains("append-only"));

    let del = conn.execute("DELETE FROM session_events WHERE session_id = 's'", []);
    assert!(del.is_err(), "session_events DELETE must be refused");
    assert!(del.unwrap_err().to_string().contains("append-only"));

    let events = db.session_events("s", None, None, None).unwrap();
    assert!(events.len() >= 2, "events survived refused mutations");
    assert_eq!(events[0].event_type, "session/created");

    // Deleting the whole session is the explicit gate and must succeed.
    db.delete_session("s").unwrap();
    let left: i64 = conn
        .query_row("SELECT COUNT(*) FROM session_events WHERE session_id = 's'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0, "session deletion purges its log through the gate");
}

#[test]
fn projection_is_derived_from_events_and_replay_repairs_drift() {
    let (_dir, path, db) = open_temp();
    let ts = "2026-01-01T00:00:00Z";
    db.create_session("s", "T", ts).unwrap();
    db.add_message("s", "user", "hello", None, ts).unwrap();
    let att = vec![AttachmentRef {
        path: "/tmp/a.txt".into(),
        name: "a.txt".into(),
        mime: "text/plain".into(),
        size: 3,
        text: Some("abc".into()),
        kind: Some("text".into()),
    }];
    db.add_message_full("s", "user", "with file", None, &att, ts).unwrap();
    let asst = db.add_message("s", "assistant", "answer", None, ts).unwrap();
    db.set_message_reasoning(asst, "thought").unwrap();
    let meta = serde_json::json!([{
        "name": "run_shell",
        "status": "running",
        "output_truncated": "args={} | 0ms",
        "call_id": "c1",
        "args": "{}",
    }]);
    let row = db.add_message("s", "tool", "run_shell running", Some(&meta), ts).unwrap();
    let done = serde_json::json!([{
        "name": "run_shell",
        "status": "ok",
        "output_truncated": "args={} | 7ms",
        "call_id": "c1",
        "args": "{}",
        "result": "done",
        "error": null,
    }]);
    db.update_tool_message(row, "run_shell ok", Some(&done)).unwrap();

    let events = db.session_events("s", None, None, None).unwrap();
    let derived = session_log::derive_messages(&events);
    let rows = db.list_messages("s").unwrap();
    assert_eq!(derived.len(), rows.len(), "messages table == derive_messages");
    for (d, r) in derived.iter().zip(rows.iter()) {
        assert_eq!(d.role, r.role);
        assert_eq!(d.content, r.content);
        assert_eq!(d.ts, r.created_at);
        assert_eq!(d.attachments.len(), r.attachments.len());
        assert_eq!(d.reasoning, r.reasoning);
        assert_eq!(
            d.tool_calls.as_ref().map(|v| v.to_string()),
            r.tool_calls.as_ref().map(|v| v.to_string())
        );
    }
    assert_eq!(rows[1].attachments[0].name, "a.txt");
    assert_eq!(rows[2].reasoning.as_deref(), Some("thought"));
    assert_eq!(rows[3].content, "run_shell ok");
    assert_eq!(rows.len(), 4, "tool call + result project to ONE row");

    // Corrupt the materialized projection (delete rows): replay must rebuild
    // them from the event log.
    {
        let conn = raw(&path);
        conn.execute("DELETE FROM messages WHERE session_id = 's'", []).unwrap();
    }
    let report = db.replay_session("s").unwrap();
    assert!(report.repaired, "missing projection rows count as repaired");
    assert_eq!(report.event_count, events.len());
    assert_eq!(report.message_count, 4);
    let rebuilt = db.list_messages("s").unwrap();
    assert_eq!(rebuilt.len(), 4);
    assert_eq!(rebuilt[3].content, "run_shell ok");
    assert_eq!(rebuilt[0].content, "hello");
}

#[test]
fn legacy_v0_database_migrates_losslessly_to_v4() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    build_legacy_v0_db(&path);

    let db = Db::open_at(&path).unwrap();
    let header = db.session_header("legacy").unwrap().expect("header created");
    assert_eq!(header.format_version, session_log::SESSION_FORMAT_VERSION);
    assert_eq!(header.origin, "migrated-v0");

    let events = db.session_events("legacy", None, None, None).unwrap();
    assert!(events.len() > 4, "migration expanded legacy rows into framed events");
    for (i, ev) in events.iter().enumerate() {
        assert_eq!(ev.seq, i as i64, "seq must stay contiguous");
    }
    let types: Vec<&str> = events.iter().map(|e| e.event_type.as_str()).collect();
    for required in [
        "session/created",
        "turn/start",
        "step/start",
        "user/message",
        "assistant/message",
        "tool/call",
        "tool/result",
        "checkpoint",
        "step/end",
        "turn/end",
    ] {
        assert!(types.contains(&required), "missing {required} in {types:?}");
    }
    assert_eq!(
        events.iter().filter(|e| e.event_type == "tool/call").count(),
        1,
        "one legacy tool row becomes one tool/call"
    );

    // Projected transcript equals the legacy rows field by field, ids kept.
    let rows = db.list_messages("legacy").unwrap();
    assert_eq!(rows.len(), 4);
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    assert_eq!(ids, vec![1, 2, 3, 4], "legacy row ids preserved");
    assert_eq!(rows[0].content, "original question zebra77");
    assert_eq!(rows[1].reasoning.as_deref(), Some("hidden chain of thought"));
    assert_eq!(rows[2].content, "run_shell ok");
    assert_eq!(
        rows[2].tool_calls.as_ref().unwrap()[0]["result"],
        "done"
    );
    assert_eq!(rows[3].content, "final answer");

    // Old readers (raw SQL on messages) still see the same rows / content.
    {
        let conn = raw(&path);
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM messages WHERE session_id = 'legacy'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 4);
        let text: String = conn
            .query_row("SELECT content FROM messages WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(text, "original question zebra77");
    }

    // FTS still finds the migrated conversation.
    let hits = db.recall("legacy", "legacy question zebra77", 5).unwrap();
    assert!(!hits.is_empty(), "legacy content remains searchable");

    // Reopening is idempotent: no duplicated events, no format downgrade.
    let before = events.len();
    drop(db);
    let db2 = Db::open_at(&path).unwrap();
    assert_eq!(db2.session_events("legacy", None, None, None).unwrap().len(), before);
    assert_eq!(db2.list_messages("legacy").unwrap().len(), 4);
    assert_eq!(db2.session_format_version("legacy").unwrap(), 4);
}

#[test]
fn legacy_running_and_awaiting_rows_recover_with_unknown_or_invalidated() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy_tools.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT 'T',
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
            CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT NOT NULL,
                role TEXT NOT NULL, content TEXT NOT NULL, tool_calls TEXT, created_at TEXT NOT NULL,
                seq INTEGER NOT NULL DEFAULT 0, attachments TEXT, reasoning TEXT);
            INSERT INTO sessions (id,title,created_at,updated_at) VALUES ('s','S','t0','t0');
            INSERT INTO messages (id,session_id,role,content,tool_calls,created_at,seq) VALUES
              (1,'s','user','deploy it',NULL,'t1',1),
              (2,'s','tool','run_shell running','[{"name":"run_shell","status":"running","output_truncated":"args={} | 0ms","call_id":"c-run","args":"{}"}]','t2',2),
              (3,'s','tool','delete_file awaiting_approval','[{"name":"delete_file","status":"awaiting_approval","output_truncated":"args={} | waiting for approval","call_id":"c-wait","args":"{}","approval":{"approval_id":"ap1","preview":{},"risk_class":"high","expires_at":0,"expires_at_iso":""}}]','t3',3);
            "#,
        )
        .unwrap();
    }
    let db = Db::open_at(&path).unwrap();
    let rows = db.list_messages("s").unwrap();
    assert_eq!(rows.len(), 3);
    // The recorded-but-unfinished call has an unknown outcome (never replayed).
    let run = &rows[1];
    assert_eq!(run.tool_calls.as_ref().unwrap()[0]["status"], "unknown");
    assert_eq!(
        run.tool_calls.as_ref().unwrap()[0]["outcome"],
        "unknown"
    );
    assert_eq!(
        run.tool_calls.as_ref().unwrap()[0]["error_code"],
        TOOL_OUTCOME_UNKNOWN
    );
    assert!(run.content.ends_with("unknown"), "content: {}", run.content);

    // The waiting approval was never dispatched: invalidated, not unknown.
    let wait = &rows[2];
    assert_eq!(wait.tool_calls.as_ref().unwrap()[0]["status"], "invalidated");
    assert_eq!(
        wait.tool_calls.as_ref().unwrap()[0]["error_code"],
        TOOL_NOT_STARTED
    );
    assert_eq!(wait.content, "delete_file invalidated");

    let events = db.session_events("s", None, None, None).unwrap();
    assert_eq!(
        events.iter().filter(|e| e.event_type == "tool/call").count(),
        2,
        "recovery must not add or replay a tool/call"
    );
    assert!(events.iter().any(|e| e.event_type == "approval/decision"
        && e.data["decision"] == "invalidated"));
    assert!(events.iter().any(|e| e.event_type == "turn/end"
        && e.data["reason"]["kind"] == "interrupted"));
}

#[test]
fn future_format_version_is_refused() {
    let (_dir, path, db) = open_temp();
    db.create_session("s", "T", "2026-01-01T00:00:00Z").unwrap();
    {
        let conn = raw(&path);
        conn.execute("UPDATE session_headers SET format_version = 99 WHERE session_id = 's'", [])
            .unwrap();
    }
    drop(db);
    let err = match Db::open_at(&path) {
        Ok(_) => panic!("a newer format must be refused"),
        Err(e) => e,
    };
    let msg = err.to_string();
    assert!(msg.contains("SESSION_FORMAT"), "{msg}");
    assert!(msg.contains("newer format"), "{msg}");
}

#[test]
fn format_chain_plan_refuses_newer_and_accepts_current() {
    let chain = session_log::default_chain();
    assert_eq!(chain.current_version(), 4);
    assert_eq!(chain.plan_len(0).unwrap(), 4);
    assert_eq!(chain.plan_len(3).unwrap(), 1);
    assert_eq!(chain.plan_len(4).unwrap(), 0);
    let err = chain.plan_len(5).unwrap_err().to_string();
    assert!(err.contains("newer format"), "{err}");
}

#[test]
fn checkpoints_are_recorded_before_model_request_and_tool_dispatch() {
    let (_dir, _path, db) = open_temp();
    let ts = "2026-01-01T00:00:00Z";
    db.create_session("s", "T", ts).unwrap();
    assert_eq!(db.begin_turn("s", ts).unwrap(), 1);
    db.add_message("s", "user", "hi", None, ts).unwrap();

    let header = serde_json::json!({"provider":"p","model":"m","wire_api":"openai","context_window":32000});
    db.checkpoint_before_request("s", 1, Some(header.clone()), ts).unwrap();
    // Same header on the next request of the same step: no duplicate header.
    db.checkpoint_before_request("s", 1, Some(header.clone()), ts).unwrap();
    // Step 2 with a changed model: new request/header with reason=change.
    let header2 = serde_json::json!({"provider":"p","model":"m2","wire_api":"openai","context_window":32000});
    db.checkpoint_before_request("s", 2, Some(header2), ts).unwrap();
    assert_eq!(db.begin_turn("s", ts).unwrap(), 1, "open turn is reused");

    let meta = serde_json::json!([{"name":"run_shell","status":"running","call_id":"c1","args":"{}"}]);
    db.add_message("s", "tool", "run_shell running", Some(&meta), ts).unwrap();
    db.checkpoint_before_tool("s", "c1", "run_shell", "{}", ts).unwrap();

    let events = db.session_events("s", None, None, None).unwrap();
    let idx = |pred: &dyn Fn(&SessionEvent) -> bool| events.iter().position(pred).expect("event present");
    let step1 = idx(&|e| e.event_type == "step/start" && e.data["step"] == 1);
    let header_initial = idx(&|e| e.event_type == "request/header" && e.data["reason"] == "initial");
    let first_cp = idx(&|e| e.event_type == "checkpoint" && e.data["kind"] == "model_request");
    assert!(step1 < header_initial && header_initial < first_cp, "order: step/start < request/header < checkpoint");
    let headers: Vec<&SessionEvent> = events.iter().filter(|e| e.event_type == "request/header").collect();
    assert_eq!(headers.len(), 2, "initial + change only");
    assert_eq!(headers[1].data["reason"], "change");
    let step2 = idx(&|e| e.event_type == "step/start" && e.data["step"] == 2);
    let step1_end = idx(&|e| e.event_type == "step/end" && e.data["step"] == 1);
    assert!(step1_end < step2, "previous step closed before the next opens");

    let tool_call = idx(&|e| e.event_type == "tool/call" && e.data["callId"] == "c1");
    let tool_cp = idx(&|e| e.event_type == "checkpoint" && e.data["kind"] == "tool_dispatch");
    assert!(tool_call < tool_cp, "tool/call is recorded before its durable checkpoint");
    assert_eq!(events[tool_cp].data["call_id"], "c1");

    let telemetry = db.session_telemetry("s").unwrap();
    assert_eq!(telemetry.checkpoints, 4, "3 request checkpoints + 1 tool checkpoint");
    assert_eq!(telemetry.checkpoints_by_kind.get("model_request"), Some(&3));
    assert_eq!(telemetry.checkpoints_by_kind.get("tool_dispatch"), Some(&1));
    assert_eq!(telemetry.llm_requests, 3);
}

#[test]
fn checkpoint_failure_is_propagated_fail_closed() {
    let (_dir, path, db) = open_temp();
    let ts = "2026-01-01T00:00:00Z";
    db.create_session("s", "T", ts).unwrap();
    db.begin_turn("s", ts).unwrap();
    let meta = serde_json::json!([{"name":"deploy","status":"running","call_id":"c1","args":"{}"}]);
    db.add_message("s", "tool", "deploy running", Some(&meta), ts).unwrap();
    {
        let conn = raw(&path);
        conn.execute_batch(
            "CREATE TRIGGER refuse_tool_checkpoint BEFORE INSERT ON session_events \
             WHEN NEW.type = 'checkpoint' BEGIN SELECT RAISE(ABORT, 'disk full'); END;",
        )
        .unwrap();
    }
    let err = db
        .checkpoint_before_tool("s", "c1", "deploy", "{}", ts)
        .expect_err("a failed checkpoint write must surface as Err so the tool body is skipped");
    assert!(err.to_string().contains("disk full"), "{err}");
    let events = db.session_events("s", None, None, None).unwrap();
    assert!(
        !events.iter().any(|e| e.event_type == "checkpoint"),
        "no partial checkpoint event may land"
    );
    // Remove the fault: the same checkpoint succeeds afterwards.
    {
        let conn = raw(&path);
        conn.execute_batch("DROP TRIGGER refuse_tool_checkpoint;").unwrap();
    }
    db.checkpoint_before_tool("s", "c1", "deploy", "{}", ts).unwrap();
    let events = db.session_events("s", None, None, None).unwrap();
    assert!(events.iter().any(|e| e.event_type == "checkpoint"));
}

#[test]
fn crash_recovery_marks_unknown_outcome_and_never_replays() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("crash.db");
    let ts = "2026-01-01T00:00:00Z";
    {
        let db = Db::open_at(&path).unwrap();
        db.create_session("s", "Deploy", ts).unwrap();
        db.begin_turn("s", ts).unwrap();
        db.add_message("s", "user", "deploy production", None, ts).unwrap();
        db.checkpoint_before_request(
            "s",
            1,
            Some(serde_json::json!({"provider":"p","model":"m"})),
            ts,
        )
        .unwrap();
        let meta = serde_json::json!([{
            "name": "run_shell",
            "status": "running",
            "output_truncated": "args=deploy.sh | 0ms",
            "call_id": "c-deploy",
            "args": "{\"cmd\":\"deploy.sh\"}",
        }]);
        db.add_message("s", "tool", "run_shell running", Some(&meta), ts).unwrap();
        db.checkpoint_before_tool("s", "c-deploy", "run_shell", "{\"cmd\":\"deploy.sh\"}", ts)
            .unwrap();
        // Simulated hard crash: Db dropped without finalize_running_tools /
        // end_turn / tool result.
    }

    let db = Db::open_at(&path).unwrap();
    let events = db.session_events("s", None, None, None).unwrap();
    let synthetic: Vec<&SessionEvent> = events
        .iter()
        .filter(|e| e.event_type == "tool/result" && e.data["callId"] == "c-deploy")
        .collect();
    assert_eq!(synthetic.len(), 1, "recovery appends exactly one unknown result");
    let ev = synthetic[0];
    assert_eq!(ev.data["status"], "unknown");
    assert_eq!(ev.data["outcome"], "unknown");
    assert_eq!(ev.data["error_code"], TOOL_OUTCOME_UNKNOWN);
    assert_eq!(ev.data["result"], session_log::CLOSER_TEXT_INTERRUPTED_STARTED);
    assert!(ev.data["synthetic"].as_bool().unwrap_or(false));
    assert!(events.iter().any(|e| e.event_type == "step/end"));
    assert!(events.iter().any(|e| e.event_type == "turn/end"
        && e.data["reason"]["kind"] == "interrupted"));

    // No replay: the tool/call count stays 1, and no new tool/call was added.
    assert_eq!(
        events.iter().filter(|e| e.event_type == "tool/call").count(),
        1,
        "crash recovery must never re-dispatch the unknown call"
    );

    // The projected transcript no longer shows a spinning running card.
    let rows = db.list_messages("s").unwrap();
    let tool = rows.iter().find(|r| r.role == "tool").expect("tool row");
    let meta = &tool.tool_calls.as_ref().unwrap()[0];
    assert_eq!(meta["status"], "unknown");
    assert_eq!(meta["outcome"], "unknown");
    assert_eq!(meta["error_code"], TOOL_OUTCOME_UNKNOWN);
    assert!(tool.content.ends_with("unknown"));
    assert!(rows.iter().any(|r| r.role == "user" && r.content == "deploy production"));

    let t = db.session_telemetry("s").unwrap();
    assert_eq!(t.tool_unknown_outcomes, 1);
    assert_eq!(t.turns_interrupted, 1);
    assert_eq!(t.tool_calls, 1);

    // Idempotent: a second open appends nothing more.
    let count_before = events.len();
    drop(db);
    let db2 = Db::open_at(&path).unwrap();
    assert_eq!(
        db2.session_events("s", None, None, None).unwrap().len(),
        count_before,
        "recovery is idempotent"
    );
}

#[cfg(unix)]

#[test]
fn recovery_does_not_touch_a_turn_owned_by_a_live_sibling_process() {
    let (_dir, path, db) = open_temp();
    let ts = "2026-01-01T00:00:00Z";
    db.create_session("s", "T", ts).unwrap();
    {
        // Mark the open turn as owned by pid 1 (alive) of another process.
        let conn = raw(&path);
        conn.execute(
            "INSERT INTO session_events (session_id, seq, type, ts, data) VALUES ('s', 1, 'turn/start', ?1, ?2)",
            rusqlite::params![
                ts,
                serde_json::json!({"turn":1,"owner_pid":1_i64,"owner_instance":"other-process"}).to_string()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_events (session_id, seq, type, ts, data) VALUES ('s', 2, 'step/start', ?1, ?2)",
            rusqlite::params![ts, serde_json::json!({"turn":1,"step":1}).to_string()],
        )
        .unwrap();
    }
    drop(db);
    let db = Db::open_at(&path).unwrap();
    let events = db.session_events("s", None, None, None).unwrap();
    assert!(
        !events.iter().any(|e| e.event_type == "turn/end"),
        "an open turn owned by a live sibling process must not be closed"
    );
}

#[test]
fn awaiting_approval_is_invalidated_on_restart_and_by_explicit_sweep() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("approval.db");
    let ts = "2026-01-01T00:00:00Z";
    {
        let db = Db::open_at(&path).unwrap();
        db.create_session("s", "T", ts).unwrap();
        db.begin_turn("s", ts).unwrap();
        db.add_message("s", "user", "delete it", None, ts).unwrap();
        let meta = serde_json::json!([{
            "name": "delete_file",
            "status": "awaiting_approval",
            "output_truncated": "args={} | waiting for approval",
            "call_id": "c-wait",
            "args": "{\"path\":\"x\"}",
            "approval": {
                "approval_id": "ap-1",
                "preview": {"affected_count": 1, "bytes": 3, "targets": []},
                "risk_class": "high",
                "expires_at": 0,
                "expires_at_iso": ""
            }
        }]);
        db.add_message("s", "tool", "delete_file awaiting_approval", Some(&meta), ts).unwrap();
    }
    let db = Db::open_at(&path).unwrap();
    let events = db.session_events("s", None, None, None).unwrap();
    assert!(events.iter().any(|e| e.event_type == "approval/request"));
    assert!(events.iter().any(|e| e.event_type == "approval/decision"
        && e.data["decision"] == "invalidated"));
    let rows = db.list_messages("s").unwrap();
    let tool = rows.iter().find(|r| r.role == "tool").unwrap();
    let meta = &tool.tool_calls.as_ref().unwrap()[0];
    assert_eq!(meta["status"], "invalidated");
    assert_eq!(meta["error_code"], TOOL_NOT_STARTED);
    assert_eq!(meta["outcome"], "invalidated");
    assert!(meta["result"].as_str().unwrap().contains("invalidated"));
    assert_eq!(tool.content, "delete_file invalidated");
    assert_ne!(
        meta["outcome"], "unknown",
        "an approval that never dispatched is invalidated, not an unknown side effect"
    );
    assert_eq!(
        events.iter().filter(|e| e.event_type == "tool/call").count(),
        1
    );

    // Explicit sweep while a fresh waiting row exists in a live handle.
    let (_d2, _p2, db2) = open_temp();
    db2.create_session("s2", "T", ts).unwrap();
    let meta2 = serde_json::json!([{
        "name": "run_shell",
        "status": "awaiting_approval",
        "call_id": "c2",
        "args": "{}",
        "approval": {"approval_id": "ap2"}
    }]);
    db2.add_message("s2", "tool", "run_shell awaiting_approval", Some(&meta2), ts)
        .unwrap();
    assert_eq!(db2.invalidate_stale_approvals().unwrap(), 1);
    assert_eq!(db2.invalidate_stale_approvals().unwrap(), 0, "idempotent");
    let rows = db2.list_messages("s2").unwrap();
    let tool = rows.iter().find(|r| r.role == "tool").unwrap();
    assert_eq!(tool.tool_calls.as_ref().unwrap()[0]["status"], "invalidated");
    let ev2 = db2.session_events("s2", None, None, None).unwrap();
    assert!(ev2.iter().any(|e| e.event_type == "approval/decision"));
    assert!(ev2.iter().any(|e| e.event_type == "tool/result"));
}

#[test]
fn fork_is_derived_from_event_log_and_closes_a_mid_call_cut() {
    let (_dir, _path, db) = open_temp();
    let ts = "2026-01-01T00:00:00Z";
    db.create_session("src", "Source", ts).unwrap();
    db.begin_turn("src", ts).unwrap();
    let u1 = db.add_message("src", "user", "first question", None, ts).unwrap();
    db.add_message("src", "assistant", "first answer", None, ts).unwrap();
    db.end_turn("src", "completed", None, ts).unwrap();

    // Fork at the first user message: prefix ends before the assistant reply.
    let n = db.fork_session("src", Some(u1), "fork1", ts).unwrap();
    assert_eq!(n, 1, "child projects exactly the prefix messages");
    let child_rows = db.list_messages("fork1").unwrap();
    assert_eq!(child_rows.len(), 1);
    assert_eq!(child_rows[0].content, "first question");
    assert_eq!(child_rows[0].role, "user");
    let header = db.session_header("fork1").unwrap().unwrap();
    assert_eq!(header.parent_session, "src");
    assert_eq!(header.origin, "fork");
    assert!(header.inherited_count > 0);
    let child_events = db.session_events("fork1", None, None, None).unwrap();
    let source_events = db.session_events("src", None, None, None).unwrap();
    let seed = child_events
        .iter()
        .find(|e| e.event_type == "session/end-seed")
        .expect("inherited seed marker");
    assert_eq!(seed.data["inherited"], true);
    assert_eq!(seed.data["parent_session"], "src");
    let seed_seq = seed.seq;
    assert!(seed_seq > 0);
    for (i, ev) in child_events.iter().filter(|e| e.seq < seed_seq).enumerate() {
        assert_eq!(ev.event_type, source_events[i].event_type);
        assert_eq!(ev.data, source_events[i].data);
    }
    // Source is untouched.
    assert_eq!(
        db.session_events("src", None, None, None).unwrap().len(),
        source_events.len()
    );

    // Fork while a tool call is open (no result recorded): the child must get
    // forked-cause closers that mark the outcome unknown without replaying it.
    db.begin_turn("src", ts).unwrap();
    db.add_message("src", "user", "deploy", None, ts).unwrap();
    let meta = serde_json::json!([{"name":"run_shell","status":"running","call_id":"c1","args":"{}"}]);
    db.add_message("src", "tool", "run_shell running", Some(&meta), ts).unwrap();
    db.fork_session("src", None, "fork2", ts).unwrap();
    let f2_events = db.session_events("fork2", None, None, None).unwrap();
    let seed2 = f2_events
        .iter()
        .find(|e| e.event_type == "session/end-seed")
        .unwrap();
    let seed2_pos = f2_events.iter().position(|e| e.seq == seed2.seq).unwrap();
    let first_closer = f2_events.iter().position(|e| e.seq > seed2.seq).unwrap();
    assert!(seed2_pos < first_closer, "end-seed marker sits before synthetic closers");
    let result = f2_events
        .iter()
        .find(|e| e.event_type == "tool/result" && e.data["callId"] == "c1")
        .expect("forked closer result");
    assert_eq!(result.data["status"], "unknown");
    assert_eq!(result.data["error_code"], TOOL_OUTCOME_UNKNOWN);
    assert_eq!(result.data["result"], session_log::CLOSER_TEXT_FORKED_STARTED);
    assert_eq!(result.data["cause"], "forked");
    assert!(f2_events.iter().any(|e| e.event_type == "turn/end"
        && e.data["reason"]["kind"] == "forked"));
    assert_eq!(
        f2_events.iter().filter(|e| e.event_type == "tool/call").count(),
        1,
        "forking never replays the call"
    );
    let f2_rows = db.list_messages("fork2").unwrap();
    let tool_row = f2_rows.iter().find(|r| r.role == "tool").unwrap();
    assert_eq!(tool_row.tool_calls.as_ref().unwrap()[0]["status"], "unknown");
}

#[test]
fn truncate_is_an_append_only_rewind_event() {
    let (_dir, _path, db) = open_temp();
    let ts = "2026-01-01T00:00:00Z";
    db.create_session("s", "T", ts).unwrap();
    let u1 = db.add_message("s", "user", "one", None, ts).unwrap();
    let a1 = db.add_message("s", "assistant", "two", None, ts).unwrap();
    let u2 = db.add_message("s", "user", "three", None, ts).unwrap();
    let before = db.session_events("s", None, None, None).unwrap();
    let removed = db.truncate_messages_from("s", u2).unwrap();
    assert_eq!(removed, 1);

    let after = db.session_events("s", None, None, None).unwrap();
    assert!(
        after.len() > before.len(),
        "truncate appends a rewind event; the log is never mutated ({})",
        before.len()
    );
    for (a, b) in before.iter().zip(after.iter()) {
        assert_eq!(a.seq, b.seq);
        assert_eq!(a.event_type, b.event_type);
        assert_eq!(a.data, b.data);
    }
    assert_eq!(after.last().unwrap().event_type, "session/truncated");
    let rows = db.list_messages("s").unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].id, u1);
    assert_eq!(rows[1].id, a1);
    assert_eq!(rows[0].content, "one");
    assert_eq!(rows[1].content, "two");

    // New messages after the rewind append normally and stay visible.
    db.add_message("s", "user", "new question", None, ts).unwrap();
    let rows = db.list_messages("s").unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].content, "new question");
    let report = db.replay_session("s").unwrap();
    assert_eq!(report.message_count, 3);
    assert_eq!(report.telemetry.rewind_count, 1);
    assert_eq!(db.list_messages("s").unwrap().len(), 3);
}

#[test]
fn compaction_events_drive_projection_and_clear() {
    let (_dir, _path, db) = open_temp();
    let ts = "2026-01-01T00:00:00Z";
    db.create_session("s", "T", ts).unwrap();
    db.add_message("s", "user", "remember quantumzebra42", None, ts).unwrap();
    db.add_message("s", "assistant", "noted", None, ts).unwrap();
    let sid = db.add_compaction_summary("s", "summary keeps quantumzebra42", ts).unwrap();
    assert!(sid > 0);

    let events = db.session_events("s", None, None, None).unwrap();
    let types: Vec<&str> = events.iter().map(|e| e.event_type.as_str()).collect();
    let start = types.iter().position(|t| *t == "compaction/start").expect("start");
    let summary = types.iter().position(|t| *t == "compaction/summary").expect("summary");
    let end = types.iter().position(|t| *t == "compaction/end").expect("end");
    assert!(start < summary && summary < end);

    let rows = db.list_messages("s").unwrap();
    assert_eq!(rows.len(), 3);
    let sys = rows.iter().find(|r| r.role == "system").expect("compaction system row");
    assert_eq!(sys.content, "summary keeps quantumzebra42");
    assert_eq!(sys.tool_calls.as_ref().unwrap()["kind"], "compaction");
    let hits = db.recall("s", "quantumzebra42", 5).unwrap();
    assert!(!hits.is_empty(), "compaction summary is indexed for recall");

    let before_clear = db.session_events("s", None, None, None).unwrap().len();
    let removed = db.clear_non_system_messages("s").unwrap();
    assert_eq!(removed, 2);
    let rows = db.list_messages("s").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].role, "system");
    let events = db.session_events("s", None, None, None).unwrap();
    assert!(events.len() > before_clear, "clear appends compaction events; history stays in the log");
    assert!(events.iter().any(|e| e.event_type == "compaction/end"
        && e.data["clear_non_system"] == true));
    let t = db.session_telemetry("s").unwrap();
    assert_eq!(t.compactions, 1);
    assert_eq!(t.compactions_cleared, 1);
}

#[test]
fn telemetry_folds_event_families_and_survives_projection_loss() {
    let (_dir, path, db) = open_temp();
    let ts = "2026-01-01T00:00:00Z";
    db.create_session("s", "T", ts).unwrap();
    db.begin_turn("s", ts).unwrap();
    db.add_message("s", "user", "hello", None, ts).unwrap();
    db.checkpoint_before_request(
        "s",
        1,
        Some(serde_json::json!({"provider":"p","model":"m","wire_api":"openai"})),
        ts,
    )
    .unwrap();
    let running = serde_json::json!([{"name":"read_file","status":"running","call_id":"c1","args":"{}"}]);
    let row1 = db.add_message("s", "tool", "read_file running", Some(&running), ts).unwrap();
    let ok = serde_json::json!([{"name":"read_file","status":"ok","call_id":"c1","args":"{}","result":"x","error":null}]);
    db.update_tool_message(row1, "read_file ok", Some(&ok)).unwrap();
    let appr = serde_json::json!([{"name":"run_shell","status":"awaiting_approval","call_id":"c2","args":"{}","approval":{"approval_id":"a2"}}]);
    db.add_message("s", "tool", "run_shell awaiting_approval", Some(&appr), ts).unwrap();
    db.invalidate_stale_approvals().unwrap();
    db.append_assistant_attempt("s", 1, 3, ts).unwrap();
    db.add_compaction_summary("s", "sum", ts).unwrap();
    db.end_turn(
        "s",
        "completed",
        Some(serde_json::json!({
            "prompt_tokens": 100,
            "completion_tokens": 20,
            "cache_read_tokens": 7,
            "cache_creation_tokens": 3,
            "model_calls": 1
        })),
        ts,
    )
    .unwrap();

    let t = db.session_telemetry("s").unwrap();
    assert_eq!(t.format_version, 4);
    assert_eq!(t.turns_started, 1);
    assert_eq!(t.turns_completed, 1);
    assert_eq!(t.steps_started, 1);
    assert_eq!(t.steps_ended, 1);
    assert_eq!(t.llm_requests, 1);
    assert_eq!(t.assistant_attempts, 1);
    assert_eq!(t.input_tokens, 100);
    assert_eq!(t.output_tokens, 20);
    assert_eq!(t.cache_read_tokens, 7);
    assert_eq!(t.cache_write_tokens, 3);
    assert_eq!(t.tool_calls, 2);
    assert_eq!(t.tool_results, 2);
    assert_eq!(t.approvals_requested, 1);
    assert_eq!(t.approvals_decided, 1);
    assert_eq!(t.approvals_invalidated, 1);
    assert_eq!(t.tool_invalidated, 1);
    assert_eq!(t.compactions, 1);

    // Telemetry is derived from events, not from the materialized projection:
    // dropping messages rows must not change it.
    {
        let conn = raw(&path);
        conn.execute("DELETE FROM messages WHERE session_id = 's'", []).unwrap();
    }
    let t2 = db.session_telemetry("s").unwrap();
    assert_eq!(t, t2, "telemetry folds the log even with the projection wiped");
    let report = db.replay_session("s").unwrap();
    assert!(report.repaired);
    assert!(report.message_count >= 3);
}

#[test]
fn old_binary_rows_written_to_messages_are_adopted_into_the_log() {
    // Backward compatibility: an older Close build sharing the same database
    // appends a row directly to messages (event_seq NULL). The next open/read
    // must adopt it as an append-only event without losing its row id/content.
    let (_dir, path, db) = open_temp();
    let ts = "2026-01-01T00:00:00Z";
    db.create_session("s", "T", ts).unwrap();
    db.add_message("s", "user", "via events", None, ts).unwrap();
    {
        let conn = raw(&path);
        conn.execute(
            "INSERT INTO messages (session_id, role, content, created_at, seq) VALUES ('s', 'assistant', 'written by old binary', ?1, 99)",
            rusqlite::params![ts],
        )
        .unwrap();
    }
    let rows = db.list_messages("s").unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].content, "written by old binary");
    let events = db.session_events("s", None, None, None).unwrap();
    assert_eq!(
        events.iter().filter(|e| e.event_type == "assistant/message").count(),
        1,
        "unlinked legacy row became an event"
    );
    // The adopted row is now linked and stable across another open.
    let adopted_id = rows[1].id;
    drop(db);
    let db2 = Db::open_at(&path).unwrap();
    let rows2 = db2.list_messages("s").unwrap();
    assert_eq!(rows2.len(), 2);
    assert_eq!(rows2[1].id, adopted_id);
    assert_eq!(db2.session_events("s", None, None, None).unwrap().len(), events.len());
}

#[test]
fn delete_session_with_foreign_keys_purges_log_and_messages() {
    let (_dir, path, db) = open_temp();
    let ts = "2026-01-01T00:00:00Z";
    db.create_session("s", "T", ts).unwrap();
    db.add_message("s", "user", "hi", None, ts).unwrap();
    assert!(db.foreign_keys_enabled());
    db.delete_session("s").unwrap();
    let conn = raw(&path);
    for table in ["session_events", "session_headers", "messages"] {
        let n: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE session_id = 's'"),
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 0, "{table} rows remain after delete");
    }
}
