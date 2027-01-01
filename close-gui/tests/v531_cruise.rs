//! v5.3.1 - Cruise Mode in the desktop runtime.
//!
//! The mode is a runtime switch on the conversation, not a prompt:
//!
//! 1. `GET /api/sessions/{id}/cruise` reports the state and the guardrail
//!    numbers the UI explains;
//! 2. `POST` switches it, and the state is written to the session row, so it
//!    survives a restart and follows the conversation;
//! 3. a bad body is a readable 400, an unknown conversation a 404;
//! 4. Stop is the gesture that switches it off, so no automatic round can
//!    follow a stop;
//! 5. every switch is announced on the event stream, so every window syncs.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Harness {
    state: Arc<ServerState>,
    app: axum::Router,
    token: String,
    events: broadcast::Receiver<AgentEvent>,
    db_path: std::path::PathBuf,
    /// Kept alive so a command sent over the REST route (the stop gesture)
    /// finds its receiver: without it every send fails and cancel answers 503.
    #[allow(dead_code)]
    command_rx: tokio::sync::mpsc::UnboundedReceiver<AgentCommand>,
}

fn harness(tag: &str) -> Harness {
    let home = std::env::temp_dir().join(format!("close_v531_cruise_home_{tag}"));
    let _ = std::fs::create_dir_all(&home);
    let _ = std::fs::remove_file(home.join("config.toml"));
    std::env::set_var("CLOSE_CODE_HOME", &home);
    let (event_tx, events) = broadcast::channel::<AgentEvent>(16);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = std::env::temp_dir().join(format!("close_v531_cruise_db_{tag}_{}", std::process::id()));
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
        events,
        db_path,
        command_rx,
    }
}

impl Harness {
    fn session(&self) -> String {
        let id = format!("cruise-session-{}", uuid::Uuid::new_v4());
        self.state
            .db
            .create_session(&id, "cruise", "2026-01-01T00:00:00Z")
            .expect("session row");
        id
    }

    async fn get(&self, uri: &str) -> (StatusCode, serde_json::Value) {
        let resp = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("authorization", format!("Bearer {}", self.token))
                    .body(Body::empty())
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

    async fn post(&self, uri: &str, body: &str) -> (StatusCode, serde_json::Value) {
        let resp = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {}", self.token))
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
}

/// v5.3.1: the state is read and written over the REST route, and it lands on
/// the session row - so a restart keeps the mode.
#[tokio::test]
async fn the_cruise_state_is_read_written_and_persisted() {
    let _guard = SERIAL.lock().await;
    let h = harness("persist");
    let id = h.session();

    // A fresh conversation starts with Cruise off.
    let (status, body) = h.get(&format!("/api/sessions/{id}/cruise")).await;
    assert_eq!(status, StatusCode::OK, "GET cruise: {body}");
    assert_eq!(body["enabled"], false, "Cruise starts off: {body}");
    let limits = &body["limits"];
    assert_eq!(
        limits["max_continuations"],
        close_core::cruise::CRUISE_MAX_CONTINUATIONS
    );
    assert_eq!(limits["max_stalls"], close_core::cruise::CRUISE_MAX_STALLS);
    assert_eq!(
        limits["token_budget"],
        close_core::cruise::CRUISE_TOKEN_BUDGET
    );
    assert_eq!(
        limits["continue_prompt"],
        close_core::cruise::CRUISE_CONTINUE_PROMPT
    );

    // Switching it on is written down.
    let (status, body) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"enabled":true}"#)
        .await;
    assert_eq!(status, StatusCode::OK, "POST cruise: {body}");
    assert_eq!(body["enabled"], true, "the answer reports the new state");
    assert!(
        h.state.db.session_cruise(&id).unwrap(),
        "the session row carries the state"
    );

    // The state survives a restart: a fresh handle on the same file reads it.
    let db = close_gui::db::Db::open_at(&h.db_path).unwrap();
    assert!(
        db.session_cruise(&id).unwrap(),
        "the state is on disk, not only in memory"
    );

    // And it can be switched off again.
    let (status, body) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"enabled":false}"#)
        .await;
    assert_eq!(status, StatusCode::OK, "POST cruise off: {body}");
    assert_eq!(body["enabled"], false);
    assert!(!h.state.db.session_cruise(&id).unwrap());
}

/// v5.3.1: a bad body is a readable 400 and an unknown conversation a 404.
/// Neither leaves a half-written state behind.
#[tokio::test]
async fn the_cruise_route_refuses_a_bad_body_and_an_unknown_conversation() {
    let _guard = SERIAL.lock().await;
    let h = harness("bad");
    let id = h.session();

    let (status, body) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"enabled":"yes"}"#)
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        !h.state.db.session_cruise(&id).unwrap(),
        "a refused request changes nothing"
    );

    let (status, _body) = h.get("/api/sessions/no-such-session/cruise").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _body) = h
        .post("/api/sessions/no-such-session/cruise", r#"{"enabled":true}"#)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// v5.3.1: a Stop gesture on an idle armed conversation has no live round to
/// pause, so Cruise stays on. (A live round pauses instead of switching off;
/// that path is pinned by the runtime tests below.)
#[tokio::test]
async fn stopping_an_idle_conversation_keeps_cruise_armed() {
    let _guard = SERIAL.lock().await;
    let h = harness("stop");
    let id = h.session();

    let (status, _body) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"enabled":true}"#)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(h.state.db.session_cruise(&id).unwrap());

    let (status, _body) = h.post(&format!("/api/sessions/{id}/cancel"), "{}").await;
    assert_eq!(status, StatusCode::OK, "the stop gesture answers");
    assert!(
        h.state.db.session_cruise(&id).unwrap(),
        "there was no live round to pause, so the armed mode stays on"
    );
}

/// v5.3.1: the desktop page really ships the Cruise switch. The front end is
/// embedded with include_str!, so a script that exists on disk but is missing
/// from the asset table is a 404 and the button would do nothing.
#[tokio::test]
async fn the_desktop_page_ships_the_cruise_switch() {
    let _guard = SERIAL.lock().await;
    let h = harness("assets");

    let page = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/")
                .header("authorization", format!("Bearer {}", h.token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let html =
        String::from_utf8_lossy(&page.into_body().collect().await.unwrap().to_bytes()).to_string();
    assert!(
        html.contains("id=\"cruise-btn\""),
        "the Cruise switch sits beside the Send button"
    );
    assert!(
        html.contains("src=\"cruise.js\""),
        "the page loads cruise.js"
    );

    let js = h
        .app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/cruise.js")
                .header("authorization", format!("Bearer {}", h.token))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(js.status(), StatusCode::OK, "cruise.js must be served, not 404");
    let ctype = js
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    assert!(ctype.contains("javascript"), "content type: {ctype}");
    let body =
        String::from_utf8_lossy(&js.into_body().collect().await.unwrap().to_bytes()).to_string();
    assert!(
        body.contains("window.CruiseMode"),
        "the served script defines the Cruise control the shell calls"
    );
    assert!(
        body.contains("/cruise"),
        "the script talks to the Cruise route"
    );
}

/// v5.3.1: every switch is announced, so every window shows the same state.
#[tokio::test]
async fn a_cruise_switch_is_announced_on_the_event_stream() {
    let _guard = SERIAL.lock().await;
    let mut h = harness("events");
    let id = h.session();

    let (status, _body) = h
        .post(&format!("/api/sessions/{id}/cruise"), r#"{"enabled":true}"#)
        .await;
    assert_eq!(status, StatusCode::OK);

    let mut saw_on = false;
    for _ in 0..8 {
        match h.events.recv().await {
            Ok(AgentEvent::CruiseStateChanged {
                session_id,
                enabled,
                ..
            }) => {
                assert_eq!(session_id, id);
                if enabled {
                    saw_on = true;
                    break;
                }
            }
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    assert!(saw_on, "the switch is announced to every window");
}

// ---------------------------------------------------------------------------
// v5.3.1: Cruise Mode driven through the REAL runtime worker.
//
// The tests above cover the REST switch. The tests below run the actual
// runtime (spawn_runtime_with_providers) with a scripted model, so the chain,
// the neutral continuation prompt, the approval flow and the stop gesture are
// exercised exactly as a desktop session runs them.
mod v531_cruise_runtime_e2e {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tokio::sync::broadcast;
    use tower::ServiceExt;

    use close_core::provider::{
        ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
    };
    use close_core::tool::{FnTool, ToolRegistry, ToolSpec};
    use close_gui::events::AgentEvent;
    use close_gui::runtime::spawn_runtime_with_providers;
    use close_gui::server::router;
    use close_gui::state::{AgentCommand, ServerState};

    use super::SERIAL;

    /// A scripted model that writes an open checklist item, ends the round,
    /// then - only when Cruise continues the chain with the neutral prompt -
    /// closes the item and ends the task.
    struct ChainProvider {
        calls: Arc<AtomicUsize>,
    }

    fn todo_call(id: &str, status: &str) -> ChatResponse {
        ChatResponse {
            content: String::new(),
            tool_calls: vec![ModelToolCall {
                id: id.into(),
                name: "todo_write".into(),
                arguments: serde_json::json!({
                    "items": [{"content": "write the chapter", "status": status}]
                }),
                signature: None,
            }],
            usage: None,
            stop_reason: None,
        }
    }

    impl ModelProvider for ChainProvider {
        fn id(&self) -> &str {
            "chain"
        }
        fn model(&self) -> &str {
            "chain-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            match n {
                0 => Ok(todo_call("t1", "pending")),
                // The marker must sit ALONE on the final line: that is the
                // completion verdict the runtime anchors on.
                1 => Ok(ChatResponse::text("first round finished\n[DONE]")),
                2 => Ok(todo_call("t2", "completed")),
                _ => Ok(ChatResponse::text("all done\n[DONE]")),
            }
        }
    }

    /// A scripted model that parks INSIDE the round until the test releases it,
    /// so the stop gesture lands while a turn is really running.
    struct GateProvider {
        calls: Arc<AtomicUsize>,
        gate: Arc<(Mutex<bool>, Condvar)>,
    }

    impl ModelProvider for GateProvider {
        fn id(&self) -> &str {
            "gate"
        }
        fn model(&self) -> &str {
            "gate-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let (lock, cv) = &*self.gate;
            let guard = cv
                .wait_timeout_while(
                    lock.lock().unwrap(),
                    std::time::Duration::from_secs(10),
                    |released| !*released,
                )
                .unwrap()
                .0;
            drop(guard);
            Ok(ChatResponse::text("work finished\n[DONE]"))
        }
    }

    /// A scripted model whose first call is a high-risk python_exec (the
    /// approval flow parks the round), and whose second call finishes the task.
    struct ApprovalProvider {
        calls: Arc<AtomicUsize>,
    }

    impl ModelProvider for ApprovalProvider {
        fn id(&self) -> &str {
            "approval"
        }
        fn model(&self) -> &str {
            "approval-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                Ok(ChatResponse {
                    content: String::new(),
                    tool_calls: vec![ModelToolCall {
                        id: "c1".into(),
                        name: "python_exec".into(),
                        // Delete op -> High risk under balanced -> approval parks.
                        arguments: serde_json::json!({"code": "import os; os.remove('x.txt')"}),
                        signature: None,
                    }],
                    usage: None,
                    stop_reason: None,
                })
            } else {
                Ok(ChatResponse::text("approved work done\n[DONE]"))
            }
        }
    }

    struct RuntimeHarness {
        state: Arc<ServerState>,
        app: axum::Router,
        token: String,
    }

    /// The same isolated environment the confirm-cancel tests use: an empty
    /// config home (no profiles), a forced mock model, an isolated data dir and
    /// a unique database per test.
    fn runtime_harness(tag: &str, provider: impl ModelProvider + 'static) -> RuntimeHarness {
        let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
        let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
        let home = std::env::temp_dir().join("close_v531_cruise_runtime_home");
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
        let data = std::env::temp_dir().join("close_v531_cruise_runtime_data");
        let _ = std::fs::create_dir_all(&data);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
        let dir = std::env::temp_dir().join(format!("close_v531_cruise_runtime_db_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = close_gui::db::Db::open_at(&dir.join("test.db")).unwrap();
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
            t.register(FnTool::new(
                ToolSpec {
                    name: "python_exec".into(),
                    description: "Run python code".into(),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {"code": {"type": "string"}}
                    }),
                },
                |_| Ok("python output: 4".to_string()),
            ));
        }

        spawn_runtime_with_providers(state.clone(), command_rx, (Arc::new(reg), pid), tools);
        let app = router(state.clone());
        RuntimeHarness {
            state,
            app,
            token,
        }
    }

    impl RuntimeHarness {
        fn session(&self, tag: &str) -> String {
            let id = format!("cruise-{tag}-{}", uuid::Uuid::new_v4());
            self.state
                .db
                .create_session(&id, "cruise", "2026-01-01T00:00:00Z")
                .expect("session row");
            id
        }

        async fn post(&self, uri: &str, body: &str) -> (StatusCode, serde_json::Value) {
            let resp = self
                .app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(uri)
                        .header("content-type", "application/json")
                        .header("authorization", format!("Bearer {}", self.token))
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
    }

    async fn post_chat(
        h: &RuntimeHarness,
        sid: &str,
        text: &str,
    ) -> (StatusCode, serde_json::Value) {
        h.post(
            "/api/chat",
            &format!(r#"{{"input":"{text}","session_id":"{sid}","mode":"do"}}"#),
        )
        .await
    }

    async fn wait_for_calls(calls: &AtomicUsize, n: usize, timeout_ms: u64) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
        while std::time::Instant::now() < deadline {
            if calls.load(Ordering::SeqCst) >= n {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        calls.load(Ordering::SeqCst) >= n
    }

    async fn wait_for_settled(h: &RuntimeHarness, timeout_ms: u64) -> String {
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

    async fn saw_cruise_continued(
        rx: &mut broadcast::Receiver<AgentEvent>,
        timeout_ms: u64,
    ) -> Option<u32> {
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

    fn count_continued(rx: &mut broadcast::Receiver<AgentEvent>) -> usize {
        let mut n = 0;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, AgentEvent::CruiseContinued { .. }) {
                n += 1;
            }
        }
        n
    }

    /// v5.3.1: a model that closes its turn with [DONE] is respected even when
    /// an open checklist item is still on the ledger. Stale todo residue never
    /// forces another automatic round; the chain completes and Cruise stays on.
    #[tokio::test]
    async fn a_done_round_completes_even_with_open_todo_items() {
        let _serial = SERIAL.lock().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let h = runtime_harness("chain", ChainProvider { calls: calls.clone() });
        let sid = h.session("chain");

        let (st, body) = h
            .post(&format!("/api/sessions/{sid}/cruise"), r#"{"enabled":true}"#)
            .await;
        assert_eq!(st, StatusCode::OK, "{body}");

        let mut rx = h.state.event_tx.subscribe();
        let (st, body) = post_chat(&h, &sid, "write the chapter").await;
        assert_eq!(st, StatusCode::OK, "{body}");

        // The model wrote an open checklist item and ended with [DONE].
        assert!(
            wait_for_calls(&calls, 2, 30_000).await,
            "both steps of the round must run against the scripted model"
        );
        let status = wait_for_settled(&h, 30_000).await;
        assert_eq!(
            status, "completed",
            "a [DONE] round must settle completed even with an open todo item"
        );
        // No automatic round may follow a Done claim, open todo or not.
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        assert_eq!(
            count_continued(&mut rx),
            0,
            "stale todo residue must not force another round"
        );

        // Completed keeps Cruise enabled as a session mode and records the
        // outcome, so a refreshed window reads "on" + completed.
        assert!(
            h.state.db.session_cruise(&sid).unwrap(),
            "a completed task leaves Cruise on for the next request"
        );
        let st = h.state.cruise_status(&sid);
        assert_eq!(st.phase, "on", "an idle armed mode is not cruising");
        let last = st.last.expect("the completed outcome must be recorded");
        assert_eq!(last.code, "completed");
        // The checklist the model wrote really reached the ledger.
        let rows = h.state.db.list_messages(&sid).unwrap();
        let tool_json: String = rows
            .iter()
            .filter(|m| m.role == "tool")
            .map(|m| serde_json::to_string(&m.tool_calls).unwrap_or_default())
            .collect::<Vec<String>>()
            .join("\n");
        assert!(
            tool_json.contains("todo_write"),
            "the todo_write calls must be persisted: {tool_json}"
        );
    }

    /// The stop gesture lands while a round is really running: the chain
    /// pauses at once (Cruise stays on, resumable), is announced to every
    /// window, and no automatic round may follow the settled turn.
    #[tokio::test]
    async fn stopping_mid_chain_pauses_cruise_and_no_round_follows() {
        let _serial = SERIAL.lock().await;
        let gate = Arc::new((Mutex::new(false), Condvar::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        let provider = GateProvider {
            calls: calls.clone(),
            gate: gate.clone(),
        };
        let h = runtime_harness("stop", provider);
        let sid = h.session("stop");

        let (st, body) = h
            .post(&format!("/api/sessions/{sid}/cruise"), r#"{"enabled":true}"#)
            .await;
        assert_eq!(st, StatusCode::OK, "{body}");

        let mut rx = h.state.event_tx.subscribe();
        let (st, body) = post_chat(&h, &sid, "work on it").await;
        assert_eq!(st, StatusCode::OK, "{body}");

        // The round must be running before the stop lands: wait until the
        // scripted model is parked inside its call.
        assert!(
            wait_for_calls(&calls, 1, 15_000).await,
            "the round must be running before the stop lands"
        );

        // The one-key stop gesture.
        let (st, body) = h.post(&format!("/api/sessions/{sid}/cancel"), "{}").await;
        assert_eq!(st, StatusCode::OK, "{body}");
        let paused = saw_cruise_paused(&mut rx, "cancelled", 10_000)
            .await
            .expect("Stop must pause the Cruise chain and announce it");
        assert_eq!(paused.0, "paused");
        assert!(
            paused.1.as_deref().unwrap_or("").contains("stopped"),
            "the pause note must say the user stopped the run: {paused:?}"
        );
        assert!(
            h.state.db.session_cruise(&sid).unwrap(),
            "Stop keeps Cruise on as a paused, resumable mode"
        );
        let st_now = h.state.cruise_status(&sid);
        assert_eq!(st_now.phase, "paused");
        assert_eq!(
            st_now.last.expect("the pause outcome must be recorded").code,
            "cancelled"
        );

        // Let the parked round settle; nothing may continue it.
        *(gate.0.lock().unwrap()) = true;
        gate.1.notify_all();
        let status = wait_for_settled(&h, 20_000).await;
        assert!(
            matches!(status.as_str(), "completed" | "cancelled" | "idle"),
            "the interrupted round must settle: {status}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(800)).await;
        assert_eq!(
            count_continued(&mut rx),
            0,
            "no automatic round may follow a stop"
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "the interrupted chain must not start another model round"
        );
    }

    /// The approval flow INSIDE a chain: a high-risk call parks the round, the
    /// user approves, the round completes - and the finished task starts no
    /// extra round while leaving Cruise on.
    #[tokio::test]
    async fn an_approved_call_inside_a_cruise_chain_keeps_the_chain_alive() {
        let _serial = SERIAL.lock().await;
        let h = runtime_harness(
            "approval",
            ApprovalProvider {
                calls: Arc::new(AtomicUsize::new(0)),
            },
        );
        let sid = h.session("approval");

        let (st, body) = h
            .post(&format!("/api/sessions/{sid}/cruise"), r#"{"enabled":true}"#)
            .await;
        assert_eq!(st, StatusCode::OK, "{body}");

        let mut rx = h.state.event_tx.subscribe();
        let (st, body) = post_chat(&h, &sid, "run the risky step").await;
        assert_eq!(st, StatusCode::OK, "{body}");

        // The approval card is announced and the round is parked.
        let approval_id = saw_approval(&mut rx, 15_000)
            .await
            .expect("the parked call must announce an approval");

        let (st, body) = h
            .post(
                "/api/approve",
                &format!(r#"{{"approval_id":"{approval_id}","decision":"approve"}}"#),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "approve must succeed: {body}");

        let status = wait_for_settled(&h, 20_000).await;
        assert_eq!(status, "completed", "the approved round must finish");

        // The task completed without open work: no extra round, Cruise stays on.
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert_eq!(
            count_continued(&mut rx),
            0,
            "no extra round for a finished task"
        );
        assert!(
            h.state.db.session_cruise(&sid).unwrap(),
            "a completed task leaves Cruise on"
        );
        let rows = h.state.db.list_messages(&sid).unwrap();
        let tool_json: String = rows
            .iter()
            .filter(|m| m.role == "tool")
            .map(|m| serde_json::to_string(&m.tool_calls).unwrap_or_default())
            .collect::<Vec<String>>()
            .join("\n");
        assert!(
            tool_json.contains("python output: 4"),
            "the approved tool result must be persisted: {tool_json}"
        );
    }

    /// A scripted model that never reports the task finished: every round
    /// settles as a relay state, so Cruise keeps continuing until the
    /// no-progress guardrail switches it off with a reason.
    struct RelayProvider {
        calls: Arc<AtomicUsize>,
    }

    impl ModelProvider for RelayProvider {
        fn id(&self) -> &str {
            "relay"
        }
        fn model(&self) -> &str {
            "relay-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            // An empty reply is Unanswered: the only ending Cruise relays.
            // A visible reply would count as the model handing control back.
            Ok(ChatResponse::text(""))
        }
    }

    /// The relay case, end to end on the real runtime: a round that settles
    /// as a harness-limited relay continues, and after the configured number
    /// of rounds without progress the guardrail pauses the chain with a
    /// visible reason while Cruise stays on for the user to resume.
    #[tokio::test]
    async fn a_relay_round_continues_until_the_guardrail_pauses_cruise() {
        let _serial = SERIAL.lock().await;
        let calls = Arc::new(AtomicUsize::new(0));
        let h = runtime_harness("relay", RelayProvider { calls: calls.clone() });
        let sid = h.session("relay");

        let (st, body) = h
            .post(&format!("/api/sessions/{sid}/cruise"), r#"{"enabled":true}"#)
            .await;
        assert_eq!(st, StatusCode::OK, "{body}");

        let mut rx = h.state.event_tx.subscribe();
        let (st, body) = post_chat(&h, &sid, "write the chapter").await;
        assert_eq!(st, StatusCode::OK, "{body}");

        // The relay round makes Cruise start an automatic round.
        let round = saw_cruise_continued(&mut rx, 30_000)
            .await
            .expect("a relay round must continue the chain");
        assert_eq!(round, 1, "the first automatic round is round 1");

        // No round ever makes progress here, so the guardrail pauses the chain.
        let paused = saw_cruise_paused(&mut rx, "no_progress", 30_000)
            .await
            .expect("the no-progress guardrail must pause the chain");
        assert_eq!(paused.0, "paused");
        let reason = paused.1.unwrap_or_default();
        assert!(
            reason.contains("no progress"),
            "the pause must say why: {reason}"
        );
        assert!(
            h.state.db.session_cruise(&sid).unwrap(),
            "a guardrail pause keeps Cruise on so the user can resume"
        );
        let st = h.state.cruise_status(&sid);
        assert_eq!(st.phase, "paused");
        assert_eq!(st.last.expect("guardrail outcome recorded").code, "no_progress");
        // The continuation prompts are ordinary user rows in the transcript.
        let rows = h.state.db.list_messages(&sid).unwrap();
        assert!(
            rows.iter().any(|m| {
                m.role == "user" && m.content == close_core::cruise::CRUISE_CONTINUE_PROMPT
            }),
            "the neutral continuation prompt must be persisted as a user turn"
        );
        assert!(
            calls.load(Ordering::SeqCst) >= 3,
            "the chain must have called the model more than once: {}",
            calls.load(Ordering::SeqCst)
        );
    }

    /// Wait for a CruiseStateChanged that paused the chain with `code`.
    /// Returns (phase, reason).
    async fn saw_cruise_paused(
        rx: &mut broadcast::Receiver<AgentEvent>,
        code: &str,
        timeout_ms: u64,
    ) -> Option<(String, Option<String>)> {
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
                    ..
                })) if phase == "paused" && reason_code.as_deref() == Some(code) => {
                    return Some((phase, reason))
                }
                Ok(Ok(_)) => continue,
                _ => return None,
            }
        }
    }

    async fn saw_approval(
        rx: &mut broadcast::Receiver<AgentEvent>,
        timeout_ms: u64,
    ) -> Option<String> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return None;
            }
            match tokio::time::timeout(left, rx.recv()).await {
                Ok(Ok(AgentEvent::ApprovalRequested { approval_id, .. })) => {
                    return Some(approval_id)
                }
                Ok(Ok(_)) => continue,
                _ => return None,
            }
        }
    }
}