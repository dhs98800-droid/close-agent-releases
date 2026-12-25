//! v3.0.11 GUI P1 #1 (audit B1): POST /api/session/truncate must cancel and
//! await ONLY the target conversation (per-session turn tracking), never the
//! process-wide Cancel/snapshot pair.
//!
//! Two failure modes pinned:
//!  1. another conversation finishes first → the global snapshot says
//!     "completed", so truncate neither cancels nor awaits the still-running
//!     target; its tail lands after the DELETE and revives the retracted turn.
//!  2. the target is truncated while a second conversation runs → the global
//!     Cancel stops the innocent conversation too.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_core::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry};
use close_core::tool::ToolRegistry;
use close_gui::events::AgentEvent;
use close_gui::runtime::spawn_runtime_with_providers;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

/// Scripted provider: the task text picks how long the turn takes and what it
/// answers, so the two timing scenarios are deterministic.
struct ScriptedProvider;
impl ModelProvider for ScriptedProvider {
    fn id(&self) -> &str {
        "scripted"
    }
    fn model(&self) -> &str {
        "scripted-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let joined = req
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if joined.contains("A-tail-uniq") {
            std::thread::sleep(Duration::from_millis(1200));
            return Ok(ChatResponse::text("A-tail-uniq [DONE]"));
        }
        if joined.contains("B-fast-uniq") {
            return Ok(ChatResponse::text("B-fast-done [DONE]"));
        }
        if joined.contains("C-slow-uniq") {
            std::thread::sleep(Duration::from_millis(700));
            return Ok(ChatResponse::text("C-tail [DONE]"));
        }
        if joined.contains("D-long-uniq") {
            std::thread::sleep(Duration::from_millis(1500));
            return Ok(ChatResponse::text("D-finish-uniq [DONE]"));
        }
        Ok(ChatResponse::text("generic [DONE]"))
    }
}

fn isolated_state() -> Arc<ServerState> {
    use std::sync::Once;
    static ENV: Once = Once::new();
    ENV.call_once(|| {
        let pid = std::process::id();
        let home = std::env::temp_dir().join(format!("close_trunc_home_{pid}"));
        let data = std::env::temp_dir().join(format!("close_trunc_data_{pid}"));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    });
    let (event_tx, _) = broadcast::channel::<AgentEvent>(512);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let unique = uuid::Uuid::new_v4();
    let dir = std::env::temp_dir().join(format!("close_trunc_db_{unique}"));
    std::fs::create_dir_all(&dir).unwrap();
    let db = close_gui::db::Db::open_at(&dir.join("t.db")).unwrap();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        close_gui::state::generate_api_token(),
    ));
    let reg = ProviderRegistry::new();
    reg.register(ScriptedProvider);
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    spawn_runtime_with_providers(
        state.clone(),
        command_rx,
        (Arc::new(reg), "scripted".to_string()),
        tools,
    );
    state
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

async fn wait_until(ms: u64, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_millis(ms);
    loop {
        if pred() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn truncate_waits_for_its_own_turn_and_never_cancels_another_session() {
    close_core::process_registry::reset_cancel();
    let state = isolated_state();
    let token = state.api_token.clone();
    let app = router(state.clone());
    let ts = "2026-01-01T00:00:00Z";
    state.db.create_session("trunc-A", "A", ts).unwrap();
    state.db.create_session("trunc-B", "B", ts).unwrap();
    state.db.create_session("trunc-C", "C", ts).unwrap();
    state.db.create_session("trunc-D", "D", ts).unwrap();

    // -------- Phase 1: A is still running after B already finished --------
    let old_id = state.push_history_to("trunc-A", "user", "old question".into(), None);
    assert!(old_id > 0, "seed message must be persisted");
    let (st, chat_a) = post_json(
        &app,
        &token,
        "/api/chat",
        serde_json::json!({"session_id":"trunc-A","input":"A-tail-uniq task","mode":"do"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "chat A: {chat_a}");
    assert!(
        wait_until(3000, || state.turn_running("trunc-A")).await,
        "A must be running"
    );
    let (st, chat_b) = post_json(
        &app,
        &token,
        "/api/chat",
        serde_json::json!({"session_id":"trunc-B","input":"B-fast-uniq task","mode":"do"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "chat B: {chat_b}");
    assert!(
        wait_until(4000, || !state.turn_running("trunc-B")).await,
        "B must finish on its own"
    );
    assert!(
        state.turn_running("trunc-A"),
        "premise: A is still running after B finished"
    );

    let (st, body) = post_json(
        &app,
        &token,
        "/api/session/truncate",
        serde_json::json!({"session_id":"trunc-A","message_id": old_id}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "truncate A: {body}");
    assert!(
        !state.turn_running("trunc-A"),
        "truncate must cancel AND await its own conversation before deleting"
    );
    assert!(
        wait_until(4000, || !state.turn_running("trunc-A")).await,
        "A must settle"
    );
    let remaining = state.history_for("trunc-A");
    assert!(
        remaining.iter().all(|e| e.id < old_id),
        "no retracted/revived message may remain (got {remaining:?})"
    );
    assert!(
        !remaining.iter().any(|e| e.content.contains("A-tail-uniq")),
        "A's tail must not be written back after truncation: {remaining:?}"
    );

    // -------- Phase 2: C truncated while D runs concurrently --------
    let old_id_c = state.push_history_to("trunc-C", "user", "old C".into(), None);
    assert!(old_id_c > 0);
    let mut events_rx = state.event_tx.subscribe();
    let (st, chat_c) = post_json(
        &app,
        &token,
        "/api/chat",
        serde_json::json!({"session_id":"trunc-C","input":"C-slow-uniq task","mode":"do"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "chat C: {chat_c}");
    let (st, chat_d) = post_json(
        &app,
        &token,
        "/api/chat",
        serde_json::json!({"session_id":"trunc-D","input":"D-long-uniq task","mode":"do"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "chat D: {chat_d}");
    let task_d = chat_d["task_id"].as_str().unwrap_or("").to_string();
    assert!(!task_d.is_empty(), "D task id: {chat_d}");
    assert!(
        wait_until(3000, || state.turn_running("trunc-C") && state.turn_running("trunc-D")).await,
        "both C and D must be running concurrently"
    );
    let (st, body) = post_json(
        &app,
        &token,
        "/api/session/truncate",
        serde_json::json!({"session_id":"trunc-C","message_id": old_id_c}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "truncate C: {body}");
    assert!(
        !state.turn_running("trunc-C"),
        "truncate C must await C before returning"
    );
    assert!(
        wait_until(5000, || !state.turn_running("trunc-D")).await,
        "D must finish on its own"
    );
    tokio::time::sleep(Duration::from_millis(150)).await;

    let mut cancelled_d = false;
    while let Ok(ev) = events_rx.try_recv() {
        if let AgentEvent::StatusChanged { status, task_id } = ev {
            if status == "cancelled" && task_id.as_deref() == Some(task_d.as_str()) {
                cancelled_d = true;
            }
        }
    }
    assert!(
        !cancelled_d,
        "truncating C must not cancel concurrent conversation D (task {task_d})"
    );
    let d_hist = state.history_for("trunc-D");
    assert!(
        d_hist.iter().any(|e| e.content.contains("D-finish-uniq")),
        "D must complete with its own answer: {d_hist:?}"
    );
    close_core::process_registry::reset_cancel();
}
