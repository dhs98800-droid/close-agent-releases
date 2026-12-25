//! Chat ownership must survive an upload/session-switch race.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

fn app_with_sessions() -> (
    tempfile::TempDir,
    axum::Router,
    Arc<ServerState>,
    tokio::sync::mpsc::UnboundedReceiver<AgentCommand>,
) {
    let dir = tempfile::tempdir().unwrap();
    let db = close_gui::db::Db::open_at(&dir.path().join("sessions.db")).unwrap();
    db.create_session("session-A", "A", "2026-01-01T00:00:00Z")
        .unwrap();
    db.create_session("session-B", "B", "2026-01-02T00:00:00Z")
        .unwrap();
    let (event_tx, _) = broadcast::channel::<AgentEvent>(16);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        "owner-token".to_string(),
    ));
    state.set_active_session("session-B".to_string());
    (dir, router(state.clone()), state, command_rx)
}

async fn post_chat(app: &axum::Router, session: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/chat")
                .header("authorization", "Bearer owner-token")
                .header("content-type", "application/json")
                .body(Body::from(
                    serde_json::json!({
                        "input": "run in the send-time conversation",
                        "mode": "do",
                        "attachments": [],
                        "session_id": session,
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn explicit_send_time_owner_beats_the_mutable_active_session() {
    let (_dir, app, _, mut commands) = app_with_sessions();
    let (status, body) = post_chat(&app, "session-A").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["session_id"], "session-A");
    let task_id = body["task_id"].as_str().unwrap().to_string();
    match commands.recv().await.unwrap() {
        AgentCommand::Chat {
            task_id: command_task,
            session_id,
            ..
        } => {
            assert_eq!(command_task, task_id);
            assert_eq!(session_id, "session-A");
        }
        other => panic!("expected Chat command, got {other:?}"),
    }
}

#[tokio::test]
async fn missing_explicit_session_is_rejected_without_queueing_work() {
    let (_dir, app, _, mut commands) = app_with_sessions();
    let (status, body) = post_chat(&app, "deleted-session").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"], "session_not_found");
    assert!(
        commands.try_recv().is_err(),
        "no command may be queued for a missing session"
    );
}
