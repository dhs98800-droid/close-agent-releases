//! v1.1.0 - the boundary between close-core's loop events and the SSE wire.
//!
//! The core emits these three events as JSON strings through
//! Agent::with_event_sink; this crate maps them onto AgentEvent, which the
//! frontend switches on. That mapping is hand-written glue between two crates
//! and one JS consumer, so it is exactly where a field rename goes unnoticed.
//! These tests pin the wire shape from BOTH sides: the mapped event must
//! serialize back to the same keys the core sent, and the frontend's contract
//! (app.js handleTurnUxEvent) is what those keys are.

use close_gui::events::AgentEvent;

fn round_trip(json: &str) -> serde_json::Value {
    let evt = AgentEvent::from_core_loop_json(json).expect("event must map");
    let wire = evt.to_sse_data();
    serde_json::from_str(&wire).expect("mapped event must serialize")
}

#[test]
fn context_pressure_keeps_type_and_numbers() {
    let src = r#"{"type":"context_pressure","pressure":"warn","used":700,"window":1000}"#;
    let out = round_trip(src);
    assert_eq!(out["type"], "context_pressure");
    assert_eq!(out["pressure"], "warn");
    assert_eq!(out["used"], 700);
    assert_eq!(out["window"], 1000);
    assert_eq!(
        out.as_object().unwrap().len(),
        4,
        "the frontend reads exactly these four keys: {out}"
    );
}

#[test]
fn context_compacted_keeps_its_four_counts() {
    let src = r#"{"type":"context_compacted","kept":8,"summarized":12,"dropped":3,"reason":"auto"}"#;
    let out = round_trip(src);
    assert_eq!(out["type"], "context_compacted");
    assert_eq!(out["kept"], 8);
    assert_eq!(out["summarized"], 12);
    assert_eq!(out["dropped"], 3);
    assert_eq!(out["reason"], "auto");
}

#[test]
fn turn_outcome_carries_the_whole_evidence_block() {
    let src = r#"{"type":"turn_outcome","terminal":"needs_input","downgrade_reason":"no proof","evidence":{"files":[{"path":"src/a.rs","added":3,"removed":1}],"commands":[{"command":"cargo test","exit_code":0,"skipped":false}],"notes":["note"]}}"#;
    let out = round_trip(src);
    assert_eq!(out["type"], "turn_outcome");
    assert_eq!(out["terminal"], "needs_input");
    assert_eq!(out["downgrade_reason"], "no proof");
    let ev = &out["evidence"];
    assert_eq!(ev["files"][0]["path"], "src/a.rs");
    assert_eq!(ev["files"][0]["added"], 3);
    assert_eq!(ev["files"][0]["removed"], 1);
    assert_eq!(ev["commands"][0]["command"], "cargo test");
    assert_eq!(ev["commands"][0]["exit_code"], 0);
    assert_eq!(ev["commands"][0]["skipped"], false);
    assert_eq!(ev["notes"][0], "note");
}

#[test]
fn a_null_downgrade_reason_maps_to_none_and_serializes_back_to_null() {
    let src = r#"{"type":"turn_outcome","terminal":"done","downgrade_reason":null,"evidence":{"files":[],"commands":[],"notes":[]}}"#;
    let out = round_trip(src);
    assert_eq!(out["terminal"], "done");
    assert!(
        out["downgrade_reason"].is_null(),
        "the frontend tests for null, not for a missing key: {out}"
    );
}

#[test]
fn unknown_or_broken_payloads_are_ignored_not_fatal() {
    for bad in [
        r#"{"type":"something_new","x":1}"#,
        r#"{"type":"context_pressure","pressure":"warn"}"#,
        r#"{"type":"context_pressure","pressure":"warn","used":"700","window":1000}"#,
        r#"{"type":"turn_outcome","terminal":"done","evidence":"nope"}"#,
        r#"not json at all"#,
        r#"[]"#,
        "",
    ] {
        assert!(
            AgentEvent::from_core_loop_json(bad).is_none(),
            "must be ignored, not guessed: {bad}"
        );
    }
}

#[test]
fn every_terminal_spelling_round_trips() {
    for t in ["done", "needs_input", "blocked", "cancelled"] {
        let src = format!(
            r#"{{"type":"turn_outcome","terminal":"{t}","downgrade_reason":null,"evidence":{{"files":[],"commands":[],"notes":[]}}}}"#
        );
        let out = round_trip(&src);
        assert_eq!(out["terminal"], t, "terminal spelling must not be normalised");
    }
}

/// I-11: a loop event must be stamped with the turn that produced it.
///
/// close-core sends these events with no transport identity. The GUI filled the
/// gap from the process-wide snapshot, so with two conversations running, A's
/// "how this turn ended" line and its compaction row carried B's task id (or
/// none at all, in which case the frontend's per-conversation filter dropped
/// them). The forwarding thread knows its own task id; that is what is stamped
/// now, and the SSE transport turns it into the owning session.
#[test]
fn loop_events_carry_the_turn_that_produced_them() {
    let path = std::env::temp_dir().join(format!(
        "close_loop_stamp_{}_{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let db = close_gui::db::Db::open_at(&path).expect("temp db");
    let (etx, _) = tokio::sync::broadcast::channel(64);
    let (ctx, _crx) = tokio::sync::mpsc::unbounded_channel();
    let state = close_gui::state::ServerState::new_with_db_and_token(
        etx,
        ctx,
        db,
        "token".to_string(),
    );
    let mut rx = state.event_tx.subscribe();

    let outcome = r#"{"type":"turn_outcome","terminal":"failed","evidence":{"files":[],"commands":[],"notes":[]}}"#;
    state.broadcast_loop_json_for(outcome, Some("task-A"));
    let evt = rx.try_recv().expect("the verdict must be broadcast");
    let wire = serde_json::to_value(&evt).unwrap();
    assert_eq!(wire["type"], "turn_outcome");
    assert_eq!(
        wire["task_id"], "task-A",
        "the verdict must name the turn it is about: {wire}"
    );

    // The same event without a turn id must not invent one.
    state.broadcast_loop_json_for(outcome, None);
    let evt = rx.try_recv().expect("broadcast");
    let wire = serde_json::to_value(&evt).unwrap();
    assert!(
        wire.get("task_id").is_none() || wire["task_id"].is_null(),
        "no turn id means no task_id, never a guess: {wire}"
    );

    // Compaction rows are turn-scoped too.
    let compacted = r#"{"type":"context_compacted","kept":1,"summarized":2,"dropped":3,"reason":"auto"}"#;
    state.broadcast_loop_json_for(compacted, Some("task-B"));
    let evt = rx.try_recv().expect("broadcast");
    let wire = serde_json::to_value(&evt).unwrap();
    assert_eq!(wire["type"], "context_compacted");
    assert_eq!(wire["task_id"], "task-B");

    let _ = std::fs::remove_file(&path);
}

