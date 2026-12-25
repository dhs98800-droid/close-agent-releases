//! v3.0.11 GUI P1 #3 (audit B3): POST /api/undo must refuse a task_id that is
//! not a single safe path component, and must not answer 404 for a manifest
//! that exists but cannot be applied.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_core::journal::{self, FileChange, UndoManifest};
use close_gui::db::Db;
use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

fn init_env() {
    use std::sync::Once;
    static ENV: Once = Once::new();
    ENV.call_once(|| {
        let pid = std::process::id();
        let home = std::env::temp_dir().join(format!("close_undo_home_{pid}"));
        let data = std::env::temp_dir().join(format!("close_undo_data_{pid}"));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    });
}

fn app_only() -> (axum::Router, String) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_at(&dir.path().join("undo.db")).unwrap();
    let (event_tx, _) = broadcast::channel::<AgentEvent>(32);
    let (command_tx, _command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = "undo-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    std::mem::forget(dir);
    (router(state), token)
}

async fn post_undo(app: &axum::Router, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/undo")
                .header("content-type", "application/json")
                .header("authorization", "Bearer undo-token")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({})),
    )
}

#[tokio::test]
async fn undo_rejects_a_traversing_task_id_and_maps_apply_errors_honestly() {
    init_env();
    let (app, _token) = app_only();
    let data_root = journal::data_root();
    let victim = data_root.join("undo_escape_victim.txt");
    std::fs::write(&victim, "must survive").unwrap();

    // A manifest placed OUTSIDE close_journal/ whose path task_id="../evil_escape"
    // resolves to: <data>/close_journal/../evil_escape/manifest.json.
    // The journal root must exist for close_journal/../evil_escape to resolve
    // on the filesystem; create it so the OLD handler really reaches the
    // out-of-root manifest instead of failing on ENOENT.
    std::fs::create_dir_all(data_root.join("close_journal")).unwrap();
    let evil_dir = data_root.join("evil_escape");
    std::fs::create_dir_all(&evil_dir).unwrap();
    let mut m = UndoManifest::create("evil_escape");
    m.changes.push(FileChange {
        path: victim.clone(),
        kind: "created".into(),
        backup_path: None,
        backup_status: String::new(),
        added: Some(0),
        removed: Some(0),
        diff_note: String::new(),
        origin: String::new(),
        content_hash: None,
    });
    std::fs::write(
        evil_dir.join("manifest.json"),
        serde_json::to_string_pretty(&m).unwrap(),
    )
    .unwrap();

    let (status, body) = post_undo(&app, serde_json::json!({"task_id":"../evil_escape"})).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a traversing task_id must be refused with 400, got {body}"
    );
    assert_eq!(body["error"], "bad_task", "body: {body}");
    assert!(
        victim.exists(),
        "the out-of-journal manifest must never be executed"
    );
    let _ = std::fs::remove_dir_all(&evil_dir);

    // An existing manifest that cannot be applied (already applied) is not a
    // 404 "task not found": the record exists, the apply is a conflict.
    let applied_id = "undo-already-applied";
    let mut applied = UndoManifest::create(applied_id);
    applied.applied = true;
    journal::save_manifest(&applied).unwrap();
    let (status, body) = post_undo(&app, serde_json::json!({"task_id": applied_id})).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "existing-but-unapplicable manifest must be 409, got {body}"
    );
    assert_eq!(body["error"], "undo_failed", "body: {body}");

    // No manifest at all stays a 404, with an explicit code.
    let (status, body) = post_undo(&app, serde_json::json!({"task_id":"missing-task"})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "missing task: {body}");
    assert_eq!(body["error"], "undo_not_found", "body: {body}");

    let _ = std::fs::remove_file(&victim);
    let _ = std::fs::remove_dir_all(journal::journal_dir(applied_id));
}
