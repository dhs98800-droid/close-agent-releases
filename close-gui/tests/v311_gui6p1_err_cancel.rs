//! v3.0.11 GUI P1 #4 (audit C1): a turn that ends in Err WHILE cancelled must
//! still settle its item task; and the sibling panic path must settle too.
//! Before the fix both left item_tasks at "running" forever.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_core::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry};
use close_core::tool::ToolRegistry;
use close_gui::events::AgentEvent;
use close_gui::items;
use close_gui::runtime::spawn_runtime_with_providers;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

/// Deterministic Err-under-cancel race: while the provider call runs it opens a
/// second SQLite connection and takes the database write lock. It then returns
/// Err (no cancel flag yet), so the Agent returns Err to the runtime; the
/// runtime's cleanup blocks on the write lock in
/// `state.finalize_running_tools`. The test then sends CancelSession (sets the
/// in-memory per-session cancel flag), waits, and releases the lock: the Err
/// arm is reached with cancel_flag == true.
struct ErrWithLockProvider {
    db_path: PathBuf,
    started: std::sync::mpsc::SyncSender<()>,
    blocker: Arc<Mutex<Option<rusqlite::Connection>>>,
}
impl ModelProvider for ErrWithLockProvider {
    fn id(&self) -> &str {
        "err-lock"
    }
    fn model(&self) -> &str {
        "err-lock-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let conn = rusqlite::Connection::open(&self.db_path).unwrap();
        conn.busy_timeout(Duration::from_secs(5)).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        *self.blocker.lock().unwrap() = Some(conn);
        let _ = self.started.send(());
        // A permanent (non-retryable) failure, so the Agent returns Err at
        // once instead of retrying while our write lock is held.
        Err(anyhow::anyhow!("HTTP 401 Unauthorized: invalid api key"))
    }
}

/// Sibling path: panic inside the provider.
struct PanicProvider {
    started: std::sync::mpsc::SyncSender<()>,
}
impl ModelProvider for PanicProvider {
    fn id(&self) -> &str {
        "panic-provider"
    }
    fn model(&self) -> &str {
        "panic-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let _ = self.started.send(());
        panic!("synthetic provider panic");
    }
}

fn init_env() {
    use std::sync::Once;
    static ENV: Once = Once::new();
    ENV.call_once(|| {
        let pid = std::process::id();
        let home = std::env::temp_dir().join(format!("close_err_home_{pid}"));
        let data = std::env::temp_dir().join(format!("close_err_data_{pid}"));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    });
}

fn app_with_provider<P: ModelProvider + 'static>(
    provider: P,
    provider_id: &str,
) -> (Arc<ServerState>, axum::Router, String, PathBuf) {
    let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let unique = uuid::Uuid::new_v4();
    let dir = std::env::temp_dir().join(format!("close_err_db_{unique}"));
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("t.db");
    let db = close_gui::db::Db::open_at(&db_path).unwrap();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let reg = ProviderRegistry::new();
    reg.register(provider);
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    spawn_runtime_with_providers(
        state.clone(),
        command_rx,
        (Arc::new(reg), provider_id.to_string()),
        tools,
    );
    (state.clone(), router(state), token, db_path)
}

async fn post_json(
    app: &axum::Router,
    token: &str,
    uri: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({})))
}

async fn wait_true(ms: u64, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_millis(ms);
    loop {
        if pred() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn err_under_cancel_settles_the_item_task() {
    init_env();
    let ts = "2026-01-01T00:00:00Z";

    // -------- Phase 1: runtime Err arm reached while cancel_flag is set --------
    let (started_tx, started_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let blocker: Arc<Mutex<Option<rusqlite::Connection>>> = Arc::new(Mutex::new(None));
    let probe_dir = std::env::temp_dir().join(format!("close_err_probe_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&probe_dir).unwrap();
    // The provider needs the real DB path, which the app helper creates. Use a
    // shared path decided here and opened by both.
    let shared_db = probe_dir.join("t.db");
    let provider = ErrWithLockProvider {
        db_path: shared_db.clone(),
        started: started_tx,
        blocker: blocker.clone(),
    };
    // Build the state on the SAME path (app helper normally makes its own, so
    // construct inline here).
    let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let db = close_gui::db::Db::open_at(&shared_db).unwrap();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let reg = ProviderRegistry::new();
    reg.register(provider);
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    spawn_runtime_with_providers(
        state.clone(),
        command_rx,
        (Arc::new(reg), "err-lock".to_string()),
        tools,
    );
    let app = router(state.clone());

    state.db.create_session("sess-err", "Task", ts).unwrap();
    // Seed a running tool row: the runtime's post-Agent cleanup
    // (finalize_running_tools) only writes when there is such a row, and that
    // write is what we block on the provider's held SQLite write lock so the
    // cancel command lands AFTER the Agent returned Err but BEFORE the Err arm.
    assert!(state.push_history_tool_start("sess-err", "run_shell", "{}", "seed-call") > 0);
    let item = items::create_item(&state.db, "Err item", "goal", "").unwrap();
    items::dispatch_task(&state.db, &item.id, "sess-err", "work", "do work").unwrap();
    let (st, body) = post_json(
        &app,
        &token,
        "/api/chat",
        serde_json::json!({"session_id":"sess-err","input":"run","mode":"do"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "chat: {body}");
    assert!(
        wait_true(4000, || started_rx.try_recv().is_ok()).await,
        "provider must open the lock and return Err"
    );
    // Give the task thread time to pass the Agent's (still uncancelled) Err
    // return and block in finalize_running_tools on the held write lock.
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(
        state.turn_running("sess-err"),
        "premise: the Err turn is blocked in cleanup while the write lock is held"
    );
    // Cancel NOW: the worker loop is free (the task is on its own thread), so
    // CancelSession sets the in-memory cancel_flag while cleanup is blocked.
    let (st, sbody) = post_json(
        &app,
        &token,
        "/api/sessions/sess-err/cancel",
        serde_json::json!({}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "cancel: {sbody}");
    tokio::time::sleep(Duration::from_millis(150)).await;
    // Release the write lock; the Err arm runs with cancel_flag == true.
    drop(blocker.lock().unwrap().take());
    assert!(
        wait_true(4000, || !state.turn_running("sess-err")).await,
        "Err-under-cancel turn must end"
    );
    let settled = wait_true(2000, || {
        items::get_item(&state.db, &item.id)
            .ok()
            .flatten()
            .and_then(|d| d.tasks.into_iter().next())
            .map(|t| t.status == items::TASK_STOPPED)
            .unwrap_or(false)
    })
    .await;
    let detail = items::get_item(&state.db, &item.id).unwrap().unwrap();
    let got = detail.tasks[0].status.clone();
    assert!(
        settled,
        "Err-under-cancel must settle item_tasks to '{}' (got '{got}')",
        items::TASK_STOPPED
    );

}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_panicked_turn_settles_the_item_task() {
    init_env();
    let ts = "2026-01-01T00:00:00Z";
    let (started2_tx, started2_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (state2, app2, token2, _db2) =
        app_with_provider(PanicProvider { started: started2_tx }, "panic-provider");
    state2.db.create_session("sess-panic", "Task", ts).unwrap();
    let item2 = items::create_item(&state2.db, "Panic item", "goal", "").unwrap();
    items::dispatch_task(&state2.db, &item2.id, "sess-panic", "work", "do work").unwrap();
    let (st, body) = post_json(
        &app2,
        &token2,
        "/api/chat",
        serde_json::json!({"session_id":"sess-panic","input":"run","mode":"do"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "chat2: {body}");
    assert!(
        wait_true(4000, || started2_rx.try_recv().is_ok()).await,
        "provider must be called (panic phase)"
    );
    assert!(
        wait_true(4000, || !state2.turn_running("sess-panic")).await,
        "panicked turn must leave the running set"
    );
    let settled2 = wait_true(3000, || {
        items::get_item(&state2.db, &item2.id)
            .ok()
            .flatten()
            .and_then(|d| d.tasks.into_iter().next())
            .map(|t| t.status == items::TASK_STOPPED)
            .unwrap_or(false)
    })
    .await;
    let detail2 = items::get_item(&state2.db, &item2.id).unwrap().unwrap();
    let got2 = detail2.tasks[0].status.clone();
    assert!(
        settled2,
        "a panicked turn must settle item_tasks to '{}' (got '{got2}')",
        items::TASK_STOPPED
    );
}
