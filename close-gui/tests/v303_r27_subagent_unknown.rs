//! v3.0.3 R27 — the records that name no conversation get their own surface.
//!
//! The reported regression: after the R26 fix for B-04, a brand-new
//! conversation showed an older conversation's finished sub-agents
//! ("Done · two", "Done · one"). The cause was `finished_history_for`
//! returning every record whose `session` was empty (pre-3.0 data) in EVERY
//! conversation's list, flagged `session_unknown`.
//!
//! R27 pins the contract of the real router:
//!   * a record that names no conversation is in NO conversation's `items`;
//!   * it is counted in `unknown_session_count` on every answer;
//!   * `GET /api/subagents/unknown` lists it, and only there;
//!   * `POST /api/subagents/unknown/clear` removes it and nothing else.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use http_body_util::BodyExt;
use tower::ServiceExt;

/// CLOSE_CODE_DATA_DIR is process-wide (it decides where subagents.jsonl
/// lives), so the tests in this file must not interleave.
static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn test_app(tag: &str) -> (Router, String) {
    use close_gui::events::AgentEvent;
    use close_gui::server::router;
    use close_gui::state::{AgentCommand, ServerState};
    use tokio::sync::broadcast;

    let data = std::env::temp_dir().join(format!("close_r27_{}_{}", tag, std::process::id()));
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

async fn send_json(app: &Router, method: &str, uri: &str, token: &str) -> serde_json::Value {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(uri)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "{method} {uri}");
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

async fn get_json(app: &Router, uri: &str, token: &str) -> serde_json::Value {
    send_json(app, "GET", uri, token).await
}

/// One finished record. `session: None` writes the pre-3.0 shape: no field.
fn record(task_id: &str, session: Option<&str>) -> String {
    let mut v = serde_json::json!({
        "task_id": task_id,
        "task": "review the diff",
        "status": "done",
        "step": 2,
        "tool_calls": 3,
        "finished_at_ms": 1_700_000_000_000u64,
        "report_path": "",
        "log": ["done"],
    });
    if let Some(s) = session {
        v["session"] = serde_json::json!(s);
    }
    serde_json::to_string(&v).unwrap()
}

fn seed_history(records: &[String]) {
    let data = std::env::var("CLOSE_CODE_DATA_DIR").expect("data dir");
    let mut body = String::new();
    for r in records {
        body.push_str(r);
        body.push('\n');
    }
    std::fs::write(std::path::Path::new(&data).join("subagents.jsonl"), body)
        .expect("write history");
}

fn ids(v: &serde_json::Value) -> Vec<String> {
    v["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|i| i["task_id"].as_str().map(str::to_string))
        .collect()
}

/// Criterion 1: a record with no session is in NO conversation's list, and
/// both conversations count it as unknown instead.
#[tokio::test]
async fn a_sessionless_record_is_in_no_conversation_list() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let (app, token) = test_app("scope");
    seed_history(&[
        record("old", None),
        record("a-1", Some("r27-A")),
        record("b-1", Some("r27-B")),
    ]);

    let a = get_json(&app, "/api/subagents?session=r27-A", &token).await;
    assert_eq!(ids(&a), vec!["a-1"], "A sees exactly its own: {a}");
    assert_eq!(a["unknown_session_count"], 1, "{a}");
    assert!(
        a["items"].as_array().unwrap().iter().all(|i| i.get("session_unknown").is_none()),
        "no record is flagged into the list any more: {a}"
    );

    let b = get_json(&app, "/api/subagents?session=r27-B", &token).await;
    assert_eq!(ids(&b), vec!["b-1"], "B sees exactly its own: {b}");
    assert_eq!(b["unknown_session_count"], 1, "{b}");

    // A conversation that dispatched nothing stays empty even though the
    // history file has a record that belongs to nobody.
    let fresh = get_json(&app, "/api/subagents?session=r27-new", &token).await;
    assert!(
        fresh["items"].as_array().unwrap().is_empty(),
        "a new conversation must not inherit the record: {fresh}"
    );
    assert_eq!(fresh["unknown_session_count"], 1, "{fresh}");
}

/// Criterion 2: the record is reachable — and only through its own endpoint.
#[tokio::test]
async fn the_unknown_endpoint_lists_the_record() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let (app, token) = test_app("list");
    seed_history(&[record("old-1", None), record("old-2", None)]);

    let unknown = get_json(&app, "/api/subagents/unknown", &token).await;
    assert_eq!(unknown["unknown_session_count"], 2, "{unknown}");
    let mut got = ids(&unknown);
    got.sort();
    assert_eq!(got, vec!["old-1", "old-2"], "the records are listed: {unknown}");

    // The reported shape: two no-session records plus two conversations that
    // dispatched nothing. BOTH lists are empty, and both count the record.
    for sess in ["r27-empty-A", "r27-empty-B"] {
        let answer = get_json(
            &app,
            &format!("/api/subagents?session={sess}"),
            &token,
        )
        .await;
        assert!(
            answer["items"].as_array().unwrap().is_empty(),
            "{sess} must show no sub-agent: {answer}"
        );
        assert_eq!(answer["unknown_session_count"], 2, "{answer}");
    }

    // The global call (no session) does not enumerate them as a chat either.
    let global = get_json(&app, "/api/subagents", &token).await;
    assert!(global["items"].as_array().unwrap().is_empty(), "{global}");
    assert_eq!(global["unknown_session_count"], 2, "{global}");
}

/// Criterion 3: Clear zeroes the count, removes only the no-session records,
/// and leaves every record that names a conversation in place.
#[tokio::test]
async fn clearing_zeroes_the_count_and_keeps_named_records() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let (app, token) = test_app("clear");
    seed_history(&[record("old", None), record("a-1", Some("r27-A"))]);

    let cleared = send_json(&app, "POST", "/api/subagents/unknown/clear", &token).await;
    assert_eq!(cleared["ok"], true, "{cleared}");
    assert_eq!(cleared["removed"], 1, "{cleared}");
    assert_eq!(cleared["unknown_session_count"], 0, "{cleared}");

    let unknown = get_json(&app, "/api/subagents/unknown", &token).await;
    assert!(unknown["items"].as_array().unwrap().is_empty(), "{unknown}");
    assert_eq!(unknown["unknown_session_count"], 0, "{unknown}");

    let a = get_json(&app, "/api/subagents?session=r27-A", &token).await;
    assert_eq!(ids(&a), vec!["a-1"], "the named record survives: {a}");
    assert_eq!(a["unknown_session_count"], 0, "{a}");

    // Idempotent: pressing Clear again removes nothing.
    let again = send_json(&app, "POST", "/api/subagents/unknown/clear", &token).await;
    assert_eq!(again["removed"], 0, "{again}");
}