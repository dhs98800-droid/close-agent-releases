//! v3.0 R8-F3: Finished sub-agents come from a record, not from a 15-minute timer.
//!
//! The pane's paging (ten rows, then ten at a time) was already code; what was
//! missing was 37 rows to page through, because the live store forgot a
//! finished sub-agent after 15 minutes and a restart emptied it. This pins the
//! source: what the server records is what the pane receives.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

/// CLOSE_CODE_DATA_DIR is process-wide, so the two tests cannot interleave.
static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The conversation these records belong to (R23-A: the endpoint is scoped).
const QA_SESSION: &str = "qa-r8-session";

/// One recorded sub-agent, in the exact shape spawn_agent writes.
fn record(n: usize) -> String {
    serde_json::json!({
        "task_id": format!("qa-subagent-{n:02}"),
        "task": format!("\u{4efb}\u{52a1} {n}"),
        "status": "done",
        "step": 3,
        "tool_calls": 2,
        "finished_at_ms": 1_700_000_000_000u64 + n as u64,
        "report_path": format!("/tmp/reports/qa-{n:02}.md"),
        "session": QA_SESSION,
        "log": ["sub-agent started", "done"],
    })
    .to_string()
}

#[tokio::test]
async fn thirty_seven_finished_subagents_are_all_served() {
    use close_gui::events::AgentEvent;
    use close_gui::server::router;
    use close_gui::state::{AgentCommand, ServerState};
    use tokio::sync::broadcast;

    let _guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let data = std::env::temp_dir().join(format!("close_r8_paging_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);

    // 37 records, exactly as the QA seed writes them.
    let mut lines = String::new();
    for n in 0..37 {
        lines.push_str(&record(n));
        lines.push('\n');
    }
    std::fs::write(data.join("subagents.jsonl"), lines).unwrap();

    let (event_tx, _) = broadcast::channel::<AgentEvent>(16);
    let (command_tx, _) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = tempfile::tempdir().unwrap();
    let db = close_gui::db::Db::open_at(&dir.path().join("paging.db")).expect("test DB");
    let token = "paging-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let app = router(state);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                // R23-A: the list is per-conversation, so the client must name it.
                .uri(format!("/api/subagents?session={QA_SESSION}"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();

    let items = json["items"].as_array().expect("items is a list");
    assert_eq!(items.len(), 37, "every finished sub-agent is served");
    assert!(
        items.iter().all(|i| i["status"] == "done"),
        "they are all finished, so the pane puts them in Finished"
    );
    assert_eq!(
        items[0]["task_id"], "qa-subagent-36",
        "newest first: the pane's first page is the most recent ten"
    );
    assert_eq!(
        items[36]["task_id"], "qa-subagent-00",
        "the oldest record is the last of the 37"
    );
}

/// A record that does not parse (a process killed mid-append) must not hide the
/// good records above it.
#[tokio::test]
async fn a_half_written_record_does_not_hide_the_rest() {
    use close_gui::events::AgentEvent;
    use close_gui::server::router;
    use close_gui::state::{AgentCommand, ServerState};
    use tokio::sync::broadcast;

    let _guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let data = std::env::temp_dir().join(format!("close_r8_paging_half_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);

    let mut lines = String::new();
    for n in 0..3 {
        lines.push_str(&record(n));
        lines.push('\n');
    }
    lines.push_str("{\"task_id\": \"cut-of");
    std::fs::write(data.join("subagents.jsonl"), lines).unwrap();

    let (event_tx, _) = broadcast::channel::<AgentEvent>(16);
    let (command_tx, _) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = tempfile::tempdir().unwrap();
    let db = close_gui::db::Db::open_at(&dir.path().join("paging2.db")).expect("test DB");
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "half-token".to_string(),
    ));
    let app = router(state);

    let resp = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/subagents?session={QA_SESSION}"))
                .header("authorization", "Bearer half-token")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["items"].as_array().unwrap().len(), 3, "the three good rows survive");
}
