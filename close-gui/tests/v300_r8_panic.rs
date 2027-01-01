//! v3.0 R8-H1: a tool that panics must not take the process with it.
//!
//! Before v1.0.81 every tool but spawn_agent ran unguarded: one index bug in a
//! parser unwound out of the turn and the UI sat on "running" forever. The
//! guard exists in the loop; what was never shown is the whole contract the
//! criteria name — turn ends failed with stage "tool", the process survives,
//! and the NEXT turn still runs.
//!
//! Also here: the poisoned-lock question. Production locks are parking_lot
//! (no poisoning exists); the std locks that could poison are all inside
//! #[cfg(test)]. The second test pins that claim against the source so it
//! cannot quietly become false.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use close_core::provider::{MockProvider, ProviderRegistry};
use close_core::tool::{Tool, ToolArgs, ToolOutput, ToolRegistry, ToolSpec};
use close_gui::events::AgentEvent;
use close_gui::runtime::spawn_runtime_with_providers;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};
use tokio::sync::broadcast;

static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// A tool whose whole job is to panic, like a parser that meets a shape the
/// author assumed impossible.
struct BoomTool;

impl Tool for BoomTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "boom".to_string(),
            description: "always panics".to_string(),
            parameters: serde_json::json!({ "type": "object", "properties": {} }),
        }
    }

    fn run(&self, _args: ToolArgs) -> anyhow::Result<ToolOutput> {
        panic!("boom");
    }
}

async fn get(app: &axum::Router, uri: &str, token: &str) -> serde_json::Value {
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
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap_or(serde_json::json!({}))
}

async fn post(app: &axum::Router, uri: &str, token: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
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
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({})))
}

async fn wait_terminal(app: &axum::Router, token: &str) -> String {
    for _ in 0..300 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let st = get(app, "/api/state", token).await;
        let s = st["status"].as_str().unwrap_or("").to_string();
        if matches!(s.as_str(), "completed" | "failed" | "cancelled") {
            return s;
        }
    }
    "timeout".to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_panicking_tool_fails_the_turn_with_stage_tool_and_the_next_turn_runs() {
    let _guard = ENV.lock().unwrap_or_else(|e| e.into_inner());

    let root = std::env::temp_dir().join(format!("close_r8_panic_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::create_dir_all(root.join("home"));
    let _ = std::fs::create_dir_all(root.join("data"));
    std::env::set_var("CLOSE_CODE_HOME", root.join("home"));
    std::env::set_var("CLOSE_CODE_DATA_DIR", root.join("data"));

    // The model asks for the panicking tool once, then answers in text.
    let reg = Arc::new(ProviderRegistry::new());
    reg.register(
        MockProvider::new("mock", "mock-model", "\u{7b2c}\u{4e8c}\u{4e2a}\u{56de}\u{5408}\u{5b8c}\u{6210}\u{3002}[DONE]")
            .with_call("boom", serde_json::json!({})),
    );

    let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let db = close_gui::db::Db::open_at(&root.join("panic.db")).expect("test DB");
    let token = "panic-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));

    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    tools.read().register(BoomTool);
    spawn_runtime_with_providers(state.clone(), command_rx, (reg, "mock".to_string()), tools);
    let app = router(state.clone());

    let (_, session) = post(&app, "/api/sessions", &token, serde_json::json!({})).await;
    let sid = session["task_id"].as_str().expect("session id").to_string();

    let (status, _) = post(
        &app,
        "/api/chat",
        &token,
        serde_json::json!({ "input": "\u{8c03}\u{7528} boom", "session_id": sid, "mode": "do" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the turn is accepted");

    let first = wait_terminal(&app, &token).await;
    let probe = get(&app, &format!("/api/history?session={sid}"), &token).await;
    let probe_rows = probe.as_array().cloned().unwrap_or_default();
    let probe_outcome: String = probe_rows
        .iter()
        .filter_map(|r| r["content"].as_str())
        .filter(|c| c.starts_with("[turn-outcome]") || c.contains("panicked"))
        .collect::<Vec<_>>()
        .join(" || ");
    assert_eq!(
        first, "failed",
        "a panicking tool fails the TURN, not the process; outcome: {probe_outcome}"
    );

    let history = get(&app, &format!("/api/history?session={sid}"), &token).await;
    let rows = history.as_array().cloned().unwrap_or_default();
    let outcome = rows
        .iter()
        .filter_map(|r| r["content"].as_str())
        .find(|c| c.starts_with("[turn-outcome]"))
        .unwrap_or("")
        .to_string();
    assert!(outcome.contains("\"terminal\":\"failed\""), "the turn is recorded as failed: {outcome}");
    assert!(
        outcome.contains("\"stage\":\"tool\""),
        "the failure is attributed to the tool stage: {outcome}"
    );
    assert!(
        rows.iter().any(|r| r["content"].as_str().unwrap_or("").contains("panicked")),
        "the transcript says the tool crashed"
    );

    let (status, _) = post(
        &app,
        "/api/chat",
        &token,
        serde_json::json!({ "input": "\u{7b2c}\u{4e8c}\u{4e2a}\u{56de}\u{5408}", "session_id": sid, "mode": "do" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the worker is still accepting turns");
    let second = wait_terminal(&app, &token).await;
    assert_eq!(second, "completed", "a turn after the panic completes normally");
}

/// The claim the report makes about locks, pinned: production code has no
/// panicking lock acquisition. Everything the audit counted lives inside test
/// modules, where a panic is a failed test, not a dead app.
#[test]
fn production_source_has_no_panicking_lock_acquisition() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf();

    fn collect_production(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                if p.file_name().and_then(|n| n.to_str()) != Some("tests") {
                    collect_production(&p, out);
                }
            } else if p.extension().and_then(|s| s.to_str()) == Some("rs") {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name != "tests.rs" && !name.ends_with("_tests.rs") {
                    out.push(p);
                }
            }
        }
    }

    let mut offenders: Vec<String> = Vec::new();
    for rel in [
        "close-gui/src/state.rs",
        "close-gui/src/runtime.rs",
        "close-gui/src/server.rs",
        "close-gui/src/db.rs",
        "close-core/src/agent.rs",
        "close-core/src/tool.rs",
        "close-core/src/tools/spawn_agent.rs",
        "close-core/src/approval.rs",
    ] {
        let path = root.join(rel);
        let mut sources: Vec<std::path::PathBuf> = Vec::new();
        if path.is_file() {
            sources.push(path.clone());
        }
        let module_dir = path.with_extension("");
        if module_dir.is_dir() {
            collect_production(&module_dir, &mut sources);
        }
        for source in sources {
            let src = std::fs::read_to_string(&source).unwrap_or_default();
            let rel_name = source.strip_prefix(&root).unwrap_or(&source).display().to_string();
            // Cut at the first test module: everything after it is test code, and
            // some files have one huge module at the end.
            let cut = src.find("#[cfg(test)]").unwrap_or(src.len());
            let production = &src[..cut];
            for (n, line) in production.lines().enumerate() {
                let t = line.trim();
                if t.starts_with("//") {
                    continue;
                }
                if t.contains("lock().unwrap()") || t.contains("read().unwrap()") || t.contains("write().unwrap()") {
                    offenders.push(format!("{rel_name}:{}: {t}", n + 1));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "these production lines panic when a lock is poisoned:\n{}",
        offenders.join("\n")
    );
}
