//! G3 evidence: two sessions run **concurrently**; cancelling one does NOT
//! affect the other. Uses a provider whose latency depends on the task text
//! (session "A task" ≈600ms, "B task" ≈1500ms) so the isolation is observable:
//! after cancelling A, A leaves the running set while B is still running.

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

struct SlowProvider;
impl ModelProvider for SlowProvider {
    fn id(&self) -> &str { "slow" }
    fn model(&self) -> &str { "slow-model" }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let is_b = req.messages.iter().any(|m| m.content.contains("B task"));
        std::thread::sleep(Duration::from_millis(if is_b { 1500 } else { 600 }));
        Ok(ChatResponse::text("done [DONE]"))
    }
}

fn isolated_state() -> Arc<ServerState> {
    let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let unique = uuid::Uuid::new_v4();
    let home = std::env::temp_dir().join(format!("close_conc_home_{unique}"));
    let data = std::env::temp_dir().join(format!("close_conc_data_{unique}"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    // This test binary only runs this test, so the process-global env is safe.
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    let dir = std::env::temp_dir().join(format!("close_conc_db_{unique}"));
    std::fs::create_dir_all(&dir).unwrap();
    let db = close_gui::db::Db::open_at(&dir.join("t.db")).unwrap();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(event_tx, command_tx, db, token));
    let reg = ProviderRegistry::new();
    reg.register(SlowProvider);
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    spawn_runtime_with_providers(state.clone(), command_rx, (Arc::new(reg), "slow".to_string()), tools);
    state
}

async fn chat(app: &axum::Router, token: &str, input: &str) -> StatusCode {
    let body = serde_json::json!({ "input": input, "mode": "do" }).to_string();
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/chat")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    resp.status()
}

async fn running(app: &axum::Router, token: &str) -> Vec<String> {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/sessions/running")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    v["running"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()
}

async fn cancel(app: &axum::Router, token: &str, session: &str) -> StatusCode {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/sessions/{session}/cancel"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    resp.status()
}

async fn wait_until(app: &axum::Router, token: &str, pred: impl Fn(&[String]) -> bool, ms: u64) -> Vec<String> {
    let deadline = std::time::Instant::now() + Duration::from_millis(ms);
    let mut last = Vec::new();
    while std::time::Instant::now() < deadline {
        last = running(app, token).await;
        if pred(&last) {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    last
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_sessions_concurrent_cancel_one_keeps_other() {
    close_core::process_registry::reset_cancel();
    let state = isolated_state();
    let token = state.api_token.clone();
    let app = router(state.clone());

    state.db.create_session("sess-A", "A", "t").unwrap();
    state.db.create_session("sess-B", "B", "t").unwrap();

    // Start session A.
    state.set_active_session("sess-A".into());
    assert_eq!(chat(&app, &token, "A task").await, StatusCode::OK);
    // Start session B (different conversation → runs concurrently).
    state.set_active_session("sess-B".into());
    assert_eq!(chat(&app, &token, "B task").await, StatusCode::OK);

    // Both must be running at the same time. Generous deadline: under a loaded
    // CI/multi-binary run the provider sleeps (600/1500ms) plus per-turn title
    // generation can stretch, and a too-tight deadline flakes without any
    // isolation bug.
    let both = wait_until(&app, &token, |r| {
        r.contains(&"sess-A".to_string()) && r.contains(&"sess-B".to_string())
    }, 6000).await;
    assert!(
        both.contains(&"sess-A".to_string()) && both.contains(&"sess-B".to_string()),
        "both sessions must run concurrently, got: {both:?}"
    );

    // Cancel ONLY A.
    assert_eq!(cancel(&app, &token, "sess-A").await, StatusCode::OK);

    // A must leave the running set while B is still running (isolation).
    // Generous deadline (see above) so a loaded machine cannot flake this.
    let after = wait_until(&app, &token, |r| !r.contains(&"sess-A".to_string()), 6000).await;
    assert!(!after.contains(&"sess-A".to_string()), "A must stop: {after:?}");
    assert!(
        after.contains(&"sess-B".to_string()),
        "B must keep running after A is cancelled: {after:?}"
    );

    // B finishes on its own. Generous deadline for the same load reason.
    let drained = wait_until(&app, &token, |r| r.is_empty(), 8000).await;
    assert!(drained.is_empty(), "both sessions must end cleanly: {drained:?}");
    close_core::process_registry::reset_cancel();
}
