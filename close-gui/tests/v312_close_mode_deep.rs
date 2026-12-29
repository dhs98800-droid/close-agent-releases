//! v3.1.2 follow-up — Close (Beta) end-to-end consistency regressions.
//!
//! Every test drives only the shipped public API (items, close_ops tools, the
//! axum router) and fails on the af18663 baseline.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use close_gui::db::Db;
use close_gui::events::AgentEvent;
use close_gui::state::{AgentCommand, ServerState};
use close_gui::items;
use tower::ServiceExt;

static ENV: Once = Once::new();
static CONFIG_LOCK: Mutex<()> = Mutex::new(());

fn init_env() {
    ENV.call_once(|| {
        let pid = std::process::id();
        let home = std::env::temp_dir().join(format!("close_beta_home_{pid}"));
        let data = std::env::temp_dir().join(format!("close_beta_data_{pid}"));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    });
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "close_beta_{}_{}_{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn temp_db(tag: &str) -> Db {
    let dir = temp_dir(tag);
    Db::open_at(&dir.join("test.db")).expect("temp db")
}

fn make_state(dir: &std::path::Path) -> (Arc<ServerState>, tokio::sync::mpsc::UnboundedReceiver<AgentCommand>, String) {
    init_env();
    let db = Db::open_at(&dir.join("api.db")).expect("db");
    let (event_tx, _events) = tokio::sync::broadcast::channel::<AgentEvent>(128);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = "beta-test-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(event_tx, command_tx, db, token.clone()));
    (state, command_rx, token)
}

async fn post(app: &axum::Router, token: &str, uri: &str) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = http_body_util::BodyExt::collect(resp.into_body())
        .await
        .unwrap()
        .to_bytes();
    let v = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, v)
}

// ---------------------------------------------------------------------------
// 1. Review window: the item must not read "done" while a task is reviewing.
// ---------------------------------------------------------------------------
#[test]
fn reviewing_moves_the_item_back_to_in_progress() {
    let db = temp_db("reviewing_item");
    let item = items::create_item(&db, "Ship", "goal", "").unwrap();
    items::dispatch_task(&db, &item.id, "s-rev", "write hero", "prompt").unwrap();
    items::settle_task(&db, "s-rev", "completed", "done").unwrap();
    assert_eq!(
        items::get_item(&db, &item.id).unwrap().unwrap().item.status,
        items::ITEM_DONE,
        "precondition: the only task finished, so the item was done before review"
    );

    items::set_task_reviewing(&db, "s-rev").unwrap();
    let d = items::get_item(&db, &item.id).unwrap().unwrap();
    assert_eq!(d.tasks[0].status, items::TASK_REVIEWING);
    assert_eq!(
        d.item.status, items::ITEM_IN_PROGRESS,
        "an item whose task is still under review must not say done"
    );

    items::finish_review(&db, "s-rev").unwrap();
    let d = items::get_item(&db, &item.id).unwrap().unwrap();
    assert_eq!(d.tasks[0].status, items::TASK_DONE);
    assert_eq!(d.item.status, items::ITEM_DONE);
}

// ---------------------------------------------------------------------------
// 2. Dispatching into a finished item reopens it.
// ---------------------------------------------------------------------------
#[test]
fn dispatching_into_a_done_item_makes_it_in_progress_again() {
    let db = temp_db("dispatch_done");
    let item = items::create_item_owned(&db, "Ship", "goal", "", "close-1").unwrap();
    items::dispatch_task(&db, &item.id, "s-one", "first", "p").unwrap();
    items::settle_task(&db, "s-one", "completed", "ok").unwrap();
    assert_eq!(
        items::get_item(&db, &item.id).unwrap().unwrap().item.status,
        items::ITEM_DONE
    );
    // A completed item can receive a follow-up task.
    items::dispatch_task(&db, &item.id, "s-two", "second", "p").unwrap();
    let d = items::get_item(&db, &item.id).unwrap().unwrap();
    assert_eq!(d.tasks.len(), 2);
    assert_eq!(
        d.item.status, items::ITEM_IN_PROGRESS,
        "a queued follow-up task means the item is in progress, not done"
    );
}

// ---------------------------------------------------------------------------
// 3. A failed task must not fall back to "todo" (never started).
// ---------------------------------------------------------------------------
#[test]
fn an_item_whose_only_task_stopped_is_not_todo() {
    let db = temp_db("stopped_todo");
    let item = items::create_item(&db, "Ship", "goal", "").unwrap();
    items::dispatch_task(&db, &item.id, "s-fail", "t", "p").unwrap();
    items::settle_task(&db, "s-fail", "failed", "boom").unwrap();
    let d = items::get_item(&db, &item.id).unwrap().unwrap();
    assert_eq!(d.tasks[0].status, items::TASK_STOPPED);
    assert_eq!(
        d.item.status, items::ITEM_IN_PROGRESS,
        "work was attempted and failed; the item must not look like it was never started"
    );
}

// ---------------------------------------------------------------------------
// 4. Restart recovery: a task owned by a dead process is converged to stopped,
//    while a task owned by a live/current process is left alone.
// ---------------------------------------------------------------------------
#[test]
fn reopening_the_database_converges_tasks_of_a_dead_process() {
    let dir = temp_dir("recover");
    let path = dir.join("recover.db");
    let (item_id, dead_session, live_session);
    {
        let db = Db::open_at(&path).expect("db");
        let item = items::create_item_owned(&db, "Recover", "goal", "", "close-1").unwrap();
        item_id = item.id.clone();
        items::dispatch_task(&db, &item.id, "s-dead", "crashed task", "p").unwrap();
        items::dispatch_task(&db, &item.id, "s-live", "live task", "p").unwrap();
        // Simulate a task whose owning process is gone.
        let raw = rusqlite::Connection::open(&path).unwrap();
        raw.execute("UPDATE item_tasks SET owner_pid=999999 WHERE session_id='s-dead'", [])
            .expect("owner_pid must be recorded for dispatched tasks");
        dead_session = "s-dead".to_string();
        live_session = "s-live".to_string();
    }

    // Re-open the database, exactly as a restarted app does.
    let db = Db::open_at(&path).expect("reopen db");
    let d = items::get_item(&db, &item_id).unwrap().unwrap();
    let dead = d.tasks.iter().find(|t| t.session_id == dead_session).unwrap();
    let live = d.tasks.iter().find(|t| t.session_id == live_session).unwrap();
    assert_eq!(
        dead.status,
        items::TASK_STOPPED,
        "a task from a dead process cannot keep running forever"
    );
    assert!(
        dead.result.contains("Interrupted"),
        "the result must say honestly that the task was interrupted: {}",
        dead.result
    );
    assert_eq!(
        live.status,
        items::TASK_QUEUED,
        "a task owned by this live process must not be swept"
    );
    assert!(
        d.item.brief.contains("Task interrupted:"),
        "the brief must record the interruption: {}",
        d.item.brief
    );
    assert_ne!(
        d.item.status,
        items::ITEM_DONE,
        "an interrupted item is not done"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 5. Cancel endpoint honesty (HTTP through the shipped router).
// ---------------------------------------------------------------------------
fn create_item_and_plan(state: &Arc<ServerState>) -> (String, String) {
    let item = items::create_item(&state.db, "Cancel", "goal", "").unwrap();
    items::plan_tasks(&state.db, &item.id, &[("planned one".to_string(), "note".to_string())]).unwrap();
    let planned_sid = items::get_item(&state.db, &item.id)
        .unwrap()
        .unwrap()
        .tasks
        .into_iter()
        .find(|t| t.status == items::TASK_PLANNED)
        .unwrap()
        .session_id;
    (item.id, planned_sid)
}

#[tokio::test]
async fn cancelling_a_planned_task_is_refused_by_the_api() {
    let _guard = CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir("cancel_planned");
    let (state, _rx, token) = make_state(&dir);
    let (item_id, planned_sid) = create_item_and_plan(&state);
    let app = close_gui::server::router(state.clone());

    let (status, body) = post(
        &app,
        &token,
        &format!("/api/items/{item_id}/tasks/{planned_sid}/cancel"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a planned row was never dispatched and cannot be 'cancelled': {body}"
    );
    let d = items::get_item(&state.db, &item_id).unwrap().unwrap();
    assert_eq!(d.tasks[0].status, items::TASK_PLANNED);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cancelling_a_finished_task_is_refused_by_the_api() {
    let _guard = CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir("cancel_done");
    let (state, _rx, token) = make_state(&dir);
    let item = items::create_item(&state.db, "Cancel", "goal", "").unwrap();
    items::dispatch_task(&state.db, &item.id, "s-done", "finished", "p").unwrap();
    items::settle_task(&state.db, "s-done", "completed", "ok").unwrap();
    let app = close_gui::server::router(state.clone());

    let (status, body) = post(
        &app,
        &token,
        &format!("/api/items/{}/tasks/s-done/cancel", item.id),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a finished task must not answer ok:true to a stop: {body}"
    );
    let d = items::get_item(&state.db, &item.id).unwrap().unwrap();
    assert_eq!(d.tasks[0].status, items::TASK_DONE);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cancelling_with_the_runtime_down_reports_503() {
    let _guard = CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir("cancel_down");
    let (state, rx, token) = make_state(&dir);
    let item = items::create_item(&state.db, "Cancel", "goal", "").unwrap();
    items::dispatch_task(&state.db, &item.id, "s-run", "running", "p").unwrap();
    items::mark_task_running(&state.db, "s-run").unwrap();
    drop(rx); // the runtime is not accepting commands
    let app = close_gui::server::router(state.clone());

    let (status, body) = post(
        &app,
        &token,
        &format!("/api/items/{}/tasks/s-run/cancel", item.id),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "a cancel nobody received must not claim success: {body}"
    );
    assert_eq!(body.get("error").and_then(|v| v.as_str()), Some("runtime_down"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cancelling_a_running_task_reaches_the_runtime() {
    let _guard = CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir("cancel_ok");
    let (state, mut rx, token) = make_state(&dir);
    let item = items::create_item(&state.db, "Cancel", "goal", "").unwrap();
    items::dispatch_task(&state.db, &item.id, "s-run2", "running", "p").unwrap();
    items::mark_task_running(&state.db, "s-run2").unwrap();
    let app = close_gui::server::router(state.clone());

    let (status, body) = post(
        &app,
        &token,
        &format!("/api/items/{}/tasks/s-run2/cancel", item.id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "cancel should be accepted: {body}");
    match rx.try_recv() {
        Ok(AgentCommand::CancelSession { session }) => assert_eq!(session, "s-run2"),
        other => panic!("expected CancelSession for s-run2, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 6. Orchestrator dispatch: carries the project folder and never creates a
//    ghost item when no plan exists.
// ---------------------------------------------------------------------------
#[test]
fn close_dispatch_carries_goal_acceptance_instructions_and_project_dir() {
    let _guard = CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir("dispatch_prompt");
    let (state, mut rx, _token) = make_state(&dir);
    let item = items::create_item_owned(&state.db, "Ship", "ship the landing page", "/tmp/proj-x", "sess-close").unwrap();
    items::plan_tasks(
        &state.db,
        &item.id,
        &[("write hero".to_string(), "hero renders at 1440".to_string())],
    )
    .unwrap();
    let registry = close_core::tool::ToolRegistry::new();
    close_gui::close_ops::register_tools(&registry, state.clone());
    let tool = registry.tool("close_dispatch").expect("close_dispatch");
    close_gui::close_ops::set_turn_session("sess-close");
    let args: close_core::tool::ToolArgs = serde_json::json!({
        "task": "1",
        "instructions": "keep it one page"
    });
    let out = tool.run(args).expect("dispatch ok");
    assert!(out.contains("dispatched"), "unexpected reply: {out}");
    let cmd = rx.try_recv().expect("a Chat command was sent");
    let prompt = match cmd {
        AgentCommand::Chat { input, .. } => input,
        other => panic!("expected Chat, got {other:?}"),
    };
    assert!(prompt.contains("ship the landing page"), "goal missing: {prompt}");
    assert!(prompt.contains("write hero"), "task title missing: {prompt}");
    assert!(prompt.contains("hero renders at 1440"), "acceptance missing: {prompt}");
    assert!(prompt.contains("keep it one page"), "instructions missing: {prompt}");
    assert!(
        prompt.contains("Project directory: /tmp/proj-x"),
        "the GUI/CLI path carries the project folder; orchestrator dispatch must too: {prompt}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn close_dispatch_without_a_plan_does_not_create_a_ghost_item() {
    let _guard = CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir("dispatch_ghost");
    let (state, _rx, _token) = make_state(&dir);
    let registry = close_core::tool::ToolRegistry::new();
    close_gui::close_ops::register_tools(&registry, state.clone());
    let tool = registry.tool("close_dispatch").expect("close_dispatch");
    close_gui::close_ops::set_turn_session("sess-noplan");
    let args: close_core::tool::ToolArgs = serde_json::json!({"task": "1"});
    let out = tool.run(args).expect("refusal is a normal answer");
    assert!(out.contains("call close_plan first"), "unexpected reply: {out}");
    assert!(
        items::item_for_session(&state.db, "sess-noplan").unwrap().is_none(),
        "a refused dispatch must not leave an empty item behind"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 7. API dispatch failure leaves no orphan close_task session.
// ---------------------------------------------------------------------------
#[tokio::test]
async fn a_failed_dispatch_records_no_orphan_session() {
    let _guard = CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir("dispatch_orphan");
    let (state, _rx, token) = make_state(&dir);
    let item = items::create_item(&state.db, "Orphan", "goal", "").unwrap();
    // Break ONLY the task INSERT: reads and the session insert still work, so
    // the failure lands exactly at the step after create_session_kind.
    {
        let raw = rusqlite::Connection::open(dir.join("api.db")).unwrap();
        raw.execute_batch(
            "CREATE TRIGGER fail_task_insert BEFORE INSERT ON item_tasks \
             BEGIN SELECT RAISE(ABORT, 'injected insert failure'); END;",
        )
        .unwrap();
    }
    let app = close_gui::server::router(state.clone());
    let req = Request::builder()
        .method("POST")
        .uri(format!("/api/items/{}/dispatch", item.id))
        .header("authorization", format!("Bearer {token}"))
        .header("content-type", "application/json")
        .body(Body::from(serde_json::json!({"title":"t"}).to_string()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let raw = rusqlite::Connection::open(dir.join("api.db")).unwrap();
    let sessions: i64 = raw
        .query_row("SELECT COUNT(*) FROM sessions WHERE kind='close_task'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(sessions, 0, "a dispatch that failed to record its task must not leave a session");
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 8. Deleting a dispatched task's conversation keeps the item consistent.
// ---------------------------------------------------------------------------
#[test]
fn deleting_a_task_session_updates_item_status_and_brief() {
    let dir = temp_dir("delete_task");
    let db = Db::open_at(&dir.join("del.db")).unwrap();
    let item = items::create_item(&db, "Ship", "goal", "").unwrap();
    items::dispatch_task(&db, &item.id, "s-del", "write hero", "p").unwrap();
    items::settle_task(&db, "s-del", "completed", "ok").unwrap();
    assert_eq!(items::get_item(&db, &item.id).unwrap().unwrap().item.status, items::ITEM_DONE);

    db.delete_session("s-del").unwrap();
    let d = items::get_item(&db, &item.id).unwrap().unwrap();
    assert!(d.tasks.is_empty(), "the deleted session's task row is gone");
    assert_eq!(
        d.item.status, items::ITEM_TODO,
        "an item with no tasks left must not keep its old 'done' status"
    );
    assert!(
        d.item.brief.contains("Task session deleted:") && d.item.brief.contains("write hero"),
        "the brief must record that the task session was deleted: {}",
        d.item.brief
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 9. Claiming a planned task marks the item in progress immediately.
// ---------------------------------------------------------------------------
#[test]
fn claiming_a_planned_task_marks_the_item_in_progress() {
    let dir = temp_dir("claim_status");
    let db = Db::open_at(&dir.join("claim.db")).unwrap();
    let item = items::create_item(&db, "Ship", "goal", "").unwrap();
    items::plan_tasks(&db, &item.id, &[("write hero".to_string(), "accept".to_string())]).unwrap();
    items::set_item_status(&db, &item.id, items::ITEM_TODO).unwrap();
    let claimed = items::claim_planned_task(
        &db,
        &item.id,
        "1",
        "real-sid",
        &"2026-01-01T00:00:00Z".to_string(),
        |p| format!("[Close] {}", p.title),
    )
    .unwrap();
    assert!(claimed.is_some());
    assert_eq!(
        items::get_item(&db, &item.id).unwrap().unwrap().item.status,
        items::ITEM_IN_PROGRESS,
        "claiming the plan row starts the item before the worker begins running"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 10. /api/close/state must report a DB failure as 500, not as "no item".
// ---------------------------------------------------------------------------
async fn get(app: &axum::Router, token: &str, uri: &str) -> (StatusCode, serde_json::Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = http_body_util::BodyExt::collect(resp.into_body())
        .await
        .unwrap()
        .to_bytes();
    let v = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, v)
}

#[tokio::test]
async fn close_state_reports_a_db_error_instead_of_an_empty_item() {
    let _guard = CONFIG_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = temp_dir("state_error");
    let (state, _rx, token) = make_state(&dir);
    let ts = "2026-01-01T00:00:00Z".to_string();
    state.db.create_session_kind("close-sid", "Close", &ts, "close").unwrap();
    items::create_item_owned(&state.db, "Ship", "goal", "", "close-sid").unwrap();
    {
        let raw = rusqlite::Connection::open(dir.join("api.db")).unwrap();
        raw.execute_batch("ALTER TABLE item_tasks RENAME TO item_tasks_broken").unwrap();
    }
    let app = close_gui::server::router(state.clone());
    let (status, body) = get(&app, &token, "/api/close/state?session=close-sid").await;
    assert_eq!(
        status,
        StatusCode::INTERNAL_SERVER_ERROR,
        "a broken item read must not answer ok:true with item:null: {body}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 11. v5.1.1: the legacy Close list entry is retired from the GUI; the Atelier
//     entry replaces it and opens the mission workspace. The old "empty Close
//     list creates a Close conversation" path must be gone.
// ---------------------------------------------------------------------------
#[test]
fn legacy_close_list_is_retired_and_atelier_entry_replaces_it() {
    let web = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("web");
    let tools = std::fs::read_to_string(web.join("app-tools.js")).unwrap();
    let hint = tools
        .split("var hintWanted = filtered.length === 0 && searching;")
        .nth(1)
        .expect("empty-state block");
    let hint = &hint[..hint.find("function renderRows").unwrap_or(hint.len())];
    assert!(
        !hint.contains("SidebarIA.openClose") && !hint.contains("side.close.new"),
        "the retired Close list must not create Close conversations: {hint}"
    );
    let ia = std::fs::read_to_string(web.join("sidebar-ia.js")).unwrap();
    assert!(ia.contains("id: \"atelier\""), "the sidebar must expose the Atelier entry");
    assert!(ia.contains("openAtelier") && ia.contains("CloseMissions.open"), "the entry opens the Atelier workspace");
    assert!(!ia.contains("/api/close/session"), "the GUI must not create legacy Close conversations");
    assert!(ia.contains("new-atelier-option"), "the new-task menu must offer Atelier");
    let html = std::fs::read_to_string(web.join("index.html")).unwrap();
    assert!(html.contains("id=\"new-atelier-option\""), "Atelier option must be in the new-task menu");
    assert!(!html.contains("new-close-option"), "the old Close option must be gone");
    assert!(!html.contains("data-kind=\"close\""), "the old Close list tab must be gone");
    let app = close_gui::server::app_js_source();
    assert_eq!(
        app.matches("\"side.close.new\":").count(),
        2,
        "side.close.new must exist in both dictionaries"
    );
    assert!(app.contains("\"side.close.new\": \"New Atelier session\""), "en label names Atelier");
    assert!(app.contains("\"side.close.new\": \"新建 Atelier 会话\""), "zh label names Atelier");
    assert!(
        !app.contains("dispatch one below") && !app.contains("在下面派一个"),
        "the read-only rail has no dispatch form below; the old copy was misleading"
    );
}
