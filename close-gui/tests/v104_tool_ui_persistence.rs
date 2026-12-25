//! v1.0.104 regression suite — "the tool-call UI disappears when you switch
//! conversation and come back" (reported with LOCAL Ollama models).
//!
//! Root cause pinned here: a `role='tool'` row used to be written only when the
//! tool FINISHED. Everything about a running tool lived in the live SSE stream
//! alone, so a transcript rebuilt from SQLite (which is what a session switch
//! does) had no card for it. With a local model a single tool runs for minutes
//! (model load + slow generation), so switching away mid-run and coming back was
//! guaranteed to lose the tool UI; with a cloud model the window was too short
//! to notice. The row is now written when the tool STARTS and updated in place
//! when it finishes.
//!
//! v1.0.104 (audit **C-04 / C-05 / R-01 / C-08**): four more defects were
//! found on top of that one, and they are pinned here too:
//!
//! * the tool call had NO identity — the GUI derived one from
//!   `hash(name + args)`, so two identical calls collided and the second card
//!   never finished;
//! * the tool's RESULT was never persisted, so no replay could show what the
//!   tool returned — the "execution record" did not exist in the store;
//! * the replay renderer produced different DOM from the live renderer, so the
//!   transcript after a switch was not the transcript before it (the frontend
//!   half of that is pinned by `close-gui/web/tests/tool_card.test.js`);
//! * the history read was keyed by a process-GLOBAL session slot, so one
//!   client could be served another client's transcript.
//!
//! These tests are written against the public `ServerState` surface.

use std::sync::Arc;

use close_gui::db::Db;
use close_gui::events::AgentEvent;
use close_gui::state::{AgentCommand, ServerState};

fn temp_db(tag: &str) -> (Db, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "close_v104_{}_{}",
        tag,
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    (Db::open_at(&dir.join("t.db")).unwrap(), dir)
}

fn state_with_db(db: Db) -> Arc<ServerState> {
    let (event_tx, _rx) = tokio::sync::broadcast::channel::<AgentEvent>(64);
    let (command_tx, _crx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    Arc::new(ServerState::new_with_db(event_tx, command_tx, db))
}

fn setup(tag: &str) -> (Arc<ServerState>, String, std::path::PathBuf) {
    let (db, dir) = temp_db(tag);
    let sid = format!("s{}", std::process::id());
    db.create_session(&sid, "S", "t0").unwrap();
    (state_with_db(db), sid, dir)
}

/// A tool row must exist in SQLite the moment the tool starts — before it ends.
#[test]
fn v104_tool_row_exists_while_the_tool_is_still_running() {
    let (st, sid, dir) = setup("start");

    st.push_history_to(&sid, "user", "do the thing".into(), None);
    let row = st.push_history_tool_start(
        &sid,
        "run_shell",
        r#"{"command":"sleep 300"}"#,
        "run-0-0-call_1",
    );
    assert!(row > 0, "start hook must return the persisted row id");

    let hist = st.history_for(&sid);
    let tool = hist
        .iter()
        .find(|e| e.role == "tool")
        .expect("a role='tool' row must exist while the tool is RUNNING");
    assert!(
        tool.content.ends_with(" running"),
        "an unfinished tool row must say running, got {:?}",
        tool.content
    );
    let meta = tool.tool_summary.as_ref().expect("tool_summary must be present");
    assert_eq!(meta[0].name, "run_shell");
    assert_eq!(meta[0].status, "running");
    assert!(
        meta[0].output_truncated.starts_with("args="),
        "the replay card needs the args preview, got {:?}",
        meta[0].output_truncated
    );
    // v1.0.104 (audit C-04): the row carries the call's identity, so a late
    // live event can bind to the replayed card.
    assert_eq!(
        meta[0].call_id.as_deref(),
        Some("run-0-0-call_1"),
        "the tool row must persist the call id"
    );

    let _ = std::fs::remove_dir_all(dir);
}

/// Switching away and back re-reads the DB. The in-flight tool row must survive
/// that round trip (this is the exact reported symptom).
#[test]
fn v104_in_flight_tool_row_survives_a_session_switch() {
    let (st, a, dir) = setup("switch");
    let b = format!("b{}", std::process::id());
    st.db.create_session(&b, "B", "t0").unwrap();

    st.push_history_to(&a, "user", "long local run".into(), None);
    st.push_history_tool_start(
        &a,
        "python_exec",
        r#"{"code":"time.sleep(300)"}"#,
        "run-0-0-call_1",
    );

    // Switch away, then come back — /api/history does exactly these two reads.
    st.set_active_session(b.clone());
    let other = st.history_clone();
    assert!(other.iter().all(|e| e.role != "tool"), "session B has no tool rows");
    st.set_active_session(a.clone());
    let back = st.history_clone();

    let tools: Vec<_> = back.iter().filter(|e| e.role == "tool").collect();
    assert_eq!(
        tools.len(),
        1,
        "the tool card must still be in the transcript after switching back, got {}",
        tools.len()
    );
    assert_eq!(
        tools[0].tool_summary.as_ref().map(|m| m[0].status.as_str()),
        Some("running"),
        "the card is still the running one"
    );

    let _ = std::fs::remove_dir_all(dir);
}

/// Finishing updates the SAME row: no duplicate card, status becomes terminal.
#[test]
fn v104_finish_updates_the_started_row_in_place() {
    let (st, sid, dir) = setup("finish");

    let row = st.push_history_tool_start(
        &sid,
        "read_file",
        r#"{"path":"a.txt"}"#,
        "run-0-0-call_1",
    );
    st.finish_history_tool(
        row,
        &sid,
        "read_file",
        "ok",
        42,
        r#"{"path":"a.txt"}"#,
        "run-0-0-call_1",
        "hello world",
        None,
    );

    let hist = st.history_for(&sid);
    let tools: Vec<_> = hist.iter().filter(|e| e.role == "tool").collect();
    assert_eq!(tools.len(), 1, "finish must not append a second row");
    assert_eq!(tools[0].content, "read_file ok");
    let meta = tools[0].tool_summary.as_ref().unwrap();
    assert_eq!(meta[0].status, "ok");
    assert!(
        meta[0].output_truncated.ends_with("| 42ms"),
        "duration must be filled in, got {:?}",
        meta[0].output_truncated
    );
    // v1.0.104 (audit R-01): the RESULT must be persisted. 1.0.104 stored the
    // tool's identity but never its output, so no replay could show what the
    // tool returned and the "execution record" did not exist in the store.
    assert_eq!(
        meta[0].result.as_deref(),
        Some("hello world"),
        "the finished tool row must carry the tool's result"
    );
    assert_eq!(meta[0].call_id.as_deref(), Some("run-0-0-call_1"));
    assert!(meta[0].error.is_none());

    let _ = std::fs::remove_dir_all(dir);
}

/// A FAILED tool must persist its error text, so the replay can say what went
/// wrong instead of showing an empty card.
#[test]
fn v104_failed_tool_persists_its_error() {
    let (st, sid, dir) = setup("err");

    let row = st.push_history_tool_start(
        &sid,
        "run_shell",
        r#"{"command":"false"}"#,
        "run-0-0-call_1",
    );
    st.finish_history_tool(
        row,
        &sid,
        "run_shell",
        "error",
        7,
        r#"{"command":"false"}"#,
        "run-0-0-call_1",
        "",
        Some("exit status 1"),
    );

    let hist = st.history_for(&sid);
    let tool = hist.iter().find(|e| e.role == "tool").unwrap();
    let meta = tool.tool_summary.as_ref().unwrap();
    assert_eq!(meta[0].status, "error");
    assert_eq!(meta[0].error.as_deref(), Some("exit status 1"));

    let _ = std::fs::remove_dir_all(dir);
}

/// Two identical calls in one turn must map to two distinct rows AND two
/// distinct call ids.
#[test]
fn v104_identical_calls_keep_separate_rows() {
    let (st, sid, dir) = setup("dup");

    let r1 = st.push_history_tool_start(
        &sid,
        "run_shell",
        r#"{"command":"ls"}"#,
        "run-0-0-call_1",
    );
    let r2 = st.push_history_tool_start(
        &sid,
        "run_shell",
        r#"{"command":"ls"}"#,
        "run-0-1-call_1",
    );
    assert_ne!(r1, r2);
    st.finish_history_tool(
        r1,
        &sid,
        "run_shell",
        "ok",
        1,
        r#"{"command":"ls"}"#,
        "run-0-0-call_1",
        "a b c",
        None,
    );
    st.finish_history_tool(
        r2,
        &sid,
        "run_shell",
        "error",
        2,
        r#"{"command":"ls"}"#,
        "run-0-1-call_1",
        "",
        Some("boom"),
    );

    let hist = st.history_for(&sid);
    let tools: Vec<_> = hist.iter().filter(|e| e.role == "tool").collect();
    assert_eq!(tools.len(), 2, "both calls must be visible");
    assert_eq!(tools[0].tool_summary.as_ref().unwrap()[0].status, "ok");
    assert_eq!(tools[1].tool_summary.as_ref().unwrap()[0].status, "error");
    // v1.0.104 (audit C-04): the two identical calls must carry DIFFERENT ids,
    // or the frontend's `querySelector` binds the second call's event to the
    // first card and the second card spins forever.
    let ids: Vec<Option<String>> = tools
        .iter()
        .map(|t| t.tool_summary.as_ref().unwrap()[0].call_id.clone())
        .collect();
    assert_ne!(
        ids[0], ids[1],
        "two identical calls must not share a call id: {ids:?}"
    );

    let _ = std::fs::remove_dir_all(dir);
}

/// A turn that dies while a tool runs (Stop / crash) must not leave a card
/// spinning forever on replay.
#[test]
fn v104_turn_end_closes_leftover_running_rows() {
    let (st, sid, dir) = setup("finalize");

    let row = st.push_history_tool_start(
        &sid,
        "run_shell",
        r#"{"command":"sleep 999"}"#,
        "run-0-0-call_1",
    );
    assert!(row > 0);
    let other = format!("o{}", std::process::id());
    st.db.create_session(&other, "Other", "t0").unwrap();
    st.push_history_tool_start(
        &other,
        "run_shell",
        r#"{"command":"sleep 1"}"#,
        "run-0-1-call_1",
    );

    st.finalize_running_tools(&sid);

    let hist = st.history_for(&sid);
    let tool = hist.iter().find(|e| e.role == "tool").expect("row kept");
    assert_eq!(tool.tool_summary.as_ref().unwrap()[0].status, "cancelled");
    assert_eq!(tool.content, "run_shell cancelled");
    // Other sessions are never touched.
    let other_hist = st.history_for(&other);
    assert_eq!(
        other_hist
            .iter()
            .find(|e| e.role == "tool")
            .unwrap()
            .tool_summary
            .as_ref()
            .unwrap()[0]
            .status,
        "running",
        "finalize must be scoped to the session whose turn ended"
    );

    let _ = std::fs::remove_dir_all(dir);
}

/// v1.0.104 (audit **C-08**): a history read must be scoped to the session it
/// names. 1.0.104 keyed the read off a process-GLOBAL slot that three
/// endpoints wrote to, so two clients (or the Tauri shell plus the CLI) fought
/// over one slot and one could be served the other's transcript.
#[test]
fn v104_history_reads_are_scoped_to_their_own_session() {
    let (st, a, dir) = setup("scope");
    let b = format!("b{}", std::process::id());
    st.db.create_session(&b, "B", "t0").unwrap();

    st.push_history_to(&a, "user", "session A".into(), None);
    st.push_history_tool_start(
        &a,
        "run_shell",
        r#"{"command":"ls"}"#,
        "run-0-0-call_1",
    );
    st.push_history_to(&b, "user", "session B".into(), None);

    // The server's default points at B …
    st.set_active_session(b.clone());
    // … but an explicit read of A must still return only A.
    let a_rows = st.history_for(&a);
    assert!(
        a_rows.iter().all(|e| e.content != "session B"),
        "session A's read must not contain session B's rows"
    );
    assert!(
        a_rows.iter().any(|e| e.role == "tool"),
        "session A's tool row must still be there"
    );
    let b_rows = st.history_for(&b);
    assert!(
        b_rows.iter().all(|e| e.content != "session A"),
        "session B's read must not contain session A's rows"
    );

    let _ = std::fs::remove_dir_all(dir);
}

// The FRONTEND half of the replay-fidelity contract is pinned by
// `close-gui/web/tests/tool_card.test.js` (a DOM-harness suite). v1.0.104
// pinned it here with source-string assertions, which could not fail on the
// actual symptom and broke on any harmless refactor — the audit's **F-15 /
// P1-6** finding.
