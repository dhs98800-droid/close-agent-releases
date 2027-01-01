//! R23-A: a sub-agent belongs to the conversation that dispatched it.
//!
//! The reported defect: two sub-agents dispatched in conversation A stayed on
//! screen after switching to a brand-new conversation B. The cause was a
//! process-wide store served whole by `GET /api/subagents`; the conversation is
//! the missing filter.
//!
//! These tests drive the real endpoint (real router, real state) and pin the
//! three acceptance criteria:
//!   * A has two, B has none — each answer is scoped;
//!   * returning to A returns the same two;
//!   * two conversations with one each see exactly their own.
//!
//! They also pin the contract for a call that forgets to name a conversation:
//! an empty list that says why, never the whole process.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use tower::ServiceExt;

/// CLOSE_CODE_DATA_DIR is process-wide (it decides where subagents.jsonl lives),
/// so the history test cannot interleave with anything else in this file.
static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn test_app(tag: &str) -> (Router, String) {
    use close_gui::events::AgentEvent;
    use close_gui::server::router;
    use close_gui::state::{AgentCommand, ServerState};
    use tokio::sync::broadcast;

    let data = std::env::temp_dir().join(format!("close_r23_{}_{}", tag, std::process::id()));
    let _ = std::fs::remove_dir_all(&data);
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);

    let (event_tx, _) = broadcast::channel::<AgentEvent>(16);
    let (command_tx, _) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = tempfile::tempdir().unwrap();
    let db = close_gui::db::Db::open_at(&dir.path().join(format!("{tag}.db"))).expect("test DB");
    let token = format!("{tag}-token");
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    (router(state), token)
}

async fn get_json(app: &Router, uri: &str, token: &str) -> serde_json::Value {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "GET {uri}");
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

/// Seed one live sub-agent in `session`. The endpoint reads the same store the
/// spawn path writes, so this is the real record side, not a stub.
fn seed(session: &str, task_id: &str) {
    close_core::tools::spawn_agent::live_register(task_id, "review the diff", session);
}

/// Criterion 1 + 2: A has two running, B has none, and returning to A returns
/// the same two.
#[tokio::test]
async fn a_conversation_only_sees_its_own_subagents_and_keeps_them_on_return() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let (app, token) = test_app("scope");
    seed("r23-sess-A", "r23-a-1");
    seed("r23-sess-A", "r23-a-2");

    let a = get_json(&app, "/api/subagents?session=r23-sess-A", &token).await;
    let items = a["items"].as_array().expect("items");
    assert_eq!(items.len(), 2, "conversation A has both of its sub-agents: {a}");
    assert_eq!(a["running"], 2, "the chip counts A's running work: {a}");
    assert_eq!(a["session"], "r23-sess-A");
    assert!(
        items.iter().all(|i| i["session"] == "r23-sess-A"),
        "nothing from another conversation leaks in: {a}"
    );

    // Switch to a brand-new conversation: it dispatched nothing.
    let b = get_json(&app, "/api/subagents?session=r23-sess-B", &token).await;
    assert_eq!(b["items"].as_array().unwrap().len(), 0, "B sees no sub-agents: {b}");
    assert_eq!(b["running"], 0, "and its chip has nothing to show: {b}");

    // Back to A: same two, same ids.
    let back = get_json(&app, "/api/subagents?session=r23-sess-A", &token).await;
    let ids: Vec<&str> = back["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["task_id"].as_str())
        .collect();
    assert_eq!(ids.len(), 2, "returning to A still shows its two: {back}");
    assert!(ids.contains(&"r23-a-1") && ids.contains(&"r23-a-2"), "same ids: {ids:?}");
}

/// Criterion 3: two conversations, one sub-agent each, each sees exactly one.
#[tokio::test]
async fn two_conversations_each_see_only_their_own() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let (app, token) = test_app("split");
    seed("r23-split-A", "r23-split-a");
    seed("r23-split-B", "r23-split-b");

    let a = get_json(&app, "/api/subagents?session=r23-split-A", &token).await;
    let b = get_json(&app, "/api/subagents?session=r23-split-B", &token).await;

    let a_ids: Vec<&str> = a["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["task_id"].as_str())
        .collect();
    let b_ids: Vec<&str> = b["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["task_id"].as_str())
        .collect();
    assert_eq!(a_ids, vec!["r23-split-a"], "A sees exactly its own: {a}");
    assert_eq!(b_ids, vec!["r23-split-b"], "B sees exactly its own: {b}");
}

/// A request that does not name a conversation gets an empty list and a reason.
/// Falling back to the whole process is exactly the reported bug.
#[tokio::test]
async fn a_call_without_a_session_is_empty_and_says_why() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let (app, token) = test_app("nosession");
    seed("r23-nosess-A", "r23-nosess-a");

    let global = get_json(&app, "/api/subagents", &token).await;
    assert_eq!(global["ok"], true);
    assert_eq!(
        global["items"].as_array().unwrap().len(),
        0,
        "a global call must not enumerate every conversation: {global}"
    );
    assert_eq!(global["running"], 0, "and it must not borrow a count: {global}");
    let note = global["note"].as_str().unwrap_or("");
    assert!(
        note.contains("session_required") && note.contains("?session="),
        "the response must say what is missing: {global}"
    );

    // An empty parameter is the same as none.
    let empty = get_json(&app, "/api/subagents?session=", &token).await;
    assert_eq!(empty["items"].as_array().unwrap().len(), 0, "{empty}");
}

/// Finished outlives the live store through subagents.jsonl, so the recorded
/// list is scoped by the same conversation.
#[tokio::test]
async fn the_recorded_history_is_scoped_too() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let (app, token) = test_app("history");
    let data = std::env::var("CLOSE_CODE_DATA_DIR").expect("data dir");
    let mut lines = String::new();
    for (session, id) in [
        ("r23-hist-A", "r23-hist-a1"),
        ("r23-hist-A", "r23-hist-a2"),
        ("r23-hist-B", "r23-hist-b1"),
    ] {
        lines.push_str(
            &serde_json::json!({
                "task_id": id,
                "task": "recorded",
                "status": "done",
                "step": 1,
                "tool_calls": 0,
                "finished_at_ms": 1_700_000_000_000u64,
                "report_path": "",
                "session": session,
                "log": ["done"],
            })
            .to_string(),
        );
        lines.push('\n');
    }
    std::fs::write(std::path::Path::new(&data).join("subagents.jsonl"), lines).unwrap();

    let a = get_json(&app, "/api/subagents?session=r23-hist-A", &token).await;
    let b = get_json(&app, "/api/subagents?session=r23-hist-B", &token).await;
    assert_eq!(
        a["items"].as_array().unwrap().len(),
        2,
        "A's finished records are A's: {a}"
    );
    assert_eq!(
        b["items"].as_array().unwrap().len(),
        1,
        "B's finished record is B's: {b}"
    );
    assert!(
        a["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["session"] == "r23-hist-A"),
        "{a}"
    );
}
