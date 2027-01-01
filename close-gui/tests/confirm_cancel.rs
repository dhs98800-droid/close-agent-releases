//! Confirm/cancel integration tests.
//!
//! v1.0.125: the two out-of-band confirmation channels (`/api/confirm`,
//! `/api/override`) are DELETED. A high-risk call now answers
//! `confirm_required` inside the conversation and the turn keeps going, so the
//! properties this file has always guarded still apply — and are asserted here
//! against the new contract:
//!   * a high-risk call never parks the run (no waiting slot, no stall);
//!   * the decision reaches the model as a tool RESULT, not as a UI callback;
//!   * cancel still settles into a terminal state;
//!   * the old endpoints are gone rather than merely unused.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_core::provider::{
    ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry, StreamChunk,
};
use close_core::tool::{FnTool, ToolRegistry, ToolSpec};
use close_core::tools::ask_user::AskUserTool;
use close_gui::events::AgentEvent;
use close_gui::runtime::spawn_runtime_with_providers;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

/// A provider that always requests python_exec (high-risk → triggers confirm)
/// on the first call, then returns a final answer.
struct PythonOnceProvider {
    calls: std::sync::atomic::AtomicUsize,
}
impl PythonOnceProvider {
    fn new() -> Self {
        Self {
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}
impl ModelProvider for PythonOnceProvider {
    fn id(&self) -> &str {
        "py"
    }
    fn model(&self) -> &str {
        "py-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let n = self
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if n == 0 {
            Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ModelToolCall {
                    id: "c1".into(),
                    name: "python_exec".into(),
                    // Delete op → classifies High under balanced → confirm triggers.
                    arguments: serde_json::json!({"code": "import os; os.remove('dummy.txt')"}),
                signature: None}],
                usage: None,
                stop_reason: None,
            })
        } else {
            // v1.0.57: end with [DONE] so the turn settles instead of looping
            // to the step budget under the [DONE]-only termination contract.
            Ok(ChatResponse::text("done [DONE]"))
        }
    }
}

/// A provider that ALWAYS requests python_exec (model keeps asking → confirms
/// keep firing). Used to test that cancel breaks out of confirm waits.
struct PythonLoopProvider;
impl ModelProvider for PythonLoopProvider {
    fn id(&self) -> &str {
        "py-loop"
    }
    fn model(&self) -> &str {
        "py-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        Ok(ChatResponse {
            content: String::new(),
            tool_calls: vec![ModelToolCall {
                id: "c-loop".into(),
                name: "python_exec".into(),
                // Delete op → High risk → confirm triggers under balanced.
                arguments: serde_json::json!({"code": "import os; os.remove('loop.txt')"}),
            signature: None}],
            usage: None,
            stop_reason: None,
        })
    }
}

/// A provider that asks the user one question, then answers with text.
///
/// Used by the I-02 regression: ask_user blocks a tool thread on a channel with
/// no timeout, so the only way out is the runtime dropping the sender.
struct AskOnceProvider {
    calls: std::sync::atomic::AtomicUsize,
}
impl AskOnceProvider {
    fn new() -> Self {
        Self {
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}
impl ModelProvider for AskOnceProvider {
    fn id(&self) -> &str {
        "ask-once"
    }
    fn model(&self) -> &str {
        "ask-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let n = self
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if n == 0 {
            Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ModelToolCall {
                    id: "ask-1".into(),
                    name: "ask_user".into(),
                    arguments: serde_json::json!({"question": "\u{8981}\u{8986}\u{76d6}\u{65e7}\u{6587}\u{4ef6}\u{5417}\u{ff1f}"}),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            })
        } else {
            Ok(ChatResponse::text("done [DONE]"))
        }
    }
}

/// These tests mutate process-global env (CLOSE_CODE_HOME / DATA_DIR) and the
/// approval map, so they must not overlap.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Build a test app with an injected provider that triggers approval.
///
/// `approval_timeout` is written into the isolated config so a failing test can
/// never park for the production 10-minute ceiling.
fn app_with_provider(
    provider: impl ModelProvider + 'static,
    approval_timeout: u32,
) -> (Arc<ServerState>, axum::Router, String) {
    app_with_tools(provider, approval_timeout, |reg| {
        reg.register(FnTool::new(
            ToolSpec {
                name: "python_exec".into(),
                description: "Run python code".into(),
                parameters: serde_json::json!({"type":"object","properties":{"code":{"type":"string"}}}),
            },
            |_| Ok("python output: 4".to_string()),
        ));
    })
}

/// The same app, with the caller deciding which tools exist on top of the
/// default profile-less registry. `extra` runs once, before the worker starts.
fn app_with_tools(
    provider: impl ModelProvider + 'static,
    approval_timeout: u32,
    extra: impl FnOnce(&ToolRegistry),
) -> (Arc<ServerState>, axum::Router, String) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    // A stable, never-deleted config home (empty → no profiles → injected provider wins).
    let home = std::env::temp_dir().join("close_confirm_home");
    let _ = std::fs::create_dir_all(&home);
    std::env::set_var("CLOSE_CODE_HOME", &home);
    // The injected provider is the model here; the config we write has no
    // provider on purpose (so it cannot displace the injection), and the chat
    // handler must not reject it as "no model".
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    // A complete config (Config requires kernel/runtime/plugins), but with
    // providers/model/profiles CLEARED so the injected test provider is the only
    // one reachable.
    let mut cfg = close_core::config::Config::default();
    cfg.providers.clear();
    cfg.model = None;
    cfg.profiles.clear();
    cfg.tools.sandbox = "workspace".into();
    cfg.tools.intercept = "smart".into();
    cfg.tools.approval_timeout_secs = approval_timeout;
    cfg.save(&home.join("config.toml")).unwrap();
    assert_eq!(
        close_core::config::Config::load_user_config()
            .expect("test config must parse")
            .tools
            .approval_timeout_secs,
        approval_timeout,
        "the runtime must see the test's approval ceiling"
    );
    // The journal/trash live under CLOSE_CODE_DATA_DIR — isolate it so commit/prune
    // never touch the real user data dir during tests.
    let data = std::env::temp_dir().join("close_confirm_data");
    let _ = std::fs::create_dir_all(&data);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    // A UNIQUE DB dir per test so parallel tests never clobber each other.
    let dir = std::env::temp_dir().join(format!(
        "close_confirm_test_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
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
        let reg_tools = tools.read();
        extra(&reg_tools);
    }

    spawn_runtime_with_providers(state.clone(), command_rx, (Arc::new(reg), pid), tools);
    (state.clone(), router(state), token)
}

async fn post_json(
    app: &axum::Router,
    uri: &str,
    body: &str,
    token: &str,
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
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({})),
    )
}

async fn state_of(state: &Arc<ServerState>) -> close_gui::dto::AgentStateSnapshot {
    state.snapshot_clone()
}

async fn wait_for_status(
    state: &Arc<ServerState>,
    predicate: impl Fn(&str) -> bool,
    timeout_ms: u64,
) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    while std::time::Instant::now() < deadline {
        let s = state_of(state).await;
        if predicate(&s.status) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    false
}

/// Wait for the in-place approval event and return its id.
async fn wait_for_approval(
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

/// Every persisted tool row as JSON, for contract assertions.
fn tool_rows_json(state: &Arc<ServerState>) -> String {
    let mut out = String::new();
    for s in state.db.list_sessions().unwrap_or_default() {
        for m in state.db.list_messages(&s.id).unwrap_or_default() {
            if m.role == "tool" {
                out.push_str(&serde_json::to_string(&m.tool_calls).unwrap_or_default());
                out.push('\n');
            }
        }
    }
    out
}

/// v1.0.125: a high-risk call must answer `confirm_required` IMMEDIATELY (in the
/// tool result) and the turn must still settle. The regression this guards is
/// the old "UI said approved, the model never heard it" class of bug: the
/// decision now travels through the transcript, so a missing answer would show
/// up as a missing tool row / a task that never settles.
#[tokio::test]
async fn tool_executes_and_task_completes() {
    let _serial = SERIAL.lock().await;
    let (state, app, token) = app_with_provider(PythonOnceProvider::new(), 5);

    let mut rx = state.event_tx.subscribe();
    let (status, json) = post_json(
        &app,
        "/api/chat",
        r#"{"input":"run python","mode":"do"}"#,
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(json["ok"], true);

    // v1.0.126: the call PARKS and a card is announced. The model receives no
    // `confirm_required` and will not be asked to send a second call.
    let approval_id = wait_for_approval(&mut rx, 15000)
        .await
        .expect("the parked call must announce an approval");
    let rows = tool_rows_json(&state);
    assert!(
        rows.contains("awaiting_approval"),
        "the tool row must be persisted as awaiting_approval: {rows}"
    );
    assert!(
        rows.contains(&approval_id),
        "the persisted row must carry the approval id for replay: {rows}"
    );

    let (ast, aj) = post_json(
        &app,
        "/api/approve",
        &format!(r#"{{"approval_id":"{approval_id}","decision":"approve"}}"#),
        &token,
    )
    .await;
    assert_eq!(ast, StatusCode::OK, "approve must succeed: {aj}");
    assert_eq!(aj["ok"], true);

    assert!(
        wait_for_status(&state, |s| s == "completed", 20000).await,
        "the SAME call must continue after approval and the task must finish"
    );

    let rows = tool_rows_json(&state);
    assert!(
        rows.contains("\"status\":\"ok\""),
        "the finished row must be ok: {rows}"
    );
    assert!(
        rows.contains("python output: 4"),
        "the real tool result must be persisted: {rows}"
    );
    assert!(
        !rows.contains("confirm_required") && !rows.contains("confirm_token"),
        "the two-phase token protocol must be gone: {rows}"
    );

    // I1: a second click cannot resolve the same call again.
    let (dst, dj) = post_json(
        &app,
        "/api/approve",
        &format!(r#"{{"approval_id":"{approval_id}","decision":"deny"}}"#),
        &token,
    )
    .await;
    assert_eq!(dst, StatusCode::CONFLICT);
    assert_eq!(dj["error"], "approval_not_found");
}

#[tokio::test]
async fn a_denied_call_returns_denied_and_the_task_still_finishes() {
    let _serial = SERIAL.lock().await;
    let (state, app, token) = app_with_provider(PythonOnceProvider::new(), 5);
    let mut rx = state.event_tx.subscribe();
    post_json(&app, "/api/chat", r#"{"input":"run python","mode":"do"}"#, &token).await;
    let approval_id = wait_for_approval(&mut rx, 15000)
        .await
        .expect("approval requested");
    let (st, _) = post_json(
        &app,
        "/api/approve",
        &format!(r#"{{"approval_id":"{approval_id}","decision":"deny"}}"#),
        &token,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        wait_for_status(&state, |s| s == "completed", 20000).await,
        "a refusal is a normal tool result; the turn keeps going"
    );
    let rows = tool_rows_json(&state);
    assert!(rows.contains("\"status\":\"denied\""), "got: {rows}");
    assert!(rows.contains("[user denied]"), "got: {rows}");
    assert!(!rows.contains("python output: 4"), "the tool must not run: {rows}");
}

#[tokio::test]
async fn an_unanswered_approval_times_out_and_the_task_still_finishes() {
    let _serial = SERIAL.lock().await;
    // No click at all. The ceiling is 1 s, so this cannot park the suite.
    let (state, app, token) = app_with_provider(PythonOnceProvider::new(), 1);
    let mut rx = state.event_tx.subscribe();
    post_json(&app, "/api/chat", r#"{"input":"run python","mode":"do"}"#, &token).await;
    let _ = wait_for_approval(&mut rx, 15000)
        .await
        .expect("approval requested");
    assert!(
        wait_for_status(&state, |s| s == "completed", 20000).await,
        "a timeout must resolve the call, not hang the task"
    );
    let rows = tool_rows_json(&state);
    assert!(rows.contains("\"status\":\"timed_out\""), "got: {rows}");
    assert!(rows.contains("[approval timed out]"), "got: {rows}");
}

/// F4: the REAL GUI path for a closed ask_user channel: a sender exists in
/// `pending_asks`, its receiver is gone, and POST /api/ask must return 410
/// `ask_expired` (not 200 "sent").
#[tokio::test]
async fn a_closed_ask_channel_returns_gone() {
    let _serial = SERIAL.lock().await;
    let (state, app, token) = app_with_provider(PythonOnceProvider::new(), 5);
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    // v3.0.6 (I-02): a parked ask now records the conversation it belongs to, so
    // a per-session Stop can release exactly that conversation's questions.
    state.park_ask("ask-dead", "ask-dead-session", tx);
    drop(rx);
    let (st, json) = post_json(
        &app,
        "/api/ask",
        r#"{"ask_id":"ask-dead","answer":"yes"}"#,
        &token,
    )
    .await;
    assert_eq!(st, StatusCode::GONE);
    assert_eq!(json["error"], "ask_expired");
}


/// I-09: Stop must not answer 409 while ANY conversation is still running.
///
/// The status came from a single process-wide snapshot. With two conversations
/// running, the first one to finish flipped it to "completed", so pressing Stop
/// for the one that was still streaming got `no_active_task` — a conflict error
/// for a task that was right there.
#[tokio::test]
async fn stop_is_accepted_while_another_conversation_is_still_running() {
    let _serial = SERIAL.lock().await;
    let (state, app, token) = app_with_tools(AskOnceProvider::new(), 5, |reg| {
        reg.register(AskUserTool);
    });
    for id in ["sess-busy", "sess-quiet"] {
        state
            .db
            .create_session(id, id, "2026-01-01T00:00:00Z")
            .expect("session row");
    }
    let mut rx = state.event_tx.subscribe();
    // A parks on ask_user and stays there.
    let (st, _) = post_json(
        &app,
        "/api/chat",
        r#"{"input":"ask me","mode":"do","session_id":"sess-busy"}"#,
        &token,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let _ask = wait_for_ask(&mut rx, 20000)
        .await
        .expect("the first conversation must park on its question");
    assert!(
        state.turn_running("sess-busy"),
        "the parked turn must still count as running"
    );

    // B runs to completion, which used to flip the global status to completed.
    let (st, _) = post_json(
        &app,
        "/api/chat",
        r#"{"input":"just answer","mode":"do","session_id":"sess-quiet"}"#,
        &token,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        wait_for_status(&state, |s| s == "completed", 20000).await,
        "the second conversation must finish"
    );

    // Stop is still about a running conversation: A never finished.
    let (st, json) = post_json(&app, "/api/cancel", "{}", &token).await;
    assert_eq!(
        st,
        StatusCode::OK,
        "Stop must not answer 409 while a conversation is still running: {json}"
    );
}
/// Wait for the in-place ask event and return its id.
async fn wait_for_ask(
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
            Ok(Ok(AgentEvent::AskRequested { ask_id, .. })) => return Some(ask_id),
            Ok(Ok(_)) => continue,
            _ => return None,
        }
    }
}

/// I-02: stopping ONE conversation must release that conversation's parked
/// ask_user question.
///
/// The contract this pins down: ask_user blocks its tool thread on a channel
/// that has NO timeout, and the frontend hides the ask card the moment the turn
/// stops being busy, so nobody can answer it any more. If the per-session cancel
/// leaves the sender alive, the turn never ends, the session stays busy, and
/// every later message is queued as a steer that never runs — permanent wedging,
/// recoverable only by restarting the process.
///
/// Before the fix: pending_asks still contained the ask after the cancel, and the
/// follow-up message produced SteerQueued instead of running.
#[tokio::test]
async fn cancel_session_releases_a_parked_ask_and_the_session_runs_again() {
    let _serial = SERIAL.lock().await;
    let (state, app, token) = app_with_tools(AskOnceProvider::new(), 5, |reg| {
        reg.register(AskUserTool);
    });
    let session = "sess-ask-i02";
    state
        .db
        .create_session(session, "ask", "2026-01-01T00:00:00Z")
        .expect("session row");

    let mut rx = state.event_tx.subscribe();
    let (status, _) = post_json(
        &app,
        "/api/chat",
        r#"{"input":"ask me","mode":"do","session_id":"sess-ask-i02"}"#,
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ask_id = wait_for_ask(&mut rx, 20000)
        .await
        .expect("the model's ask_user call must reach the UI");
    assert!(
        state.pending_asks.lock().contains_key(&ask_id),
        "the question must be parked so it can be answered"
    );

    // The user presses "stop this conversation".
    let (st, _) = post_json(&app, "/api/sessions/sess-ask-i02/cancel", "{}", &token).await;
    assert_eq!(st, StatusCode::OK);

    // The parked question must be released...
    let mut released = false;
    for _ in 0..100 {
        if !state.pending_asks.lock().contains_key(&ask_id) {
            released = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        released,
        "the parked ask must be dropped, otherwise the tool thread waits forever and the conversation can never run again"
    );

    // The released tool thread still has to unwind the turn; wait for the
    // conversation to leave the running set before sending again (the old code
    // never leaves it, which is what the assertion below catches).
    let mut freed = false;
    for _ in 0..200 {
        if !state.turn_running("sess-ask-i02") {
            freed = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(
        freed,
        "the cancelled turn must finish: otherwise the conversation stays busy forever"
    );

    // ...and the conversation must be able to run another turn.
    let (status, _) = post_json(
        &app,
        "/api/chat",
        r#"{"input":"again","mode":"do","session_id":"sess-ask-i02"}"#,
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let mut ran_again = false;
    let mut steered = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(20000);
    while std::time::Instant::now() < deadline {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(AgentEvent::SteerQueued { .. })) => {
                steered = true;
                break;
            }
            Ok(Ok(AgentEvent::StatusChanged { status, .. })) if status == "running" => {
                ran_again = true;
                break;
            }
            Ok(Ok(_)) => continue,
            _ => break,
        }
    }
    assert!(
        !steered,
        "a cancelled conversation must not still be busy: the message was queued as a steer"
    );
    assert!(
        ran_again,
        "the conversation must start a new turn after the ask was released"
    );
}

/// I5: a process restart kills every pending approval. A row still marked
/// awaiting_approval must be rewritten as invalidated, so a replay never shows a
/// card that a click could still resolve.
#[tokio::test]
async fn a_restart_invalidates_an_awaiting_row() {
    let _serial = SERIAL.lock().await;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dir = std::env::temp_dir().join(format!(
        "close_restart_inval_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("test.db");
    let (etx, _) = broadcast::channel::<AgentEvent>(8);
    let (ctx, _) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let db = close_gui::db::Db::open_at(&path).unwrap();
    let state = ServerState::new_with_db_and_token(etx.clone(), ctx.clone(), db, "t".into());
    let _ = state.db.create_session("s", "title", "2026-01-01T00:00:00Z");
    let row = state.push_history_tool_start("s", "delete_file", r#"{"path":"a.txt"}"#, "call-1");
    let view = close_core::approval::ApprovalView {
        approval_id: "appr-1".into(),
        task_id: "t".into(),
        session_id: "s".into(),
        tool_call_id: "call-1".into(),
        tool: "delete_file".into(),
        args_json: r#"{"path":"a.txt"}"#.into(),
        args_summary: "a.txt".into(),
        preview: close_core::confirm::ConfirmPreview::default(),
        risk_class: Some("deletion".into()),
        risk_explanation: close_core::safety::risk_explanation("deletion").to_string(),
        expires_at: close_core::approval::now_secs() + 60,
        expires_at_iso: String::new(),
    };
    state.mark_tool_awaiting_approval("s", row, &view);
    drop(state);

    let db2 = close_gui::db::Db::open_at(&path).unwrap();
    let state2 = ServerState::new_with_db_and_token(etx, ctx, db2, "t2".into());
    let msgs = state2.db.list_messages("s").unwrap();
    let meta = serde_json::to_string(&msgs[0].tool_calls).unwrap_or_default();
    assert!(meta.contains("invalidated"), "got: {meta}");
    assert!(meta.contains("expired"), "got: {meta}");
}

/// Cancel during a running (looping) task still cancels cleanly. The loop
/// provider finishes 200 steps very fast, so accept any terminal state.
#[tokio::test]
async fn cancel_during_running_cancels() {
    let _serial = SERIAL.lock().await;
    let (state, app, token) = app_with_provider(PythonLoopProvider, 5);

    let (_, _) = post_json(
        &app,
        "/api/chat",
        r#"{"input":"run python","mode":"do"}"#,
        &token,
    )
    .await;
    // The task may already be running or (very fast) done — both are fine.
    // Generous timeout: Python startup can be slow under parallel test load.
    assert!(
        wait_for_status(&state, |s| s != "idle", 12000).await,
        "task should start"
    );

    let (cstatus, _) = post_json(&app, "/api/cancel", "", &token).await;
    assert!(
        cstatus == StatusCode::OK || cstatus == StatusCode::CONFLICT,
        "cancel accepted or already-done: {cstatus}"
    );

    // The task must settle into a terminal state (no hang). Generous timeout so
    // a loaded machine (slow Python spawn) can't flake this.
    assert!(
        wait_for_status(
            &state,
            |s| s == "cancelled" || s == "failed" || s == "completed",
            20000
        )
        .await,
        "should reach a terminal state"
    );
    let _ = state_of(&state).await;
}

/// v1.0.125: the confirmation channel is DELETED, so every id is unknown — the
/// routes themselves are gone (`confirm_not_found` no longer exists either).
/// This keeps the old test's subject (a wrong id must never resolve anything)
/// while asserting the stronger new contract: the endpoint cannot answer at all.
#[tokio::test]
async fn confirm_unknown_id_errors() {
    let _serial = SERIAL.lock().await;
    let (state, app, token) = app_with_provider(PythonOnceProvider::new(), 5);
    let _ = &state;
    for body in [
        r#"{"confirm_id":"nope","decision":"approve"}"#,
        r#"{"confirm_id":"anything","decision":"approve"}"#,
    ] {
        let (status, json) = post_json(&app, "/api/confirm", body, &token).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "the confirm route must be gone");
        assert!(
            json.get("error").is_none(),
            "no handler may still answer with confirm_not_found: {json}"
        );
    }
    // The override channel is gone for the same reason.
    let (status, _) = post_json(
        &app,
        "/api/override",
        r#"{"blocked_id":"b","scope":"once"}"#,
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "the override route must be gone");
}

// ===== P8.5: [STEP_DONE:n] marker handling =====

/// A provider that emits plan progress markers and plain text so we can verify
/// the marker is stripped from the visible stream and reported as PlanStepDone.
struct PlanMarkerProvider;
impl ModelProvider for PlanMarkerProvider {
    fn id(&self) -> &str {
        "pm"
    }
    fn model(&self) -> &str {
        "pm-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        // Ends with [DONE] so the turn settles (the test verifies marker
        // stripping, not fabricated-completion nudging — a "Finished." ending
        // with no [DONE] used to trip the nudge loop and duplicate events).
        let s = "Step one done.[STEP_DONE:1]Step two done.[STEP_DONE:2]\n[DONE]";
        Ok(ChatResponse::text(s))
    }
    fn chat_stream(
        &self,
        _req: ChatRequest,
    ) -> anyhow::Result<Vec<close_core::provider::StreamChunk>> {
        // Realistic chunking: token-ish deltas, including a marker split across
        // two chunks so the buffered parser is exercised.
        Ok(vec![
            close_core::provider::StreamChunk::text("Step one done."),
            close_core::provider::StreamChunk::text("[STEP_"),
            close_core::provider::StreamChunk::text("DONE:1]Step two"),
            close_core::provider::StreamChunk::text(" done."),
            close_core::provider::StreamChunk::text("[STEP_DONE:2]"),
            close_core::provider::StreamChunk::text("\n[DONE]"),
        ])
    }
}

/// Do-mode chat with a saved plan → the marker must be stripped from the
/// assistant text and PlanStepDone events must fire for each step.
#[tokio::test]
async fn step_done_marker_is_stripped_and_reported() {
    let _serial = SERIAL.lock().await;
    use close_gui::dto::ChatRequest;
    let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let dir = std::env::temp_dir().join(format!("close_planmarker_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // v1.0.130: isolate the config like \`app_with_provider\` does. This test used
    // to read the REAL user config; once that config gained an \`active_profile\`,
    // resolve_session_profile() displaced the injected mock and the test made a
    // LIVE model call — green or red depending on test order. An empty config
    // (no profiles) keeps the injected provider authoritative.
    let home = std::env::temp_dir().join("close_pm_home");
    let _ = std::fs::create_dir_all(&home);
    std::env::set_var("CLOSE_CODE_HOME", &home);
    let mut cfg = close_core::config::Config::default();
    cfg.providers.clear();
    cfg.model = None;
    cfg.profiles.clear();
    cfg.tools.sandbox = "workspace".into();
    cfg.save(&home.join("config.toml")).unwrap();
    std::env::set_var("CLOSE_CODE_DATA_DIR", &dir);
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let db = close_gui::db::Db::open_at(&dir.join("test.db")).unwrap();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx.clone(),
        command_tx,
        db,
        token.clone(),
    ));

    // Create + activate a session and save a plan so Do-mode injects the marker
    // rule (and the runtime knows a plan exists).
    let sid = "pm-session".to_string();
    state.db.create_session(&sid, "pm", "t").unwrap();
    state.set_active_session(sid.clone());
    state
        .db
        .save_plan(&sid, "Step 1: one\nStep 2: two", "t")
        .unwrap();

    let reg = ProviderRegistry::new();
    reg.register(PlanMarkerProvider);
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    spawn_runtime_with_providers(
        state.clone(),
        command_rx,
        (Arc::new(reg), "pm".to_string()),
        tools,
    );
    let app = router(state.clone());

    let mut rx = event_tx.subscribe();
    let body = serde_json::to_vec(&ChatRequest {
        input: "execute the plan".into(),
        mode: close_gui::dto::AgentMode::Do,
        attachments: vec![],
        session_id: None,
        task_id: None,
    })
    .unwrap();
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
    assert_eq!(resp.status(), StatusCode::OK);

    // Collect events until the task finishes. 400 × 20 ms (8 s) was too short
    // under a loaded full-suite run; allow 30 s before calling it a hang.
    let mut plan_steps = Vec::new();
    let mut leaked_marker = false;
    let mut saw_done = false;
    for _ in 0..1500 {
        match rx.try_recv() {
            Ok(evt) => match evt {
                AgentEvent::PlanStepDone { step, .. } => plan_steps.push(step),
                AgentEvent::AssistantDelta { text, .. } => {
                    if text.contains("[STEP_DONE:") {
                        leaked_marker = true;
                    }
                }
                AgentEvent::AssistantDone { .. } => saw_done = true,
                _ => {}
            },
            Err(tokio::sync::broadcast::error::TryRecvError::Empty) => {
                if saw_done {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(tokio::sync::broadcast::error::TryRecvError::Closed) => break,
        }
    }
    assert!(
        !leaked_marker,
        "[STEP_DONE:] marker must not appear in visible text"
    );
    assert!(saw_done, "task should finish");
    assert_eq!(plan_steps, vec![1, 2], "both plan steps reported in order");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Markdown (headings/lists/tables) must survive the FULL runtime pipeline into
/// the persisted history. Reproduces the "all assistant messages lost their
/// newlines" report: if this fails, the runtime is collapsing whitespace.
#[tokio::test]
async fn markdown_newlines_survive_full_pipeline() {
    let _serial = SERIAL.lock().await;
    struct MdProvider;
    impl ModelProvider for MdProvider {
        fn id(&self) -> &str {
            "md"
        }
        fn model(&self) -> &str {
            "md-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            Ok(ChatResponse::text("x"))
        }
        fn chat_stream(&self, _req: ChatRequest) -> anyhow::Result<Vec<StreamChunk>> {
            // Emit the markdown one character at a time (worst case: newlines
            // arrive as their own deltas) to catch any per-chunk whitespace loss.
            // v1.0.57: end with [DONE] so the turn settles under the
            // [DONE]-only termination contract (it is stripped from visible text).
            let full = "## H\n\n| A | B |\n|---|---|\n| 1 | 2 |\nDONE [DONE]";
            Ok(full
                .chars()
                .map(|c| StreamChunk::text(c.to_string()))
                .collect())
        }
    }
    let (state, app, token) = app_with_provider(MdProvider, 5);
    let (status, _) = post_json(&app, "/api/chat", r#"{"input":"hi","mode":"do"}"#, &token).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        wait_for_status(&state, |s| s == "completed", 20000).await,
        "task should complete"
    );

    let sessions = state.db.list_sessions().unwrap();
    let mut found = String::new();
    for s in &sessions {
        for m in state.db.list_messages(&s.id).unwrap() {
            if m.role == "assistant" {
                found.push_str(&m.content);
            }
        }
    }
    assert!(
        found.contains("## H"),
        "assistant text persisted: {found:?}"
    );
    assert!(
        found.contains('\n'),
        "persisted assistant MUST keep newlines: {found:?}"
    );
    assert!(found.contains("| A | B |"), "table persisted: {found:?}");
}

// ---------------------------------------------------------------------------
// v4.3.0 — the approval card must bind to the REAL tool call.
//
// The user's report: after clicking "Allow", the GUI said the call did not run
// and showed "parameters unavailable". Root cause: the sandbox-escalation
// approval raised inside run_shell had an EMPTY tool_call_id and carried only
// {sandbox_permissions, justification}. The GUI could not find the running
// tool card and built a second one with no command; when the real call later
// finished under its own call id, the phantom card stayed behind.
//
// This drives the real GUI backend + a mock model: model asks for run_shell
// with sandbox_permissions=danger-full-access → approval event → POST
// /api/approve approve → the command must REALLY run and the persisted row
// must be the same call, with its full arguments and an ok result.
// ---------------------------------------------------------------------------

struct EscalationProvider {
    calls: std::sync::atomic::AtomicUsize,
    command: String,
    justification: String,
}
impl ModelProvider for EscalationProvider {
    fn id(&self) -> &str {
        "esc-once"
    }
    fn model(&self) -> &str {
        "esc-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let n = self
            .calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if n == 0 {
            Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ModelToolCall {
                    id: "call-esc-1".into(),
                    name: "run_shell".into(),
                    arguments: serde_json::json!({
                        "command": self.command,
                        "justification": self.justification,
                        "sandbox_permissions": "danger-full-access"
                    }),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            })
        } else {
            Ok(ChatResponse::text("done [DONE]"))
        }
    }
}

fn app_with_escalation(
    provider: EscalationProvider,
    workspace: &std::path::Path,
    approval_timeout: u32,
) -> (Arc<ServerState>, axum::Router, String) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let home = std::env::temp_dir().join("close_confirm_home");
    let _ = std::fs::create_dir_all(&home);
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    let mut cfg = close_core::config::Config::default();
    cfg.providers.clear();
    cfg.model = None;
    cfg.profiles.clear();
    cfg.tools.sandbox = "workspace".into();
    cfg.tools.intercept = "off".into();
    cfg.tools.approval_timeout_secs = approval_timeout;
    cfg.tools.allowed_dirs = vec![workspace.to_path_buf()];
    cfg.save(&home.join("config.toml")).unwrap();
    let data = std::env::temp_dir().join("close_confirm_data");
    let _ = std::fs::create_dir_all(&data);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    let dir = std::env::temp_dir().join(format!(
        "close_escalation_test_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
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
    tools
        .read()
        .register(close_core::tools::run_shell::RunShellTool);
    spawn_runtime_with_providers(state.clone(), command_rx, (Arc::new(reg), pid), tools);
    (state.clone(), router(state), token)
}

#[tokio::test]
async fn sandbox_escalation_approval_binds_to_the_real_call_and_executes() {
    let _serial = SERIAL.lock().await;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "close_esc_e2e_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    let ws = root.join("ws");
    let out = root.join("out");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let marker = out.join("ran.txt");
    let cmd = format!("sh -c 'printf ran > {}'", marker.display());
    let provider = EscalationProvider {
        calls: std::sync::atomic::AtomicUsize::new(0),
        command: cmd.clone(),
        justification: "write the marker beside the workspace".into(),
    };
    let (state, app, token) = app_with_escalation(provider, &ws, 5);
    let mut rx = state.event_tx.subscribe();
    let (status, json) = post_json(
        &app,
        "/api/chat",
        r#"{"input":"escalate and write the marker","mode":"do"}"#,
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "chat accepted: {json}");

    // Collect the started event and the approval event, checking they are the
    // SAME call. On the broken build the approval had tool_call_id "" and its
    // args_json held only sandbox_permissions/justification.
    let mut started_id: Option<String> = None;
    let mut approval: Option<AgentEvent> = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::time::Instant::now() < deadline && approval.is_none() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(AgentEvent::ToolCallStarted { tool_call_id, name, .. })) if name == "run_shell" => {
                started_id = Some(tool_call_id);
            }
            Ok(Ok(ev @ AgentEvent::ApprovalRequested { .. })) => approval = Some(ev),
            Ok(Ok(_)) => continue,
            _ => break,
        }
    }
    let approval = approval.expect("escalation approval must be announced");
    let (approval_id, approval_call_id, approval_args) = match &approval {
        AgentEvent::ApprovalRequested {
            approval_id,
            tool_call_id,
            tool,
            args_json,
            ..
        } => {
            assert_eq!(tool, "run_shell", "approval names the running tool");
            (approval_id.clone(), tool_call_id.clone(), args_json.clone())
        }
        _ => unreachable!(),
    };
    assert!(
        !approval_call_id.trim().is_empty(),
        "approval must carry the real tool call id (got empty)"
    );
    assert_eq!(
        Some(approval_call_id.clone()),
        started_id,
        "approval must bind to the started tool call"
    );
    let parsed: serde_json::Value = serde_json::from_str(&approval_args)
        .unwrap_or_else(|e| panic!("approval args must be valid JSON: {e}: {approval_args}"));
    assert_eq!(
        parsed.get("command").and_then(|v| v.as_str()),
        Some(cmd.as_str()),
        "approval must carry the real command, got {parsed}"
    );
    assert!(
        parsed.get("sandbox_permissions").is_some(),
        "approval keeps the escalation request: {parsed}"
    );

    // The persisted row is the card's data source: same call id, full args.
    let rows = tool_rows_json(&state);
    assert!(
        rows.contains(&approval_call_id) && rows.contains("awaiting_approval"),
        "persisted row must be awaiting approval for the bound call: {rows}"
    );
    assert!(
        rows.contains("ran.txt"),
        "persisted row must keep the full command while waiting: {rows}"
    );

    let (ast, aj) = post_json(
        &app,
        "/api/approve",
        &format!(r#"{{"approval_id":"{approval_id}","decision":"approve"}}"#),
        &token,
    )
    .await;
    assert_eq!(ast, StatusCode::OK, "approve must succeed: {aj}");
    assert_eq!(aj["ok"], true);

    // The command must REALLY execute (marker exists) and the SAME call must
    // finish ok — no phantom card, no "parameters unavailable".
    let mut finished_same_call = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(AgentEvent::ToolCallFinished { tool_call_id, status, .. }))
                if tool_call_id == approval_call_id =>
            {
                assert_eq!(status, "ok", "approved escalation must execute ok");
                finished_same_call = true;
                break;
            }
            Ok(Ok(_)) => continue,
            _ => break,
        }
    }
    assert!(finished_same_call, "the bound call must finish with status ok");
    assert!(
        wait_for_status(&state, |s| s == "completed", 20000).await,
        "task completes after the escalated call"
    );
    let ran = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(ran.trim(), "ran", "the escalated command must really run");
    let rows = tool_rows_json(&state);
    assert!(rows.contains(r#""status":"ok""#), "persisted row ok: {rows}");
    assert!(
        rows.contains(&cmd) || rows.contains("ran.txt"),
        "persisted row keeps the real arguments after finishing: {rows}"
    );
}

#[tokio::test]
async fn sandbox_escalation_deny_keeps_the_call_id_and_does_not_run() {
    let _serial = SERIAL.lock().await;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "close_esc_deny_{}_{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&root);
    let ws = root.join("ws");
    let out = root.join("out");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&out).unwrap();
    let marker = out.join("denied.txt");
    let cmd = format!("sh -c 'printf ran > {}'", marker.display());
    let provider = EscalationProvider {
        calls: std::sync::atomic::AtomicUsize::new(0),
        command: cmd.clone(),
        justification: "write a file outside the workspace".into(),
    };
    let (state, app, token) = app_with_escalation(provider, &ws, 5);
    let mut rx = state.event_tx.subscribe();
    post_json(&app, "/api/chat", r#"{"input":"escalate","mode":"do"}"#, &token).await;
    let mut started_id: Option<String> = None;
    let mut approval_id = String::new();
    let mut approval_call_id = String::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::time::Instant::now() < deadline && approval_id.is_empty() {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(AgentEvent::ToolCallStarted { tool_call_id, name, .. })) if name == "run_shell" => {
                started_id = Some(tool_call_id);
            }
            Ok(Ok(AgentEvent::ApprovalRequested {
                approval_id: aid,
                tool_call_id,
                ..
            })) => {
                approval_id = aid;
                approval_call_id = tool_call_id;
            }
            Ok(Ok(_)) => continue,
            _ => break,
        }
    }
    assert!(!approval_id.is_empty(), "approval requested");
    assert_eq!(
        Some(approval_call_id.clone()),
        started_id,
        "deny path must also bind the real call id"
    );
    let (dst, _) = post_json(
        &app,
        "/api/approve",
        &format!(r#"{{"approval_id":"{approval_id}","decision":"deny"}}"#),
        &token,
    )
    .await;
    assert_eq!(dst, StatusCode::OK);
    let mut finished_same_call = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while std::time::Instant::now() < deadline {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Ok(AgentEvent::ToolCallFinished { tool_call_id, .. }))
                if tool_call_id == approval_call_id =>
            {
                finished_same_call = true;
                break;
            }
            Ok(Ok(_)) => continue,
            _ => break,
        }
    }
    assert!(finished_same_call, "denied call must finish under the same id");
    assert!(
        wait_for_status(&state, |s| s == "completed", 20000).await,
        "turn finishes after the refused escalation"
    );
    assert!(
        !marker.exists(),
        "a denied escalation must not execute the command"
    );
    let rows = tool_rows_json(&state);
    assert!(rows.contains("rejected"), "refusal persisted: {rows}");
}
