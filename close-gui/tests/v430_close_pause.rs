//! v4.3.0 — Close (Beta) unified pause + openable task table.
//!
//! * `items::stop_all_tasks` moves every queued/running/needs_you row of an item
//!   to stopped atomically, writes one brief entry, leaves planned rows alone
//!   and recomputes the item status.
//! * `POST /api/items/{id}/stop-all` does the same through the real router and
//!   sends one CancelSession per stopped worker session.
//! * The task table (Close rail) has an always-reachable top-bar toggle, opens
//!   for a Close conversation even before a plan exists, and its stop-all
//!   control calls the unified endpoint.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::db::Db;
use close_gui::items;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

fn web(name: &str) -> String {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("cannot read {}: {e}", p.display()))
}

fn temp_db(tag: &str) -> (PathBuf, Db) {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "close-v430-pause-{tag}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("close.db");
    let db = Db::open_at(&path).unwrap();
    (path, db)
}

fn seed_item(db: &Db) -> (String, Vec<String>) {
    let item = items::create_item(db, "unified pause", "stop everything", "").unwrap();
    items::plan_tasks(
        db,
        &item.id,
        &[("planned only".to_string(), "not dispatched".to_string())],
    )
    .unwrap();
    let sids = vec!["s-queued".to_string(), "s-running".to_string(), "s-waiting".to_string()];
    for (i, sid) in sids.iter().enumerate() {
        items::dispatch_task(db, &item.id, sid, &format!("task {i}"), "prompt").unwrap();
    }
    items::mark_task_running(db, "s-running").unwrap();
    items::mark_needs_you(db, "s-waiting", "need a decision").unwrap();
    (item.id, sids)
}

#[test]
fn stop_all_tasks_stops_every_dispatched_row_and_keeps_planned_rows() {
    let (_path, db) = temp_db("items");
    let (item_id, sids) = seed_item(&db);
    let stopped = items::stop_all_tasks(&db, &item_id).unwrap();
    assert_eq!(stopped.len(), 3, "three dispatched rows must stop");
    let mut stopped_sids: Vec<String> = stopped.iter().map(|t| t.session_id.clone()).collect();
    stopped_sids.sort();
    let mut expected = sids.clone();
    expected.sort();
    assert_eq!(stopped_sids, expected);

    let detail = items::get_item(&db, &item_id).unwrap().unwrap();
    let planned = detail
        .tasks
        .iter()
        .find(|t| t.session_id.starts_with("plan:"))
        .expect("planned row kept");
    assert_eq!(planned.status, items::TASK_PLANNED, "planned rows were never dispatched");
    for t in detail.tasks.iter().filter(|t| !t.session_id.starts_with("plan:")) {
        assert_eq!(t.status, items::TASK_STOPPED, "{} must be stopped", t.session_id);
        assert!(t.result.contains("Stopped by the user"), "note: {}", t.result);
    }
    assert!(
        detail.item.brief.contains("All dispatched tasks stopped by the user (3)"),
        "brief must report the pause: {}",
        detail.item.brief
    );
    assert_eq!(detail.item.status, items::ITEM_IN_PROGRESS);

    // Idempotent: a second pause has nothing left to stop and writes no brief.
    let again = items::stop_all_tasks(&db, &item_id).unwrap();
    assert!(again.is_empty(), "second stop-all must be a no-op");
    let detail2 = items::get_item(&db, &item_id).unwrap().unwrap();
    assert_eq!(
        detail2.item.brief.matches("All dispatched tasks stopped by the user").count(),
        1,
        "brief must record the pause exactly once"
    );
}

#[tokio::test]
async fn stop_all_endpoint_cancels_every_stopped_session_and_reports() {
    let (_path, db) = temp_db("api");
    let (item_id, sids) = seed_item(&db);
    let (etx, _rx) = broadcast::channel(32);
    let (ctx, mut crx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = "test-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(etx, ctx, db, token.clone()));
    let app = router(state.clone());
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/items/{item_id}/stop-all"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
    assert_eq!(status, StatusCode::OK, "stop-all response: {json}");
    assert_eq!(json["ok"], true, "{json}");
    assert_eq!(json["stopped_count"], 3, "{json}");
    assert_eq!(json["cancelled"], 3, "{json}");
    assert_eq!(json["runtime_down"], false, "{json}");
    let mut reported: Vec<String> = json["stopped"]
        .as_array()
        .expect("stopped list")
        .iter()
        .map(|r| r["session_id"].as_str().unwrap_or("").to_string())
        .collect();
    reported.sort();
    let mut expected = sids.clone();
    expected.sort();
    assert_eq!(reported, expected);

    // One CancelSession per stopped worker session reached the runtime channel.
    let mut cancelled = Vec::new();
    while let Ok(cmd) = crx.try_recv() {
        if let AgentCommand::CancelSession { session } = cmd {
            cancelled.push(session);
        }
    }
    cancelled.sort();
    assert_eq!(cancelled, expected, "runtime must be told to cancel each session");

    let detail = items::get_item(&state.db, &item_id).unwrap().unwrap();
    for t in detail.tasks.iter().filter(|t| !t.session_id.starts_with("plan:")) {
        assert_eq!(t.status, items::TASK_STOPPED);
    }
}

#[test]
fn task_table_toggle_exists_in_dom_js_and_every_locale() {
    let html = web("index.html");
    assert!(
        html.contains("id=\"close-rail-toggle\"") && html.contains("data-i18n=\"close.rail.toggle\""),
        "top bar must expose the task-table toggle"
    );
    let rail = web("close-rail.js");
    assert!(rail.contains("function toggleRail("), "rail must expose a toggle");
    assert!(rail.contains("close-rail-toggle"), "toggle button must be wired");
    assert!(
        rail.contains("stopAllItemTasks"),
        "rail stop-all must use the unified stop-all endpoint"
    );
    assert!(
        rail.contains("if (hiddenByUser) hideRail(); else showRail();"),
        "a Close conversation with no plan yet still opens the task table"
    );
    let sessions = web("app-sessions.js");
    assert!(
        sessions.contains("function stopAllItemTasks(") && sessions.contains("/stop-all"),
        "unified stop-all transport missing"
    );
    // v5.3.1: one built-in English dictionary; no other locale overlays ship.
    let core = web("lang/en.json");
    assert!(core.matches("\"close.rail.toggle\":").count() >= 1, "English toggle key required");
    assert!(core.matches("\"close.rail.toggleTitle\":").count() >= 1);
    for loc in ["de", "es", "fr", "ja", "ko", "pt", "ru", "zh"] {
        let overlay = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(format!("i18n-{loc}.js"));
        assert!(!overlay.exists(), "built-in locale overlay i18n-{loc}.js must not ship");
    }
}
