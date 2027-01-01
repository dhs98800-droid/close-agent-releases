//! v5.3.1 - the sub-agent control API over the GUI HTTP surface.
//!
//! The four local sub-agent handles (list_agents / send_message / wait_agent /
//! interrupt_agent) are exposed to the GUI as /api/agents* routes over the
//! same in-process registry. This test drives the real router against an
//! isolated home + data root; the user's real config is never touched.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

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

struct NoopProvider;
impl ModelProvider for NoopProvider {
    fn id(&self) -> &str {
        "noop"
    }
    fn model(&self) -> &str {
        "noop-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        Ok(ChatResponse::text("ok [DONE]"))
    }
}

fn isolated_state() -> (Arc<ServerState>, String) {
    let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let unique = uuid::Uuid::new_v4();
    let home = std::env::temp_dir().join(format!("close_agents_home_{unique}"));
    let data = std::env::temp_dir().join(format!("close_agents_data_{unique}"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    let dir = std::env::temp_dir().join(format!("close_agents_db_{unique}"));
    std::fs::create_dir_all(&dir).unwrap();
    let db = close_gui::db::Db::open_at(&dir.join("t.db")).unwrap();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(event_tx, command_tx, db, token.clone()));
    let reg = ProviderRegistry::new();
    reg.register(NoopProvider);
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    spawn_runtime_with_providers(state.clone(), command_rx, (Arc::new(reg), "noop".to_string()), tools);
    (state, token)
}

async fn json_call(
    app: axum::Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<serde_json::Value>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    let request = match body {
        Some(value) => builder
            .header("content-type", "application/json")
            .body(Body::from(value.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value =
        serde_json::from_slice(&bytes).unwrap_or_else(|_| serde_json::json!({}));
    (status, json)
}

#[tokio::test]
async fn the_agent_routes_list_message_wait_and_interrupt() {
    let (state, token) = isolated_state();
    let child = close_core::subagent_registry::register(
        "task-v531-gui-0001",
        "parent-task",
        "inspect the parser",
        "session-gui",
        close_core::subagent_registry::new_inbox(),
        Arc::new(AtomicBool::new(false)),
        Arc::new(|message: &str| Ok(format!("restarted: {message}"))),
    );

    // List: the registered child is visible with its public id and status.
    let (status, json) = json_call(router(state.clone()), "GET", "/api/agents", &token, None).await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["ok"].as_bool(), Some(true));
    assert!(
        json["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["id"].as_str() == Some(child.id.as_str()) && a["status"] == "running"),
        "the child must be listed as running: {json}"
    );

    // Send: a running child takes the message at its next step.
    let (status, json) = json_call(
        router(state.clone()),
        "POST",
        "/api/agents/send",
        &token,
        Some(serde_json::json!({
            "agent": child.task_id,
            "message": "look at the lexer instead"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["outcome"].as_str(), Some("steered"), "{json}");
    assert_eq!(child.inbox.next_step().len(), 1, "the message reached the inbox");

    // Wait: once the child reports, the wait returns the message.
    child.replies.push("lexer checked".to_string());
    let (status, json) = json_call(
        router(state.clone()),
        "POST",
        "/api/agents/wait",
        &token,
        Some(serde_json::json!({ "agent": child.id, "timeout_secs": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["outcome"].as_str(), Some("message"), "{json}");
    assert_eq!(json["text"].as_str(), Some("lexer checked"), "{json}");

    // Interrupt: the stop is cooperative; the cancel flag is set.
    let (status, json) = json_call(
        router(state.clone()),
        "POST",
        "/api/agents/interrupt",
        &token,
        Some(serde_json::json!({ "agent": child.id })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["ok"].as_bool(), Some(true));
    assert!(child.cancel.load(std::sync::atomic::Ordering::SeqCst));

    // Wait on the stopped child: it is no longer active, so the wait ends
    // with what it finished with instead of hanging.
    let (status, json) = json_call(
        router(state.clone()),
        "POST",
        "/api/agents/wait",
        &token,
        Some(serde_json::json!({ "agent": child.id, "timeout_secs": 1 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{json}");
    assert_eq!(json["outcome"].as_str(), Some("finished"), "{json}");

    // Refusals: a missing id is a 400 and an unknown id is a 404.
    let (status, _) = json_call(
        router(state.clone()),
        "POST",
        "/api/agents/send",
        &token,
        Some(serde_json::json!({ "message": "hi" })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = json_call(
        router(state.clone()),
        "POST",
        "/api/agents/interrupt",
        &token,
        Some(serde_json::json!({ "agent": "no-such-agent" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
