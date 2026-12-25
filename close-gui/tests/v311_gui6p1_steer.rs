//! v3.0.11 GUI P1 #5 (audit C2): a message sent with attachments while its
//! conversation is busy must keep them: persisted on the user row and visible
//! to the model on the follow-up turn (queued steer path).

use std::sync::atomic::{AtomicUsize, Ordering};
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
use close_gui::runtime::spawn_runtime_with_providers;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

struct SteerProvider {
    started: std::sync::mpsc::SyncSender<()>,
    release: Mutex<std::sync::mpsc::Receiver<()>>,
    calls: Arc<Mutex<Vec<Vec<String>>>>,
    call_no: AtomicUsize,
}
impl ModelProvider for SteerProvider {
    fn id(&self) -> &str {
        "steer"
    }
    fn model(&self) -> &str {
        "steer-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let contents: Vec<String> = req.messages.iter().map(|m| m.content.clone()).collect();
        self.calls.lock().unwrap().push(contents);
        let n = self.call_no.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            let _ = self.started.send(());
            let _ = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5));
            Ok(ChatResponse::text("first answer [DONE]"))
        } else {
            Ok(ChatResponse::text(format!("answer {n} [DONE]")))
        }
    }
}

fn init_env() {
    use std::sync::Once;
    static ENV: Once = Once::new();
    ENV.call_once(|| {
        let pid = std::process::id();
        let home = std::env::temp_dir().join(format!("close_steer_home_{pid}"));
        let data = std::env::temp_dir().join(format!("close_steer_data_{pid}"));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    });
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
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_steered_message_keeps_its_attachments_in_db_and_for_the_model() {
    init_env();
    let calls = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let (started_tx, started_rx) = std::sync::mpsc::sync_channel::<()>(1);
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let unique = uuid::Uuid::new_v4();
    let dir = std::env::temp_dir().join(format!("close_steer_db_{unique}"));
    std::fs::create_dir_all(&dir).unwrap();
    let db = close_gui::db::Db::open_at(&dir.join("t.db")).unwrap();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let reg = ProviderRegistry::new();
    reg.register(SteerProvider {
        started: started_tx,
        release: Mutex::new(release_rx),
        calls: calls.clone(),
        call_no: AtomicUsize::new(0),
    });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    spawn_runtime_with_providers(
        state.clone(),
        command_rx,
        (Arc::new(reg), "steer".to_string()),
        tools,
    );
    let app = router(state.clone());
    // A non-placeholder title keeps the title-generation provider call out of
    // the call log, so calls[1] is exactly the steered follow-up turn.
    state
        .db
        .create_session("sess-steer", "Existing title", "2026-01-01T00:00:00Z")
        .unwrap();

    // First turn occupies the session.
    let (st, body) = post_json(
        &app,
        &token,
        "/api/chat",
        serde_json::json!({"session_id":"sess-steer","input":"first question","mode":"do"}),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "first chat: {body}");
    assert!(
        wait_true(4000, || started_rx.try_recv().is_ok()).await,
        "first model call must start"
    );

    // Attachment with known content.
    let att_path = dir.join("note.txt");
    let att_body = "SECRET-ATTACHMENT-BODY-123";
    std::fs::write(&att_path, att_body).unwrap();
    let att = serde_json::json!({
        "path": att_path.to_string_lossy(),
        "name": "note.txt",
        "mime": "text/plain",
        "size": att_body.len(),
    });
    let (st, body) = post_json(
        &app,
        &token,
        "/api/chat",
        serde_json::json!({
            "session_id":"sess-steer",
            "input":"second with attachment",
            "mode":"do",
            "attachments":[att],
        }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "steer chat: {body}");
    assert!(
        wait_true(3000, || state.steer_queue.lock().len() >= 1).await,
        "busy-session message must be queued as a steer"
    );

    // Let the first turn finish so the queued steer runs.
    let _ = release_tx.send(());
    assert!(
        wait_true(6000, || calls.lock().unwrap().len() >= 2).await,
        "the steered follow-up turn must reach the model"
    );
    let persisted_turn = wait_true(4000, || {
        state
            .history_for("sess-steer")
            .iter()
            .any(|e| e.role == "assistant" && e.content.contains("answer 1"))
    })
    .await;
    assert!(persisted_turn, "the follow-up answer must be persisted");
    tokio::time::sleep(Duration::from_millis(120)).await;

    let history = state.history_for("sess-steer");
    let users: Vec<_> = history
        .iter()
        .filter(|e| e.role == "user" && e.content.contains("second with attachment"))
        .collect();
    assert_eq!(
        users.len(),
        1,
        "the queued steer must be persisted exactly once: {history:?}"
    );
    assert_eq!(
        users[0].attachments.len(),
        1,
        "the queued steer's attachment must be stored on its user row: {:?}",
        users[0]
    );
    assert_eq!(users[0].attachments[0].name, "note.txt");

    let second_call = calls
        .lock()
        .unwrap()
        .get(1)
        .cloned()
        .unwrap_or_default()
        .join("\n");
    assert!(
        second_call.contains(att_body),
        "the follow-up model turn must see the attachment content; got: {second_call}"
    );
}
