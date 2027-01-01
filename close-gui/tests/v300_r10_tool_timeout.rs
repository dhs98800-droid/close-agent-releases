//! v3.0 R10-B: one tool call may not outlive its own timeout.
//!
//! R9-H3-3 bounded the TURN, but the loop reads that clock between steps. A
//! single `sleep 600` therefore runs for ten minutes inside one step and the
//! turn ceiling never fires. This suite is the acceptance criteria as code:
//!
//!   * `sleep 277` with a 2 s tool timeout returns in about 2 s, as a FAILED
//!     call (not a successful one carrying a sad note);
//!   * the child is really dead — `pgrep` finds nothing afterwards;
//!   * the TURN continues: a turn whose tool timed out still reaches its final
//!     answer and is recorded as completed, because the tool failed and the
//!     turn did not.

use close_core::tool_timeout::{self, Limits};
use close_core::tools::run_shell::RunShellTool;
use close_core::tool::{Tool, ToolRegistry};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A number no other test uses, so `pgrep` can only see this suite's child.
const MARKER: &str = "sleep 277.7";

/// These tests share the process-wide cancel/hanging registry, so they must not
/// run at the same time (close-core's own `tests_guard` is `#[cfg(test)]` and is
/// not visible from an integration suite).
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// PIDs that are still ALIVE and whose command line matches `pattern`.
///
/// Not `pgrep`: a SIGKILLed child stays visible to `ps`/`pgrep` as a ZOMBIE
/// for the few milliseconds before its parent reaps it. A zombie holds no CPU
/// and no memory — it has already exited — so counting it as "a leftover
/// process" made the first version of this check fail on a fast machine and
/// pass on a slow one. State Z is excluded, and the check retries briefly for
/// the case where the process is still finishing its exit.
fn live_pids_matching(pattern: &str) -> Vec<String> {
    for _ in 0..25 {
        let out = Command::new("ps")
            .args(["-ax", "-o", "pid=,stat=,command="])
            .output()
            .expect("ps runs");
        let text = String::from_utf8_lossy(&out.stdout);
        let mut live: Vec<String> = Vec::new();
        for line in text.lines() {
            if !line.contains(pattern) {
                continue;
            }
            let mut it = line.split_whitespace();
            let (Some(pid), Some(stat)) = (it.next(), it.next()) else {
                continue;
            };
            if !stat.starts_with('Z') {
                live.push(pid.to_string());
            }
        }
        if live.is_empty() {
            return live;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // One last look, so the failure message carries what is actually there.
    let out = Command::new("ps")
        .args(["-ax", "-o", "pid=,stat=,command="])
        .output()
        .expect("ps runs");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.contains(pattern) && !l.split_whitespace().nth(1).unwrap_or("").starts_with('Z'))
        .filter_map(|l| l.split_whitespace().next().map(|s| s.to_string()))
        .collect()
}

fn short_limits() -> Limits {
    Limits { default_secs: 2, ceiling_secs: 3600 }
}

#[test]
fn a_sleep_that_outlives_the_tool_timeout_is_killed_and_fails_the_call() {
    let _serial = serial();
    close_core::process_registry::reset_cancel();
    assert!(
        live_pids_matching(MARKER).is_empty(),
        "the marker must be free before the test starts"
    );

    let started = Instant::now();
    let result = tool_timeout::with_limits(short_limits(), || {
        RunShellTool.run(serde_json::json!({ "command": MARKER }))
    });
    let elapsed = started.elapsed();

    let err = result.expect_err(
        "a timed-out command must be a FAILED tool call — an Ok(..) with a timeout note is the \
         defect this round closes",
    );
    let msg = err.to_string();
    assert!(
        msg.contains("Tool timeout after 2s"),
        "the failure must say which timeout fired (and the number must come from \
         configuration, not a 60 s constant): {msg}"
    );
    assert!(
        elapsed >= Duration::from_millis(1800) && elapsed < Duration::from_secs(6),
        "the call must return at its own 2 s timeout, not at the turn's 30 min; took {elapsed:?}"
    );

    // The process tree is gone: no stray `sleep` left polling forever.
    let leftovers = live_pids_matching(MARKER);
    println!(
        "[R10-B] {MARKER} with a 2s tool timeout: returned in {}ms, pgrep finds {} pid(s)",
        elapsed.as_millis(),
        leftovers.len()
    );
    assert!(
        leftovers.is_empty(),
        "the child survived the kill: pids {leftovers:?}"
    );
    assert_eq!(
        close_core::process_registry::hanging_count(),
        0,
        "no process may be left hanging in the registry"
    );
    close_core::process_registry::reset_cancel();
}

#[test]
fn the_default_comes_from_configuration_and_a_call_may_not_raise_it_past_the_ceiling() {
    let _serial = serial();
    close_core::process_registry::reset_cancel();

    // No `timeout` argument at all: the configured default applies. If the tool
    // still had a hard-coded 60 s default, this call would sit here for a minute.
    let started = Instant::now();
    let err = tool_timeout::with_limits(short_limits(), || {
        RunShellTool.run(serde_json::json!({ "command": MARKER }))
    })
    .expect_err("the configured default must fire");
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "the configured default (2s) was not applied; took {:?}",
        started.elapsed()
    );
    assert!(err.to_string().contains("Tool timeout after 2s"), "{err}");

    // Asking for an hour with a 1 s ceiling still ends at the ceiling.
    let started = Instant::now();
    let err = tool_timeout::with_limits(Limits { default_secs: 2, ceiling_secs: 1 }, || {
        RunShellTool.run(serde_json::json!({ "command": MARKER, "timeout": 3600 }))
    })
    .expect_err("the ceiling must clamp the request");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "a 3600 s request under a 1 s ceiling was not clamped; took {:?}",
        started.elapsed()
    );
    assert!(
        err.to_string().contains("Tool timeout after 1s"),
        "the failure must report the clamped number: {err}"
    );
    close_core::process_registry::reset_cancel();
}

#[test]
fn the_registry_reports_the_timeout_as_a_failed_call() {
    let _serial = serial();
    close_core::process_registry::reset_cancel();
    let reg = ToolRegistry::new();
    reg.register(RunShellTool);
    let res = tool_timeout::with_limits(short_limits(), || {
        reg.execute("run_shell", serde_json::json!({ "command": MARKER }), "call-timeout")
    })
    .expect("the registry itself does not fail");
    assert!(
        !res.success,
        "the transcript must show this call as failed: {}",
        res.output
    );
    assert!(res.output.contains("Tool timeout after 2s"), "{}", res.output);
    close_core::process_registry::reset_cancel();
}

// ---------------------------------------------------------------- the turn
//
// The direct tests above prove the call fails. This one proves the TURN does
// not: a real turn (mock provider, real runtime, real run_shell) whose only
// tool call times out still finishes and answers.

mod turn {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    use close_core::provider::{MockProvider, ProviderRegistry};
    use close_gui::events::AgentEvent;
    use close_gui::runtime::spawn_runtime_with_providers;
    use close_gui::server::router;
    use close_gui::state::{AgentCommand, ServerState};
    use tokio::sync::broadcast;

    static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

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

    async fn post(
        app: &axum::Router,
        uri: &str,
        token: &str,
        body: serde_json::Value,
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
    async fn a_turn_whose_tool_timed_out_still_answers() {
        let _guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        // The turn-level path resolves through the PROCESS-WIDE limits (the
        // tool runs on a worker thread), so this is where they are set.
        tool_timeout::configure_global(Limits { default_secs: 2, ceiling_secs: 3600 });

        let root = std::env::temp_dir().join(format!("close_r10_timeout_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::create_dir_all(root.join("home"));
        let _ = std::fs::create_dir_all(root.join("data"));
        std::env::set_var("CLOSE_CODE_HOME", root.join("home"));
        std::env::set_var("CLOSE_CODE_DATA_DIR", root.join("data"));

        let reg = Arc::new(ProviderRegistry::new());
        reg.register(
            // [DONE] alone on the last line is what ends the turn; anywhere
            // else the loop asks the model to place it again.
            MockProvider::new("mock", "mock-model", "\u{8d85}\u{65f6}\u{4e86}\u{ff0c}\u{6211}\u{7ee7}\u{7eed}\u{4e0b}\u{4e00}\u{6b65}\u{3002}\n[DONE]")
                .with_call("run_shell", serde_json::json!({ "command": MARKER })),
        );

        let (event_tx, _) = broadcast::channel::<AgentEvent>(256);
        let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
        let db = close_gui::db::Db::open_at(&root.join("timeout.db")).expect("test DB");
        let token = "timeout-token".to_string();
        let state = Arc::new(ServerState::new_with_db_and_token(
            event_tx,
            command_tx,
            db,
            token.clone(),
        ));

        let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
        tools.read().register(RunShellTool);
        spawn_runtime_with_providers(state.clone(), command_rx, (reg, "mock".to_string()), tools);
        let app = router(state.clone());

        let (_, session) = post(&app, "/api/sessions", &token, serde_json::json!({})).await;
        let sid = session["task_id"].as_str().expect("session id").to_string();

        let started = Instant::now();
        let (status, _) = post(
            &app,
            "/api/chat",
            &token,
            serde_json::json!({ "input": "\u{8dd1}\u{4e00}\u{4e2a}\u{957f}\u{547d}\u{4ee4}", "session_id": sid, "mode": "do" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "the turn is accepted");

        // A command tool is high-risk, so the gate parks the call before it can
        // run. Approve it the way the UI does, then the tool executes — and the
        // subject of this test is what happens NEXT.
        let mut approved = false;
        for _ in 0..100 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let st = get(&app, "/api/state", &token).await;
            let pending = st["waiting_approval"].as_str().unwrap_or("").to_string();
            if pending.is_empty() {
                continue;
            }
            let (code, _) = post(
                &app,
                "/api/approve",
                &token,
                serde_json::json!({ "approval_id": pending, "decision": "approve" }),
            )
            .await;
            assert_eq!(code, StatusCode::OK, "the parked call must be approvable");
            approved = true;
            break;
        }
        assert!(approved, "the gate never parked the command tool");

        let terminal = wait_terminal(&app, &token).await;
        let elapsed = started.elapsed();
        assert_eq!(
            terminal, "completed",
            "a tool timeout must fail the CALL, not the turn (it took {elapsed:?})"
        );
        assert!(
            elapsed < Duration::from_secs(25),
            "the turn waited on the 2 s tool timeout, not on a 10-minute sleep; took {elapsed:?}"
        );

        let history = get(&app, &format!("/api/history?session={sid}"), &token).await;
        let rows = history.as_array().cloned().unwrap_or_default();
        // The timeout text lives in the tool row's summary, not in the message
        // text, so the whole row is searched.
        let joined = rows
            .iter()
            .map(|r| serde_json::to_string(r).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            joined.contains("Tool timeout after 2s"),
            "the transcript must carry the tool failure: {joined}"
        );
        assert!(
            joined.contains("\u{8d85}\u{65f6}\u{4e86}\u{ff0c}\u{6211}\u{7ee7}\u{7eed}\u{4e0b}\u{4e00}\u{6b65}"),
            "the model's answer after the failed call must be in the transcript: {joined}"
        );

        let leftovers = live_pids_matching(MARKER);
        assert!(
            leftovers.is_empty(),
            "the killed command left children behind: {leftovers:?}"
        );
    }
}
