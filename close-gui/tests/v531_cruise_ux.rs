//! v5.3.1 - Cruise Mode UX contract on the desktop runtime and REST API.
//!
//! Pins the four UI phases and the controls the page drives:
//!
//! * `off` -> `on` (armed) -> `paused` (resumable) -> `on` ...;
//! * resume starts round 1 and announces `cruise_continued`;
//! * a model that closes with a question or [BLOCKED] pauses the chain and
//!   keeps Cruise on (it is never forced into another round);
//! * a guardrail pause is resumable and the resumed chain can complete;
//! * a chain that was running when the app died comes back paused with a
//!   visible reason instead of looping;
//! * the REST view reports phase, round, usage and the last outcome, so a
//!   refreshed window renders the same state as the live events.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_core::provider::{
    ChatRequest, ChatResponse, ModelProvider, ProviderRegistry,
};
use close_core::tool::{FnTool, ToolRegistry, ToolSpec};
use close_gui::events::AgentEvent;
use close_gui::runtime::spawn_runtime_with_providers;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Harness {
    state: Arc<ServerState>,
    app: axum::Router,
    token: String,
    #[allow(dead_code)]
    command_rx: tokio::sync::mpsc::UnboundedReceiver<AgentCommand>,
    db_path: std::path::PathBuf,
}

fn harness(tag: &str) -> Harness {
    let home = std::env::temp_dir().join(format!("close_v531_ux_home_{tag}"));
    let _ = std::fs::create_dir_all(&home);
    let _ = std::fs::remove_file(home.join("config.toml"));
    std::env::set_var("CLOSE_CODE_HOME", &home);
    let (event_tx, _events) = broadcast::channel::<AgentEvent>(64);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = std::env::temp_dir().join(format!(
        "close_v531_ux_db_{tag}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::create_dir_all(&dir);
    let db_path = dir.join("test.db");
    let db = close_gui::db::Db::open_at(&db_path).unwrap();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let app = router(state.clone());
    Harness {
        state,
        app,
        token,
        command_rx,
        db_path,
    }
}

impl Harness {
    fn session(&self) -> String {
        let id = format!("cruise-ux-{}", uuid::Uuid::new_v4());
        self.state
            .db
            .create_session(&id, "cruise ux", "2026-01-01T00:00:00Z")
            .expect("session row");
        id
    }

    async fn request(
        &self,
        method: &str,
        uri: &str,
        body: Option<&str>,
    ) -> (StatusCode, serde_json::Value) {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {}", self.token));
        if body.is_some() {
            b = b.header("content-type", "application/json");
        }
        let req = b
            .body(match body {
                Some(s) => Body::from(s.to_string()),
                None => Body::empty(),
            })
            .unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({})),
        )
    }

    async fn get_json(&self, uri: &str) -> (StatusCode, serde_json::Value) {
        self.request("GET", uri, None).await
    }

    async fn post(&self, uri: &str, body: &str) -> (StatusCode, serde_json::Value) {
        self.request("POST", uri, Some(body)).await
    }
}

/// v5.3.1: the REST API exposes the four phases, persists the paused chain
/// (a second handle on the same file reads it) and clears everything on off.
#[tokio::test]
async fn the_rest_api_reports_four_phases_and_persists_them() {
    let _guard = SERIAL.lock().await;
    let h = harness("phases");
    let id = h.session();

    let (st, body) = h.get_json(&format!("/api/sessions/{id}/cruise")).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "off");
    assert_eq!(body["enabled"], false);
    assert!(body["last_outcome"].is_null());

    // Legacy {"enabled": true} still works and lands in the armed phase.
    let (st, body) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"enabled":true}"#)
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "on");
    assert_eq!(body["enabled"], true);
    assert_eq!(body["round"], 0);

    // Pausing keeps Cruise on and records why.
    let (st, body) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"action":"pause"}"#)
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "paused");
    assert_eq!(body["enabled"], true);
    assert_eq!(body["last_outcome"]["code"], "cancelled");
    let msg = body["last_outcome"]["message"].as_str().unwrap_or("");
    assert!(msg.contains("stopped"), "pause note: {msg}");

    // The paused chain is on disk: a fresh handle reads the same status.
    let db2 = close_gui::db::Db::open_at(&h.db_path).unwrap();
    assert!(db2.session_cruise(&id).unwrap());
    let row = db2.cruise_chain(&id).unwrap().expect("chain row persisted");
    assert_eq!(row.state, "paused");
    assert_eq!(row.stop_code.as_deref(), Some("cancelled"));
    let status = h.state.cruise_status(&id);
    assert_eq!(status.phase, "paused");

    // Turning off ends the mode and drops the chain outcome.
    let (st, body) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"action":"off"}"#)
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "off");
    assert_eq!(body["enabled"], false);
    assert!(body["last_outcome"].is_null());
    assert!(!h.state.db.session_cruise(&id).unwrap());
    assert!(h.state.db.cruise_chain(&id).unwrap().is_none());

    // Resume requires the mode on: an off conversation gets a readable 409.
    let (st, body) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"action":"resume"}"#)
        .await;
    assert_eq!(st, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"], "cruise_off");
    assert!(!h.state.db.session_cruise(&id).unwrap());

    // An unknown action is a readable 400.
    let (st, body) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"action":"swim"}"#)
        .await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
}

/// v5.3.1: resume starts a fresh automatic round and announces it.
#[tokio::test]
async fn resume_starts_round_one_and_announces_it() {
    let _guard = SERIAL.lock().await;
    let mut h = harness("resume");
    let id = h.session();

    let (st, _b) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"action":"on"}"#)
        .await;
    assert_eq!(st, StatusCode::OK);
    let mut rx = h.state.event_tx.subscribe();

    let (st, body) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"action":"resume"}"#)
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "cruising");
    assert_eq!(body["round"], 1);
    assert_eq!(body["enabled"], true);

    let saw = wait_continued(&mut rx, 5_000).await;
    assert_eq!(saw, Some(1), "resume must announce round 1");
    let cmd = tokio::time::timeout(std::time::Duration::from_secs(2), h.command_rx.recv())
        .await
        .expect("resume must send a Chat command")
        .expect("command channel open");
    match cmd {
        AgentCommand::Chat { input, session_id, .. } => {
            assert_eq!(input, close_core::cruise::CRUISE_CONTINUE_PROMPT);
            assert_eq!(session_id, id);
        }
        other => panic!("expected a Chat command, got {other:?}"),
    }

    let (st, body) = h.get_json(&format!("/api/sessions/{id}/cruise")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["state"], "cruising");
    assert_eq!(body["round"], 1);

    // Turning off drops the chain and the queued continuation is ignored.
    let (st, body) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"action":"off"}"#)
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "off");
}

/// v5.3.1: a chain that was running when the process died is recovered as
/// paused with an "interrupted" reason - never resumed in a loop.
#[tokio::test]
async fn a_running_chain_is_downgraded_to_paused_after_restart() {
    let _guard = SERIAL.lock().await;
    let h = harness("restart");
    let id = h.session();
    let (st, _b) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"action":"on"}"#)
        .await;
    assert_eq!(st, StatusCode::OK);
    let (st, body) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"action":"resume"}"#)
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "cruising");

    // Simulate a restart: a brand-new state on the same database file runs
    // the constructor recovery.
    let db = close_gui::db::Db::open_at(&h.db_path).unwrap();
    let (event_tx, _ev) = broadcast::channel::<AgentEvent>(8);
    let (command_tx, _cr) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = close_gui::state::generate_api_token();
    let state2 = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let app2 = router(state2.clone());
    let resp = app2
        .oneshot(
            Request::builder()
                .uri(format!("/api/sessions/{id}/cruise"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["enabled"], true, "the mode survived the restart");
    assert_eq!(body["state"], "paused", "a dead running chain comes back paused");
    assert_eq!(body["last_outcome"]["code"], "interrupted");
    let msg = body["last_outcome"]["message"].as_str().unwrap_or("");
    assert!(msg.contains("previous session ended"), "recovery note: {msg}");
}

// ---------------------------------------------------------------------------
// Real runtime + scripted model
// ---------------------------------------------------------------------------

fn last_user_text(req: &ChatRequest) -> String {
    req.messages
        .iter()
        .rev()
        .find(|m| matches!(m.role, close_core::provider::Role::User))
        .map(|m| m.content.clone())
        .unwrap_or_default()
}

fn runtime_harness(tag: &str, provider: impl ModelProvider + 'static) -> Harness {
    let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let home = std::env::temp_dir().join(format!("close_v531_ux_runtime_home_{tag}"));
    let _ = std::fs::create_dir_all(&home);
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let mut cfg = close_core::config::Config::default();
    cfg.providers.clear();
    cfg.model = None;
    cfg.profiles.clear();
    cfg.tools.sandbox = "workspace".into();
    cfg.tools.intercept = "smart".into();
    cfg.tools.approval_timeout_secs = 5;
    cfg.save(&home.join("config.toml")).unwrap();
    let data = std::env::temp_dir().join("close_v531_ux_runtime_data");
    let _ = std::fs::create_dir_all(&data);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    let dir = std::env::temp_dir().join(format!(
        "close_v531_ux_runtime_db_{tag}_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let db_path = dir.join("test.db");
    let db = close_gui::db::Db::open_at(&db_path).unwrap();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));

    let reg = ProviderRegistry::new();
    let pid = provider.id().to_string();
    reg.register(provider);
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let t = tools.write();
        t.register(FnTool::new(
            ToolSpec {
                name: "todo_write".into(),
                description: "Track the task list".into(),
                parameters: serde_json::json!({
                    "type": "object",
                    "properties": {"items": {"type": "array"}}
                }),
            },
            |_| Ok("ok".to_string()),
        ));
    }
    spawn_runtime_with_providers(state.clone(), command_rx, (Arc::new(reg), pid), tools);
    let app = router(state.clone());
    Harness {
        state,
        app,
        token,
        command_rx: tokio::sync::mpsc::unbounded_channel().1,
        db_path,
    }
}

impl Harness {
    async fn chat(&self, sid: &str, text: &str) -> (StatusCode, serde_json::Value) {
        self.post(
            "/api/chat",
            &format!(r#"{{"input":"{text}","session_id":"{sid}","mode":"do"}}"#),
        )
        .await
    }
}

async fn wait_continued(rx: &mut broadcast::Receiver<AgentEvent>, timeout_ms: u64) -> Option<u32> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(AgentEvent::CruiseContinued { round, .. })) => return Some(round),
            Ok(Ok(_)) => continue,
            _ => return None,
        }
    }
}

async fn wait_completed(rx: &mut broadcast::Receiver<AgentEvent>, timeout_ms: u64) -> Option<u32> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(AgentEvent::CruiseCompleted { round, .. })) => return Some(round),
            Ok(Ok(_)) => continue,
            _ => return None,
        }
    }
}

async fn wait_paused(
    rx: &mut broadcast::Receiver<AgentEvent>,
    code: &str,
    timeout_ms: u64,
) -> Option<(u32, Option<String>)> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(AgentEvent::CruiseStateChanged {
                phase,
                reason,
                reason_code,
                round,
                enabled,
                ..
            })) if phase == "paused" && reason_code.as_deref() == Some(code) => {
                let _ = enabled;
                return Some((round, reason));
            }
            Ok(Ok(_)) => continue,
            _ => return None,
        }
    }
}

async fn wait_flag(flag: &AtomicBool, timeout_ms: u64) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    while std::time::Instant::now() < deadline {
        if flag.load(Ordering::SeqCst) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    flag.load(Ordering::SeqCst)
}

async fn wait_settled(h: &Harness, timeout_ms: u64) -> String {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    loop {
        let status = h.state.snapshot_clone().status;
        if matches!(status.as_str(), "completed" | "cancelled" | "failed" | "idle") {
            return status;
        }
        if std::time::Instant::now() >= deadline {
            return status;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

async fn wait_phase(h: &Harness, sid: &str, phase: &str, timeout_ms: u64) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    while std::time::Instant::now() < deadline {
        if h.state.cruise_status(sid).phase == phase {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    h.state.cruise_status(sid).phase == phase
}

/// Answers with an empty reply (Unanswered) until Cruise sends the neutral
/// Continue prompt, then closes the task with [DONE].
struct RelayThenDone {
    calls: Arc<AtomicUsize>,
}

impl ModelProvider for RelayThenDone {
    fn id(&self) -> &str {
        "relay-done"
    }
    fn model(&self) -> &str {
        "relay-done-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if last_user_text(&req) == close_core::cruise::CRUISE_CONTINUE_PROMPT {
            Ok(ChatResponse::text("all done\n[DONE]"))
        } else {
            // Empty reply = Unanswered, the only ending Cruise relays.
            Ok(ChatResponse::text(""))
        }
    }
}

/// Parks the automatic round (the one opened by "Continue") until released.
struct GatedContinue {
    calls: Arc<AtomicUsize>,
    entered: Arc<AtomicBool>,
    gate: Arc<(Mutex<bool>, Condvar)>,
}

impl ModelProvider for GatedContinue {
    fn id(&self) -> &str {
        "gated"
    }
    fn model(&self) -> &str {
        "gated-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if last_user_text(&req) != close_core::cruise::CRUISE_CONTINUE_PROMPT {
            return Ok(ChatResponse::text(""));
        }
        self.entered.store(true, Ordering::SeqCst);
        let (lock, cv) = &*self.gate;
        let guard = cv
            .wait_timeout_while(
                lock.lock().unwrap(),
                std::time::Duration::from_secs(20),
                |released| !*released,
            )
            .unwrap()
            .0;
        drop(guard);
        Ok(ChatResponse::text("all done\n[DONE]"))
    }
}

/// Hands control back with a question: Cruise must pause and wait for the user.
struct QuestionModel;

impl ModelProvider for QuestionModel {
    fn id(&self) -> &str {
        "question"
    }
    fn model(&self) -> &str {
        "question-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        Ok(ChatResponse::text(
            "I need one decision from you: which output folder should I use?",
        ))
    }
}

/// Declares a blocker with the existing marker: Cruise pauses, stays on.
struct BlockedModel;

impl ModelProvider for BlockedModel {
    fn id(&self) -> &str {
        "blocked"
    }
    fn model(&self) -> &str {
        "blocked-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        Ok(ChatResponse::text(
            "I need the production API key from you before I can continue.\n[BLOCKED]",
        ))
    }
}

/// Never makes progress until `finish` flips; then closes with [DONE].
struct ResumableModel {
    finish: Arc<AtomicBool>,
}

impl ModelProvider for ResumableModel {
    fn id(&self) -> &str {
        "resumable"
    }
    fn model(&self) -> &str {
        "resumable-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        if self.finish.load(Ordering::SeqCst) {
            Ok(ChatResponse::text("finished\n[DONE]"))
        } else {
            Ok(ChatResponse::text(""))
        }
    }
}

/// A relay round continues once, the next round completes, and the REST view
/// is back to "on" with the completed outcome recorded.
#[tokio::test]
async fn a_relay_round_continues_to_a_done_round_and_completes() {
    let _serial = SERIAL.lock().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let h = runtime_harness(
        "relay_done",
        RelayThenDone {
            calls: calls.clone(),
        },
    );
    let sid = h.session();
    let (st, _b) = h
        .post(&format!("/api/sessions/{sid}/cruise"), r#"{"action":"on"}"#)
        .await;
    assert_eq!(st, StatusCode::OK);
    let mut rx = h.state.event_tx.subscribe();
    let (st, body) = h.chat(&sid, "write the chapter").await;
    assert_eq!(st, StatusCode::OK, "{body}");

    assert_eq!(wait_continued(&mut rx, 30_000).await, Some(1));
    assert_eq!(
        wait_completed(&mut rx, 30_000).await,
        Some(1),
        "the round answered with [DONE] must complete the chain"
    );
    let status = wait_settled(&h, 30_000).await;
    assert_eq!(status, "completed");
    assert!(h.state.db.session_cruise(&sid).unwrap());
    let (st, body) = h.get_json(&format!("/api/sessions/{sid}/cruise")).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "on", "completed is not cruising");
    assert_eq!(body["round"], 0);
    assert_eq!(body["last_round"], 1);
    assert_eq!(body["last_outcome"]["code"], "completed");
    assert!(body["tokens_used"].as_u64().unwrap_or(0) > 0);
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert_eq!(
        wait_continued(&mut rx, 150).await,
        None,
        "no extra round may start after completion"
    );
    let rows = h.state.db.list_messages(&sid).unwrap();
    assert!(rows.iter().any(|m| {
        m.role == "user" && m.content == close_core::cruise::CRUISE_CONTINUE_PROMPT
    }));
}

/// While the automatic round is parked inside the model, the REST view
/// reports "cruising" with the round number and usage; the page renders the
/// progress line from exactly these fields.
#[tokio::test]
async fn the_rest_view_reports_cruising_round_while_the_next_round_runs() {
    let _serial = SERIAL.lock().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(AtomicBool::new(false));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let h = runtime_harness(
        "cruising",
        GatedContinue {
            calls: calls.clone(),
            entered: entered.clone(),
            gate: gate.clone(),
        },
    );
    let sid = h.session();
    let (st, _b) = h
        .post(&format!("/api/sessions/{sid}/cruise"), r#"{"action":"on"}"#)
        .await;
    assert_eq!(st, StatusCode::OK);
    let mut rx = h.state.event_tx.subscribe();
    let (st, body) = h.chat(&sid, "build the report").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(wait_continued(&mut rx, 30_000).await, Some(1));
    assert!(
        wait_flag(&entered, 20_000).await,
        "the continuation round must reach the model"
    );
    let (st, body) = h.get_json(&format!("/api/sessions/{sid}/cruise")).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "cruising");
    assert_eq!(body["round"], 1);
    assert_eq!(body["enabled"], true);
    assert!(body["last_outcome"].is_null());

    *(gate.0.lock().unwrap()) = true;
    gate.1.notify_all();
    assert_eq!(wait_completed(&mut rx, 30_000).await, Some(1));
    let status = wait_settled(&h, 30_000).await;
    assert_eq!(status, "completed");
    let st = h.state.cruise_status(&sid);
    assert_eq!(st.phase, "on");
    assert_eq!(st.last.map(|l| l.code), Some("completed".to_string()));
}

/// A model that ends its turn with a question pauses Cruise (keeps the mode
/// on) instead of being forced into another round.
#[tokio::test]
async fn a_model_question_pauses_cruise_and_waits_for_the_user() {
    let _serial = SERIAL.lock().await;
    let h = runtime_harness("question", QuestionModel);
    let sid = h.session();
    let (st, _b) = h
        .post(&format!("/api/sessions/{sid}/cruise"), r#"{"action":"on"}"#)
        .await;
    assert_eq!(st, StatusCode::OK);
    let mut rx = h.state.event_tx.subscribe();
    let (st, body) = h.chat(&sid, "set up the export").await;
    assert_eq!(st, StatusCode::OK, "{body}");

    let (round, reason) = wait_paused(&mut rx, "awaiting_user", 45_000)
        .await
        .expect("a question must pause the chain and wait for the user");
    assert_eq!(round, 0);
    assert!(
        reason.as_deref().unwrap_or("").contains("waiting for you"),
        "pause note: {reason:?}"
    );
    let status = wait_settled(&h, 20_000).await;
    assert!(
        matches!(status.as_str(), "completed" | "idle" | "cancelled"),
        "the turn must settle: {status}"
    );
    assert!(h.state.db.session_cruise(&sid).unwrap(), "Cruise stays on");
    let st_now = h.state.cruise_status(&sid);
    assert_eq!(st_now.phase, "paused");
    assert_eq!(st_now.last.unwrap().code, "awaiting_user");
    assert_eq!(
        wait_continued(&mut rx, 600).await,
        None,
        "a handback must not be followed by an automatic round"
    );
    let (st, body) = h.get_json(&format!("/api/sessions/{sid}/cruise")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["state"], "paused");
    assert_eq!(body["last_outcome"]["code"], "awaiting_user");
}

/// A model that declares [BLOCKED] pauses the chain (Cruise stays on) instead
/// of switching the user's mode off.
#[tokio::test]
async fn a_blocked_reply_pauses_cruise_instead_of_turning_it_off() {
    let _serial = SERIAL.lock().await;
    let h = runtime_harness("blocked", BlockedModel);
    let sid = h.session();
    let (st, _b) = h
        .post(&format!("/api/sessions/{sid}/cruise"), r#"{"action":"on"}"#)
        .await;
    assert_eq!(st, StatusCode::OK);
    let mut rx = h.state.event_tx.subscribe();
    let (st, body) = h.chat(&sid, "deploy it").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (_, reason) = wait_paused(&mut rx, "blocked", 45_000)
        .await
        .expect("[BLOCKED] must pause the chain with the core blocked code");
    assert!(reason.as_deref().unwrap_or("").contains("blocked"));
    let status = wait_settled(&h, 20_000).await;
    assert!(matches!(status.as_str(), "completed" | "idle" | "cancelled"));
    assert!(h.state.db.session_cruise(&sid).unwrap());
    assert_eq!(h.state.cruise_status(&sid).phase, "paused");
}

/// A guardrail pause is resumable: one POST starts round 1 again, and the
/// resumed chain completes when the model closes the task.
#[tokio::test]
async fn a_guardrail_pause_is_resumable_and_the_resumed_chain_completes() {
    let _serial = SERIAL.lock().await;
    let finish = Arc::new(AtomicBool::new(false));
    let h = runtime_harness(
        "resume_e2e",
        ResumableModel {
            finish: finish.clone(),
        },
    );
    let sid = h.session();
    let (st, _b) = h
        .post(&format!("/api/sessions/{sid}/cruise"), r#"{"action":"on"}"#)
        .await;
    assert_eq!(st, StatusCode::OK);
    let mut rx = h.state.event_tx.subscribe();
    let (st, body) = h.chat(&sid, "long task").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (_, reason) = wait_paused(&mut rx, "no_progress", 45_000)
        .await
        .expect("three no-progress rounds must pause the chain");
    assert!(reason.unwrap_or_default().contains("no progress"));
    assert!(wait_phase(&h, &sid, "paused", 10_000).await);
    let _ = wait_settled(&h, 20_000).await;

    finish.store(true, Ordering::SeqCst);
    let mut rx2 = h.state.event_tx.subscribe();
    let (st, body) = h
        .post(&format!("/api/sessions/{sid}/cruise"), r#"{"action":"resume"}"#)
        .await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(body["state"], "cruising");
    assert_eq!(body["round"], 1);
    assert_eq!(body["last_outcome"], serde_json::Value::Null);
    // The resumed chain's round number restarts at 1.
    let r = wait_continued(&mut rx2, 10_000).await;
    assert_eq!(r, Some(1), "resume announces round 1 again");
    // The resumed round is not counted against the automatic-round quota.
    assert_eq!(wait_completed(&mut rx2, 30_000).await, Some(0));
    let status = wait_settled(&h, 30_000).await;
    assert_eq!(status, "completed");
    let st_now = h.state.cruise_status(&sid);
    assert_eq!(st_now.phase, "on");
    assert_eq!(st_now.last.unwrap().code, "completed");
    assert!(h.state.db.session_cruise(&sid).unwrap());
}

/// Stopping one running conversation does not disturb another conversation's
/// armed Cruise mode.
#[tokio::test]
async fn a_global_stop_pauses_running_chains_and_leaves_armed_ones_alone() {
    let _serial = SERIAL.lock().await;
    let entered = Arc::new(AtomicBool::new(false));
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let h = runtime_harness(
        "global_stop",
        GatedContinue {
            calls: Arc::new(AtomicUsize::new(0)),
            entered: entered.clone(),
            gate: gate.clone(),
        },
    );
    let a = h.session();
    let b = h.session();
    for sid in [&a, &b] {
        let (st, _b) = h
            .post(&format!("/api/sessions/{sid}/cruise"), r#"{"action":"on"}"#)
            .await;
        assert_eq!(st, StatusCode::OK);
    }
    let mut rx = h.state.event_tx.subscribe();
    let (st, body) = h.chat(&a, "work on A").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(wait_continued(&mut rx, 30_000).await, Some(1));
    assert!(wait_flag(&entered, 20_000).await);

    // Global Stop while session A's automatic round runs.
    let (st, body) = h.post("/api/cancel", "{}").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert!(
        wait_phase(&h, &a, "paused", 10_000).await,
        "the running chain must pause"
    );
    let st_b = h.state.cruise_status(&b);
    assert_eq!(st_b.phase, "on", "the other conversation stays armed");
    assert!(st_b.last.is_none());

    *(gate.0.lock().unwrap()) = true;
    gate.1.notify_all();
    let _ = wait_settled(&h, 20_000).await;
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert_eq!(
        h.state.cruise_status(&a).phase,
        "paused",
        "no automatic round may follow the stop"
    );
}

/// v5.3.1: the GUI wraps core decide_round directly: a per-turn timeout
/// without progress pauses with the core time_limit code after accounting
/// tokens and elapsed time; a timeout WITH progress continues in a new round;
/// and the configured max_rounds ceiling pauses with max_continuations.
#[tokio::test]
async fn decide_round_records_time_limit_progress_and_configured_round_limit() {
    let _guard = SERIAL.lock().await;
    let h = harness("round_policy");
    let id = h.session();
    h.state.cruise_enable(&id);
    let limits = close_core::cruise::CruiseLimits::default();

    // Time limit, no observable progress (even with tool calls counted).
    let stalled = close_core::cruise::CruiseRoundFacts {
        ending: close_core::cruise::RoundEnding::TimeLimit,
        pending_work: false,
        tool_calls: 2,
        files_changed: 0,
        commands_run: 0,
        tokens: 100,
        duration_ms: 2500,
        progress: false,
    };
    let r = h.state.cruise_decide_round(&id, &limits, &stalled);
    assert_eq!(r.state, close_core::cruise::CruiseChainState::Paused);
    assert_eq!(r.stop_reason, Some(close_core::cruise::CruiseStopReason::TimeLimit));
    assert!(r.note.contains("time limit"), "note: {}", r.note);
    let st = h.state.cruise_status(&id);
    assert_eq!(st.phase, "paused");
    let last = st.last.expect("time_limit outcome");
    assert_eq!(last.code, "time_limit");
    assert!(last.message.unwrap_or_default().contains("time limit"));
    assert_eq!(st.tokens_used, 100, "tokens accounted on pause");
    assert_eq!(st.elapsed_secs, 2, "elapsed accounted on pause");

    // Time limit with progress continues; guard starts from a fresh chain.
    h.state.cruise_enable(&id);
    let progressed = close_core::cruise::CruiseRoundFacts {
        ending: close_core::cruise::RoundEnding::TimeLimit,
        pending_work: false,
        tool_calls: 1,
        files_changed: 1,
        commands_run: 0,
        tokens: 50,
        duration_ms: 1500,
        progress: true,
    };
    let r2 = h.state.cruise_decide_round(&id, &limits, &progressed);
    assert!(r2.continues(), "a productive timeout continues: {r2:?}");
    assert_eq!(r2.state, close_core::cruise::CruiseChainState::Running);
    assert_eq!(r2.decision, close_core::cruise::CruiseDecision::Continue { round: 1 });
    let st2 = h.state.cruise_status(&id);
    assert_eq!(st2.phase, "cruising");
    assert_eq!(st2.round, 1);
    assert_eq!(st2.tokens_used, 50);
    assert_eq!(st2.elapsed_secs, 1);

    // Configured ceiling: max_rounds = 2 with progress clears stalls, so the
    // third unanswered round pauses with max_continuations naming the limit.
    h.state.cruise_enable(&id);
    let tight = close_core::cruise::CruiseLimits {
        max_rounds: 2,
        max_stalls: 3,
        token_budget: 0,
    };
    let mut facts = close_core::cruise::CruiseRoundFacts {
        ending: close_core::cruise::RoundEnding::Unanswered,
        pending_work: false,
        tool_calls: 1,
        files_changed: 0,
        commands_run: 1,
        tokens: 1,
        duration_ms: 10,
        progress: true,
    };
    for expected in [1u32, 2u32] {
        let rr = h.state.cruise_decide_round(&id, &tight, &facts);
        assert_eq!(
            rr.decision,
            close_core::cruise::CruiseDecision::Continue { round: expected },
            "{rr:?}"
        );
    }
    facts.progress = true;
    let rr = h.state.cruise_decide_round(&id, &tight, &facts);
    assert_eq!(
        rr.stop_reason,
        Some(close_core::cruise::CruiseStopReason::MaxContinuations)
    );
    assert_eq!(rr.state, close_core::cruise::CruiseChainState::Paused);
    assert!(
        rr.note.contains("2 automatic rounds"),
        "the note names the configured limit: {}",
        rr.note
    );
    let st3 = h.state.cruise_status(&id);
    assert_eq!(st3.last.expect("round limit outcome").code, "max_continuations");
    assert_eq!(st3.phase, "paused");
}

/// v5.3.1: the REST limits come from the same [tools] cruise_* settings the
/// terminal reads (default 200 / 3 / 5,000,000; configured values win).
#[tokio::test]
async fn rest_limits_follow_the_configured_cruise_guardrails() {
    let _guard = SERIAL.lock().await;
    let h = harness("limits");
    let id = h.session();
    let (_, body) = h.get_json(&format!("/api/sessions/{id}/cruise")).await;
    assert_eq!(body["limits"]["max_rounds"], 200);
    assert_eq!(body["limits"]["max_stalls"], 3);
    assert_eq!(body["limits"]["token_budget"], 5_000_000u64);

    let home = std::env::temp_dir().join("close_v531_ux_home_limits");
    let mut cfg = close_core::config::Config::default();
    cfg.tools.cruise_max_rounds = 7;
    cfg.tools.cruise_max_stalls = 2;
    cfg.tools.cruise_token_budget = 12345;
    cfg.save(&home.join("config.toml")).unwrap();
    let (_, body) = h.get_json(&format!("/api/sessions/{id}/cruise")).await;
    assert_eq!(body["limits"]["max_rounds"], 7, "{body}");
    assert_eq!(body["limits"]["max_stalls"], 2, "{body}");
    assert_eq!(body["limits"]["token_budget"], 12345, "{body}");
    assert_eq!(body["limits"]["max_continuations"], 7, "alias kept for one release");
}

/// A visible reply that is not a question still hands control back: the core
/// classifier returns AwaitingUser and the chain pauses without a Continue.
struct VisibleReplyModel;

impl ModelProvider for VisibleReplyModel {
    fn id(&self) -> &str {
        "visible-reply"
    }
    fn model(&self) -> &str {
        "visible-reply-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        Ok(ChatResponse::text("I drafted the outline and stopped here."))
    }
}

#[tokio::test]
async fn a_visible_reply_without_a_question_pauses_and_never_continues() {
    let _serial = SERIAL.lock().await;
    let h = runtime_harness("visible_reply", VisibleReplyModel);
    let sid = h.session();
    let (st, _b) = h
        .post(&format!("/api/sessions/{sid}/cruise"), r#"{"action":"on"}"#)
        .await;
    assert_eq!(st, StatusCode::OK);
    let mut rx = h.state.event_tx.subscribe();
    let (st, body) = h.chat(&sid, "write the outline").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (_, reason) = wait_paused(&mut rx, "awaiting_user", 30_000)
        .await
        .expect("a visible reply pauses the chain and waits for the user");
    assert!(
        reason.as_deref().unwrap_or("").contains("waiting for you"),
        "pause note: {reason:?}"
    );
    let _ = wait_settled(&h, 20_000).await;
    assert!(h.state.db.session_cruise(&sid).unwrap());
    assert_eq!(h.state.cruise_status(&sid).phase, "paused");
    assert_eq!(wait_continued(&mut rx, 600).await, None);
}

/// An endless empty reply: Unanswered and no progress, so guardrails decide.
struct EmptyModel;

impl ModelProvider for EmptyModel {
    fn id(&self) -> &str {
        "empty"
    }
    fn model(&self) -> &str {
        "empty-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        Ok(ChatResponse::text(""))
    }
}

/// The runtime reads the configured guardrails: with cruise_max_rounds = 1 an
/// endless Unanswered relay pauses with max_continuations naming that limit.
#[tokio::test]
async fn runtime_cruise_guardrails_follow_the_tools_config() {
    let _serial = SERIAL.lock().await;
    let h = runtime_harness("limits_run", EmptyModel);
    // Overwrite this runtime's isolated config with a tight round limit.
    let home = std::env::temp_dir().join("close_v531_ux_runtime_home_limits_run");
    let mut cfg = close_core::config::Config::default();
    cfg.providers.clear();
    cfg.model = None;
    cfg.profiles.clear();
    cfg.tools.sandbox = "workspace".into();
    cfg.tools.intercept = "smart".into();
    cfg.tools.approval_timeout_secs = 5;
    cfg.tools.cruise_max_rounds = 1;
    cfg.save(&home.join("config.toml")).unwrap();

    let sid = h.session();
    let (st, _b) = h
        .post(&format!("/api/sessions/{sid}/cruise"), r#"{"action":"on"}"#)
        .await;
    assert_eq!(st, StatusCode::OK);
    let mut rx = h.state.event_tx.subscribe();
    let (st, body) = h.chat(&sid, "endless work").await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let (_, reason) = wait_paused(&mut rx, "max_continuations", 30_000)
        .await
        .expect("the configured max_rounds = 1 must pause the chain");
    let reason = reason.unwrap_or_default();
    assert!(
        reason.contains("1 automatic rounds"),
        "the note names the configured limit: {reason}"
    );
    let (st, body) = h.get_json(&format!("/api/sessions/{sid}/cruise")).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(body["limits"]["max_rounds"], 1, "{body}");
    assert_eq!(body["state"], "paused");
    assert_eq!(body["last_outcome"]["code"], "max_continuations");
    assert_eq!(body["last_round"], 1, "one automatic continuation ran");
    let _ = wait_settled(&h, 20_000).await;
}
