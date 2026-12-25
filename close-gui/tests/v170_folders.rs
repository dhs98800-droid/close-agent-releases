//! v1.7.0 — chat folders (ordinary conversations only).
//!
//! The contract these tests pin:
//!   * the built-in folder exists on every open, survives a reopen, and cannot
//!     be deleted (it CAN be renamed);
//!   * creating a folder validates the name (empty / too long / duplicate);
//!   * deleting a folder moves its conversations BACK to the built-in one — a
//!     folder delete never deletes a conversation;
//!   * moving to an empty or unknown folder falls back to the default;
//!   * GET /api/sessions carries `folder_id`, which is what lets the sidebar
//!     group the list without a second request per row.
//!
//! Everything here is exercised through the shipped Db and the shipped router,
//! not a re-implementation.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

fn app_with_sessions() -> (tempfile::TempDir, axum::Router, Arc<ServerState>) {
    let dir = tempfile::tempdir().unwrap();
    let db = close_gui::db::Db::open_at(&dir.path().join("folders.db")).unwrap();
    db.create_session("session-A", "A", "2026-01-01T00:00:00Z")
        .unwrap();
    db.create_session("session-B", "B", "2026-01-02T00:00:00Z")
        .unwrap();
    let (event_tx, _) = broadcast::channel::<AgentEvent>(16);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "owner-token".to_string(),
    ));
    (dir, router(state.clone()), state)
}

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", "Bearer owner-token");
    let request = match body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(Body::from(v.to_string()))
            .unwrap(),
        None => {
            builder = builder.header("content-length", "0");
            builder.body(Body::empty()).unwrap()
        }
    };
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

fn folder_ids(json: &serde_json::Value) -> Vec<String> {
    json["folders"]
        .as_array()
        .expect("folders array")
        .iter()
        .map(|f| f["id"].as_str().unwrap_or("").to_string())
        .collect()
}

/// The built-in folder is created at open time and the migration is idempotent:
/// reopening the same file must not duplicate it.
#[test]
fn the_built_in_folder_exists_and_survives_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("folders.db");
    {
        let db = close_gui::db::Db::open_at(&path).unwrap();
        let folders = db.list_folders().unwrap();
        assert_eq!(folders.len(), 1, "a fresh database has exactly the built-in folder");
        assert_eq!(folders[0].id, close_gui::db::DEFAULT_FOLDER_ID);
        db.create_folder("mine", "Work", "2026-02-01T00:00:00Z").unwrap();
    }
    let db = close_gui::db::Db::open_at(&path).unwrap();
    let folders = db.list_folders().unwrap();
    let ids: Vec<&str> = folders.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(ids, vec![close_gui::db::DEFAULT_FOLDER_ID, "mine"],
        "the default folder stays first and the user folder survives a reopen");
}

/// A conversation created today lands in the default folder without anyone
/// asking, so the sidebar always has somewhere to draw it.
#[test]
fn new_sessions_start_in_the_default_folder() {
    let dir = tempfile::tempdir().unwrap();
    let db = close_gui::db::Db::open_at(&dir.path().join("folders.db")).unwrap();
    db.create_session("s1", "one", "2026-01-01T00:00:00Z").unwrap();
    let rows = db.list_sessions().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].folder_id, close_gui::db::DEFAULT_FOLDER_ID);
}

#[tokio::test]
async fn the_default_folder_cannot_be_deleted_but_can_be_renamed() {
    let (_dir, app, _state) = app_with_sessions();
    let (status, json) = call(&app, "DELETE", "/api/folders/default", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "the default folder must refuse deletion");
    assert_eq!(json["error"], "default_folder");

    let (status, _) = call(
        &app,
        "PATCH",
        "/api/folders/default",
        Some(serde_json::json!({ "name": "Inbox" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the default folder may be renamed");
    let (_, list) = call(&app, "GET", "/api/folders", None).await;
    assert_eq!(list["folders"][0]["name"], "Inbox");
    assert_eq!(folder_ids(&list), vec!["default".to_string()]);
}

#[tokio::test]
async fn deleting_a_folder_moves_its_conversations_back_to_default() {
    let (_dir, app, _state) = app_with_sessions();
    let (status, created) = call(
        &app,
        "POST",
        "/api/folders",
        Some(serde_json::json!({ "name": "Work" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let folder = created["id"].as_str().unwrap().to_string();

    let (status, moved) = call(
        &app,
        "POST",
        "/api/sessions/session-A/folder",
        Some(serde_json::json!({ "folder_id": folder })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(moved["folder_id"], folder);

    let (_, list) = call(&app, "GET", "/api/folders", None).await;
    let counts: Vec<i64> = list["folders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["count"].as_i64().unwrap_or(-1))
        .collect();
    assert_eq!(counts, vec![1, 1], "one conversation in each folder");

    let (status, _) = call(&app, "DELETE", &format!("/api/folders/{folder}"), None).await;
    assert_eq!(status, StatusCode::OK);

    let (_, sessions) = call(&app, "GET", "/api/sessions", None).await;
    let ids: Vec<&str> = sessions
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"session-A"), "deleting a folder must never delete a conversation");
    let a = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "session-A")
        .unwrap();
    assert_eq!(a["folder_id"], "default", "its conversations fall back to the default folder");
}

#[tokio::test]
async fn moving_to_an_empty_or_unknown_folder_falls_back_to_default() {
    let (_dir, app, _state) = app_with_sessions();
    let (status, created) = call(
        &app,
        "POST",
        "/api/folders",
        Some(serde_json::json!({ "name": "Work" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let folder = created["id"].as_str().unwrap().to_string();
    call(
        &app,
        "POST",
        "/api/sessions/session-B/folder",
        Some(serde_json::json!({ "folder_id": folder })),
    )
    .await;

    let (status, json) = call(
        &app,
        "POST",
        "/api/sessions/session-B/folder",
        Some(serde_json::json!({ "folder_id": "does-not-exist" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["folder_id"], "default", "an unknown folder falls back to the default");

    let (status, json) = call(
        &app,
        "POST",
        "/api/sessions/session-A/folder",
        Some(serde_json::json!({ "folder_id": "" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["folder_id"], "default", "an empty folder id means the default folder");
}

#[tokio::test]
async fn folder_creation_validates_the_name() {
    let (_dir, app, _state) = app_with_sessions();
    let (status, json) = call(
        &app,
        "POST",
        "/api/folders",
        Some(serde_json::json!({ "name": "   " })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["error"], "empty_name");

    let long = "x".repeat(41);
    let (status, json) = call(
        &app,
        "POST",
        "/api/folders",
        Some(serde_json::json!({ "name": long })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(json["error"], "name_too_long");

    let (status, _) = call(
        &app,
        "POST",
        "/api/folders",
        Some(serde_json::json!({ "name": "Work" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, json) = call(
        &app,
        "POST",
        "/api/folders",
        Some(serde_json::json!({ "name": "  Work  " })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "the name is trimmed before the duplicate check");
    assert_eq!(json["error"], "duplicate_name");
}

/// The sidebar reads `folder_id` off the session list; without it every row
/// would render under the default folder after a reload.
#[tokio::test]
async fn the_session_list_carries_the_folder_id() {
    let (_dir, app, _state) = app_with_sessions();
    let (status, sessions) = call(&app, "GET", "/api/sessions", None).await;
    assert_eq!(status, StatusCode::OK);
    for s in sessions.as_array().unwrap() {
        assert_eq!(s["folder_id"], "default", "every row must carry a folder id");
    }
}
