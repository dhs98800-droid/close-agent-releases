//! v5.3.1 regressions for legacy 5.2.2 review defects fixed on this branch:
//! B-04 (GUI settings must not clobber a persisted danger sandbox), the 97%
//! context-pressure history wipe, and close_stop stopping the Atelier mission
//! through the shared tool surface (GUI and CLI).

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tokio::sync::broadcast;
use tower::ServiceExt;

use close_core::config::{Config, ModelConfig};
use close_gui::db::Db;
use close_gui::events::AgentEvent;
use close_gui::runtime::spawn_runtime;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

/// These tests touch process-wide environment variables and global roots.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn write_config(
    home: &std::path::Path,
    workspace: &std::path::Path,
    sandbox: Option<&str>,
    context_window: Option<u64>,
) -> std::path::PathBuf {
    let mut cfg = Config::default();
    let mut m = ModelConfig::default();
    m.provider = "mock".into();
    m.base_url = "http://127.0.0.1:9/v1".into();
    m.model_name = "mock-model".into();
    m.context_window = context_window;
    cfg.model = Some(m);
    if let Some(sb) = sandbox {
        cfg.tools.sandbox = sb.into();
    }
    cfg.tools.allowed_dirs = vec![workspace.to_path_buf()];
    let path = home.join("config.toml");
    cfg.save_plaintext(&path).expect("write test config");
    path
}

async fn get_json(app: &axum::Router, uri: &str, token: &str) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

async fn post_json(
    app: &axum::Router,
    uri: &str,
    body: serde_json::Value,
    token: &str,
) -> (StatusCode, serde_json::Value) {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(uri)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

fn isolated_state(
    tag: &str,
) -> (
    tempfile::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
    std::path::PathBuf,
    Arc<ServerState>,
    String,
    tokio::sync::mpsc::UnboundedReceiver<AgentCommand>,
) {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join(format!("home-{tag}"));
    let data = root.path().join(format!("data-{tag}"));
    let work = root.path().join(format!("work-{tag}"));
    for d in [&home, &data, &work] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    let db = Db::open_at(&data.join("close.db")).unwrap();
    let (event_tx, _) = broadcast::channel::<AgentEvent>(64);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = close_gui::state::generate_api_token();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    (root, home, data, work, state, token, command_rx)
}

/// B-04: a project in the default untrusted state still shows the honest
/// downgrade snapshot, but saving an unrelated setting must never rewrite
/// [tools].sandbox = "danger" into read-only (neither over HTTP nor on disk).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_save_without_sandbox_change_preserves_configured_danger() {
    let _guard = ENV_LOCK.lock().await;
    let (_root, home, _data, work, state, token, _rx) = isolated_state("b04");
    let cfg_path = write_config(&home, &work, Some("danger"), Some(6000));
    let app = router(state.clone());

    let (status, sb) = get_json(&app, "/api/sandbox/status", &token).await;
    assert_eq!(status, StatusCode::OK, "{sb}");
    assert_eq!(sb["mode"], "danger", "configured mode is reported honestly: {sb}");
    assert_eq!(sb["trust"], "untrusted", "the scratch workspace is untrusted: {sb}");
    assert!(
        !sb["downgrade"].is_null(),
        "untrusted danger has an explicit downgrade notice: {sb}"
    );
    assert_eq!(sb["default_resolution"]["sandbox"], "read-only", "{sb}");
    let (status, view) = get_json(&app, "/api/settings", &token).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["sandbox"], "danger", "settings view carries the configured tier: {view}");

    // Save an unrelated setting the way a user who never touched the sandbox
    // dropdown does: the request body carries no sandbox field.
    let (status, body) = post_json(
        &app,
        "/api/settings",
        serde_json::json!({ "sounds_enabled": false }),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");

    let (status, view) = get_json(&app, "/api/settings", &token).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["sandbox"], "danger", "saving another field keeps sandbox=danger: {view}");
    let (_, sb) = get_json(&app, "/api/sandbox/status", &token).await;
    assert_eq!(sb["mode"], "danger", "{sb}");
    let reloaded = Config::load(&cfg_path).expect("config still parses");
    assert_eq!(reloaded.tools.sandbox, "danger", "config.toml keeps sandbox=danger");
    let raw = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(raw.contains("sandbox = \"danger\""), "disk config must say danger: {raw}");
}

/// v5.3.1: crossing the 97% context line must keep every stored message row.
/// The old P30 block deleted all non-system rows and replaced them with an
/// 800-char summary; the fixed path keeps the transcript and relies on the
/// token-budgeted compaction in the next request.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn high_context_pressure_keeps_history_rows_and_completes_the_turn() {
    let _guard = ENV_LOCK.lock().await;
    let (_root, home, _data, work, state, token, command_rx) = isolated_state("ctx97");
    write_config(&home, &work, None, Some(6000));
    std::env::set_var("CLOSE_CODE_FORCE_MOCK", "1");
    std::env::remove_var("CLOSE_CODE_MOCK_CALLS");
    spawn_runtime(state.clone(), command_rx);
    let app = router(state.clone());

    let (status, session) = post_json(&app, "/api/sessions", serde_json::json!({}), &token).await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let sid = session["task_id"].as_str().expect("session id").to_string();
    for i in 0..10 {
        let role = if i % 2 == 0 { "user" } else { "assistant" };
        let content = format!("seed-marker-{i} {}", "x".repeat(6000));
        state
            .db
            .add_message(&sid, role, &content, None, &format!("2026-01-01T00:00:{:02}Z", i))
            .unwrap();
    }

    let (status, body) = post_json(
        &app,
        "/api/chat",
        serde_json::json!({ "input": "final question", "session_id": sid, "mode": "do" }),
        &token,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let mut final_status = String::new();
    for _ in 0..400 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let (_, st) = get_json(&app, "/api/state", &token).await;
        let s = st["status"].as_str().unwrap_or("").to_string();
        if matches!(s.as_str(), "completed" | "failed" | "cancelled") {
            final_status = s;
            break;
        }
    }
    assert_eq!(final_status, "completed", "the mock turn finished");

    let rows = state.db.list_messages(&sid).unwrap();
    for i in 0..10 {
        let marker = format!("seed-marker-{i} ");
        assert!(
            rows.iter().any(|r| r.content.starts_with(&marker)),
            "message row {i} must survive high context pressure (roles: {:?})",
            rows.iter().map(|r| r.role.clone()).collect::<Vec<_>>()
        );
    }
    assert!(
        rows.iter().any(|r| r.role == "assistant" && r.content.contains("mock mode")),
        "the assistant reply must be persisted"
    );
}

/// An Atelier mission with one contract, wired to a lead session.
struct StopFixture {
    /// Keeps the isolated home/data/workspace directories alive.
    _root: tempfile::TempDir,
    /// The commissioned mission id.
    mission: String,
    /// The GUI state the shared registry is built from.
    state: Arc<ServerState>,
}

/// Build an Atelier mission in its own isolated home/data/workspace.
fn stop_fixture(tag: &str) -> StopFixture {
    let root = tempfile::tempdir().expect("temp dir");
    let home = root.path().join(format!("home-{tag}"));
    let data = root.path().join(format!("data-{tag}"));
    let ws = root.path().join(format!("ws-{tag}"));
    for d in [&home, &data, &ws] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);

    let spec = close_core::atelier::ContractSpec {
        id: "c1".into(),
        title: "Task c1".into(),
        trace_to_goal: "goal".into(),
        deliverable: "out.txt".into(),
        prompt: "do the work".into(),
        attempt_limit: 2,
        acceptance: close_core::atelier::Acceptance {
            checks: vec![close_core::atelier::Check {
                command: "test -f out.txt".into(),
                expect_exit: 0,
                timeout_secs: 10,
                stdout_contains: String::new(),
            }],
            before: "fail".into(),
            ..Default::default()
        },
        ..Default::default()
    };
    let (mission, ledger, mstate) = close_core::atelier::commission(
        "goal",
        &ws,
        vec![spec],
        close_core::atelier::Budget::default(),
    )
    .expect("commission mission");
    assert_eq!(mstate.status, "active");
    std::fs::write(
        ledger.dir.join("run.json"),
        r#"{"item_id":"item-1","lead_session":"sess-lead","cwd":"/tmp","sessions":{"c1":"sess-contract"}}"#,
    )
    .unwrap();

    let db = Db::open_at(&data.join("close.db")).unwrap();
    StopFixture {
        _root: root,
        mission,
        state: Arc::new(ServerState::headless(db)),
    }
}

/// close_stop on the shared surface (the one the GUI and CLI both build) must
/// stop the Atelier mission of the conversation as well as Close item tasks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_stop_tool_stops_the_atelier_mission_on_the_shared_surface() {
    let _guard = ENV_LOCK.lock().await;
    let fx = stop_fixture("stop");
    let providers = Arc::new(close_core::provider::ProviderRegistry::new());
    let tools = close_gui::tool_surface::build_shared_registry(fx.state.clone(), providers);

    close_gui::close_ops::set_turn_session("sess-lead");
    let out = {
        let tool = tools.read().tool("close_stop").expect("close_stop is registered");
        tool.run(serde_json::json!({})).expect("close_stop runs")
    };
    close_gui::close_ops::set_turn_session("");

    assert!(
        out.contains("Atelier mission"),
        "output must report the stopped mission: {out}"
    );
    assert!(out.contains(&fx.mission), "output names the mission id: {out}");

    let (_ledger, _records, after) = close_core::atelier::open_mission(&fx.mission).unwrap();
    assert_eq!(after.status, "stopped", "mission ledger is stopped");
}

/// The owning conversation must survive the hop onto the tool thread.
///
/// close_core::util::off_runtime runs every tool body on its own OS thread
/// when the caller sits inside a Tokio runtime, and thread-locals do NOT cross
/// that boundary (the silent-failure class close-core hit in v3.0.6). Without
/// the turn-session bridge the Close tools answer "no owning conversation" in
/// every async path, and the mission behind the turn is never stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_stop_keeps_its_owning_conversation_across_the_tool_thread() {
    let _guard = ENV_LOCK.lock().await;
    let fx = stop_fixture("stop-thread");
    let providers = Arc::new(close_core::provider::ProviderRegistry::new());
    let tools = close_gui::tool_surface::build_shared_registry(fx.state.clone(), providers);

    close_gui::close_ops::set_turn_session("sess-lead");
    let result = tools
        .read()
        .execute("close_stop", serde_json::json!({}), "call-1")
        .expect("close_stop executes");
    close_gui::close_ops::set_turn_session("");

    assert!(result.success, "close_stop result: {result:?}");
    assert!(
        !result.output.contains("no owning conversation"),
        "the owning conversation must survive the tool thread: {}",
        result.output
    );
    assert!(
        result.output.contains("Atelier mission"),
        "output must report the stopped mission: {}",
        result.output
    );
    assert!(
        result.output.contains(&fx.mission),
        "output names the mission id: {}",
        result.output
    );

    let (_ledger, _records, after) = close_core::atelier::open_mission(&fx.mission).unwrap();
    assert_eq!(after.status, "stopped", "mission ledger is stopped");
}

