//! v3.1.1 — GUI runtime robustness on the server side.
//!
//! Two long-use defects pinned through the shipped state + router:
//!   * deleting a conversation left its queued steers in memory; the next task
//!     end auto-ran one and re-activated the deleted id;
//!   * tool-call arguments were persisted verbatim, so a big write_file stored
//!     its whole content in SQLite (twice) and every /api/history page carried it.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::db::Db;
use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

/// The contract bound (matches state::PERSISTED_TOOL_ARGS_MAX_CHARS).
const ARGS_CHAR_BUDGET: usize = 4000;

fn temp_state() -> (tempfile::TempDir, Arc<ServerState>, axum::Router) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_at(&dir.path().join("gui-runtime.db")).unwrap();
    let (event_tx, _) = broadcast::channel::<AgentEvent>(16);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "owner-token".to_string(),
    ));
    let app = router(state.clone());
    (dir, state, app)
}

#[tokio::test]
async fn deleting_a_session_drops_its_queued_steers_and_per_session_state() {
    let (_dir, state, app) = temp_state();
    let ts = "2026-01-01T00:00:00Z";
    state.db.create_session("s1", "Doomed", ts).unwrap();
    state.db.create_session("s2", "Keeper", ts).unwrap();
    state.queue_steer("s1", "message typed while busy".into());
    state.queue_steer("s2", "other conversation".into());
    state.session_reasoning.lock().insert("s1".into(), Some(true));
    let _loaded = state.loaded_tools_for("s1");

    let request = Request::builder()
        .method("DELETE")
        .uri("/api/sessions/s1")
        .header("authorization", "Bearer owner-token")
        .header("content-length", "0")
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(status, StatusCode::OK, "delete must succeed: {:?}", String::from_utf8_lossy(&bytes));

    // The deleted conversation's queued message is gone; the OTHER
    // conversation's queued message is still there and is the one auto-run.
    assert_eq!(
        state.pop_any_steer(),
        Some(("s2".to_string(), "other conversation".to_string())),
        "only the surviving conversation's steer may be auto-run"
    );
    assert_eq!(state.pop_any_steer(), None, "queue must not hold the deleted session's steer");
    assert!(
        !state.session_reasoning.lock().contains_key("s1"),
        "deleted conversation must not keep its reasoning override"
    );
    assert!(
        !state.session_loaded_tools.lock().contains_key("s1"),
        "deleted conversation must not keep its loaded-tool set"
    );
}

#[tokio::test]
async fn persisted_tool_arguments_are_bounded_without_breaking_their_json_shape() {
    let (_dir, state, _app) = temp_state();
    state.db.create_session("s1", "Big write", "2026-01-01T00:00:00Z").unwrap();
    let content = "x".repeat(50_000);
    let raw_args = serde_json::json!({
        "path": "/tmp/big-file.js",
        "append": true,
        "content": content,
    })
    .to_string();

    let row_id = state.push_history_tool_start("s1", "write_file", &raw_args, "call-1");
    assert!(row_id > 0, "tool row must be created");
    state.finish_history_tool(
        row_id,
        "s1",
        "write_file",
        "ok",
        12,
        &raw_args,
        "call-1",
        "wrote 50000 bytes",
        None,
    );

    let entries = state.history_for("s1");
    let tool = entries.iter().find(|e| e.role == "tool").expect("tool entry persisted");
    let summary = tool.tool_summary.as_ref().expect("tool summary");
    let meta = summary[0].args.as_deref().expect("args string persisted");
    assert!(
        meta.chars().count() <= ARGS_CHAR_BUDGET,
        "persisted args must be bounded, got {} chars",
        meta.chars().count()
    );
    let parsed: serde_json::Value = serde_json::from_str(meta).expect("clipped args stay valid JSON");
    assert_eq!(parsed["path"], "/tmp/big-file.js");
    assert_eq!(parsed["append"], true);
    let kept = parsed["content"].as_str().expect("content kept as a string");
    assert!(kept.contains("[truncated"), "oversized value must carry a truncation marker");
    assert!(kept.len() < content.len(), "content must actually be shortened");

    // Non-JSON arguments are clipped too, and small arguments pass through untouched.
    let huge_plain = "y".repeat(20_000);
    let row2 = state.push_history_tool_start("s1", "run_shell", &huge_plain, "call-2");
    assert!(row2 > 0);
    let after = state.history_for("s1");
    let plain_meta = after
        .iter()
        .filter(|e| e.role == "tool")
        .filter_map(|e| e.tool_summary.as_ref())
        .filter_map(|s| s.first())
        .find(|s| s.call_id.as_deref() == Some("call-2"))
        .and_then(|s| s.args.as_deref())
        .expect("second row persisted");
    assert!(
        plain_meta.chars().count() <= ARGS_CHAR_BUDGET,
        "non-JSON args must be bounded too, got {} chars",
        plain_meta.chars().count()
    );
    // A small argument object is stored byte-for-byte.
    let small = r#"{"path":"/a"}"#;
    let row3 = state.push_history_tool_start("s1", "read_file", small, "call-3");
    assert!(row3 > 0);
    let small_meta = state
        .history_for("s1")
        .into_iter()
        .filter_map(|e| e.tool_summary)
        .filter_map(|s| s.first().cloned())
        .find(|s| s.call_id.as_deref() == Some("call-3"))
        .and_then(|s| s.args)
        .expect("small args persisted");
    assert_eq!(small_meta, small);
}

#[test]
fn a_failed_tool_row_persists_a_bounded_error_field() {
    let (_dir, state, _app) = temp_state();
    state.db.create_session("s1", "Failure", "2026-01-01T00:00:00Z").unwrap();
    let long = format!("Error: {}\n{}", "head", "x".repeat(5000));
    let row = state.push_history_tool_start("s1", "run_shell", r#"{"command":"make"}"#, "call-fail");
    assert!(row > 0);
    state.finish_history_tool(
        row,
        "s1",
        "run_shell",
        "error",
        5,
        r#"{"command":"make"}"#,
        "call-fail",
        &long,
        Some(&long),
    );
    let entries = state.history_for("s1");
    let meta = entries
        .iter()
        .find(|e| e.role == "tool")
        .and_then(|e| e.tool_summary.as_ref())
        .and_then(|s| s.first())
        .expect("failed tool summary persisted");
    let err = meta.error.as_deref().expect("error text must be persisted for a failed call");
    assert!(err.starts_with("Error: head"), "error text lost: {err:?}");
    assert!(
        err.chars().count() <= 2100,
        "persisted error must be bounded like result, got {} chars",
        err.chars().count()
    );
    assert_eq!(meta.status, "error");
}
