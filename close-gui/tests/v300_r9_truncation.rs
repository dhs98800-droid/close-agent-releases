//! v3.0 R9-H3-1: ONE 200 MB tool output, truncated at all THREE exits.
//!
//! The three exits are different code paths with different budgets, and before
//! this test only the middle one carried a name and an assertion:
//!
//! 1. the model CONTEXT (close_core::agent::cap_for_context, 200,000 chars);
//! 2. the SSE EVENT stream (events::truncate_output, 2,000 chars);
//! 3. the DATABASE row the transcript is replayed from
//!    (state::finish_history_tool, the same 2,000-char preview plus its marker).
//!
//! The same 200 MB body goes through all three. The assertions are on the
//! numbers the exits actually produce, and the test PRINTS them, so "should be
//! truncated" is never the claim — the measured length is.

use std::sync::Arc;

use close_gui::db::Db;
use close_gui::state::{AgentCommand, ServerState};

/// 200 MB of a body that would blow every budget if it were not cut.
fn body_200mb() -> String {
    let mb = 1024 * 1024;
    let mut s = String::with_capacity(200 * mb);
    // Distinct markers at both ends, so a head-only cut is visible as such.
    s.push_str("HEAD-MARKER\n");
    while s.len() < 200 * mb {
        s.push_str("0123456789abcdef");
    }
    s.push_str("\nTAIL-MARKER\n");
    s
}

#[test]
fn one_200mb_output_is_truncated_at_all_three_exits() {
    let raw = body_200mb();
    let raw_chars = raw.chars().count();
    println!("[H3-1] input: {raw_chars} chars / {} bytes", raw.len());

    // ── Exit 1: the model context ────────────────────────────────────────
    let ctx = close_core::agent::cap_for_context(&raw);
    let ctx_chars = ctx.chars().count();
    let ctx_cap = close_core::agent::MAX_MODEL_TOOL_RESULT_CHARS;
    println!("[H3-1] context: {ctx_chars} chars (cap {ctx_cap} + marker)");
    assert!(
        ctx_chars <= ctx_cap + 200,
        "context exit kept {ctx_chars} chars, cap is {ctx_cap} + a marker"
    );
    assert!(ctx.contains("tool result truncated"), "the cut must be marked");
    assert!(ctx.starts_with("HEAD-MARKER"), "the head must survive");

    // ── Exit 2: the SSE event stream ─────────────────────────────────────
    let sse = close_gui::events::truncate_output(&raw);
    let sse_chars = sse.chars().count();
    let sse_cap = close_gui::events::TOOL_OUTPUT_MAX_CHARS;
    println!("[H3-1] sse: {sse_chars} chars (cap {sse_cap} + marker)");
    assert!(
        sse_chars <= sse_cap + 100,
        "sse exit kept {sse_chars} chars, cap is {sse_cap} + a marker"
    );
    assert!(sse.contains("output truncated"), "the frame must say it was cut");

    // ── Exit 3: the database row the transcript replays from ─────────────
    let dir = std::env::temp_dir().join(format!("close_r9_trunc_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("close.db");
    let db = Db::open_at(&db_path).expect("temp database");
    let (event_tx, _rx) = tokio::sync::broadcast::channel(16);
    let (command_tx, _crx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let state = Arc::new(ServerState::new_with_db(event_tx, command_tx, db));
    let session = "sess-r9-trunc";
    state
        .db
        .create_session(session, "truncation", "2026-12-12T00:00:00Z")
        .expect("session");
    // The REAL path: the row is written when the tool starts and filled in when
    // it finishes, exactly as the live runtime does it.
    let row = state.push_history_tool_start(session, "run_shell", "{}", "call-r9");
    assert!(row > 0, "the tool row must exist before the result does");
    state.finish_history_tool(
        row,
        session,
        "run_shell",
        "ok",
        12,
        "{}",
        "call-r9",
        &raw,
        None,
    );
    let q = "SELECT length(content), length(COALESCE(json_extract(tool_calls, '$[0].result'), '')), COALESCE(json_extract(tool_calls, '$[0].result'), '') FROM messages WHERE id = ?1";
    let conn = rusqlite::Connection::open(&db_path).expect("second connection");
    let (content_len, result_len, stored): (i64, i64, String) = conn
        .query_row(q, rusqlite::params![row], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .expect("the tool row must be readable");
    println!("[H3-1] db: length(content)={content_len} length(result)={result_len}");
    assert!(
        result_len as usize <= sse_cap + 100,
        "the persisted result is {result_len} chars, cap is {sse_cap} + a marker"
    );
    // length(content) is the row's own label ("run_shell ok"), never the body —
    // that is the storage shape, and it is asserted so a future change cannot
    // quietly start writing the whole output into it.
    assert!(
        content_len < 200,
        "length(content) is the row label, got {content_len}"
    );
    assert!(
        stored.contains("output truncated"),
        "the stored preview must say it was cut: {stored}"
    );
    assert!(raw_chars > 200_000, "the fixture must really exceed every cap");
    drop(state);
    let _ = std::fs::remove_dir_all(&dir);
}