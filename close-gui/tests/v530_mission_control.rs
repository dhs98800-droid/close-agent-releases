//! v5.3.0 — Atelier one-click mission control.
//!
//! Drives the SHIPPED router (bearer-token gate included) for
//! POST /api/atelier/mission/stop | pause | resume against real Atelier
//! ledgers on a temp data root:
//!   * stop releases live leases, records MissionStopped, stops the linked
//!     Close item's dispatched tasks and sends CancelSession for every session
//!     the mission owns (item tasks + run.json lead/session map);
//!   * a legacy bridged mission (kernel stop is a no-op for `legacy`) still
//!     flips to stopped immediately and cancels its item's tasks;
//!   * pause / resume follow the kernel rules and reject invalid states;
//!   * unknown / missing / traversal ids, corrupt ledgers and missing bearer
//!     tokens answer the same JSON error shapes as the read routes.
//!
//! No platform-specific APIs are used: the fixture builds ledgers and SQLite
//! rows directly (no shell commands), so this suite builds and runs on every
//! Rust target. Serialised with TEST_LOCK because CLOSE_CODE_DATA_DIR is
//! process-global.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use tower::ServiceExt;

use close_core::atelier::{
    block_contract, bridge_legacy_goal, commission, issue_lease, open_mission, Acceptance, Budget,
    Check, ContractSpec,
};
use close_gui::db::Db;
use close_gui::events::AgentEvent;
use close_gui::items;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn init_env() {
    use std::sync::Once;
    static ENV: Once = Once::new();
    static STORE: Once = Once::new();
    ENV.call_once(|| {
        let pid = std::process::id();
        let home = std::env::temp_dir().join(format!("close_v530_gui_home_{pid}"));
        let data = std::env::temp_dir().join(format!("close_v530_gui_data_{pid}"));
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("CLOSE_CODE_HOME", &home);
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    });
    STORE.call_once(|| {
        close_core::secrets::set_store(Arc::new(close_core::secrets::MemoryStore::new()));
    });
    close_core::config::Config::invalidate_cache();
}

fn data_dir() -> PathBuf {
    PathBuf::from(std::env::var("CLOSE_CODE_DATA_DIR").expect("CLOSE_CODE_DATA_DIR set by init_env"))
}

struct TestApp {
    app: axum::Router,
    token: String,
    state: Arc<ServerState>,
    command_rx: tokio::sync::mpsc::UnboundedReceiver<AgentCommand>,
    _dir: tempfile::TempDir,
}

fn make_app() -> TestApp {
    init_env();
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_at(&dir.path().join("v530.db")).unwrap();
    let (event_tx, _events) = tokio::sync::broadcast::channel::<AgentEvent>(64);
    let (command_tx, command_rx) = tokio::sync::mpsc::unbounded_channel::<AgentCommand>();
    let token = "v530-mission-token".to_string();
    let state = Arc::new(ServerState::new_with_db_and_token(
        event_tx,
        command_tx,
        db,
        token.clone(),
    ));
    let app = router(state.clone());
    TestApp {
        app,
        token,
        state,
        command_rx,
        _dir: dir,
    }
}

async fn post_json(
    app: &axum::Router,
    uri: &str,
    body: serde_json::Value,
    token: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        serde_json::json!({ "raw": String::from_utf8_lossy(&bytes).to_string() })
    });
    (status, json)
}

async fn get_json(app: &axum::Router, uri: &str, token: Option<&str>) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder().method("GET").uri(uri);
    if let Some(t) = token {
        builder = builder.header("authorization", format!("Bearer {t}"));
    }
    let resp = app
        .clone()
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        serde_json::json!({ "raw": String::from_utf8_lossy(&bytes).to_string() })
    });
    (status, json)
}

fn drain_cancels(rx: &mut tokio::sync::mpsc::UnboundedReceiver<AgentCommand>) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let AgentCommand::CancelSession { session } = cmd {
            out.push(session);
        }
    }
    out
}

fn spec(id: &str, title: &str, deliverable: &str) -> ContractSpec {
    ContractSpec {
        id: id.to_string(),
        title: title.to_string(),
        trace_to_goal: "deliver the thing".to_string(),
        deliverable: deliverable.to_string(),
        prompt: format!("produce {deliverable}"),
        acceptance: Acceptance {
            checks: vec![Check {
                command: "true".to_string(),
                expect_exit: 0,
                timeout_secs: 15,
                stdout_contains: String::new(),
            }],
            artifacts: vec![deliverable.to_string()],
            write_scope: vec![deliverable.to_string()],
            forbid: vec!["secret/**".to_string()],
            before: "n/a".to_string(),
            rubric: "the deliverable matches the goal".to_string(),
            ..Default::default()
        },
        deps: vec![],
        attempt_limit: 3,
        context: vec![],
        risk_tier: String::new(),
    }
}

/// An active mission whose single contract holds a live lease.
fn active_mission(goal: &str) -> (String, PathBuf, tempfile::TempDir) {
    let ws = tempfile::tempdir().unwrap();
    let specs = vec![spec("c", "Only contract", "out.txt")];
    let (id, ledger, state) = commission(goal, ws.path(), specs, Budget { max_tokens: 0, wall_secs: 3600, max_checks: 0, contract_max_tokens: 0 }).expect("commission");
    let (_attempt, _lease) = issue_lease(&ledger, &state, "c", 60).expect("lease c");
    (id, ledger.dir.clone(), ws)
}

#[tokio::test]
async fn stop_active_mission_writes_ledger_stops_tasks_and_cancels_sessions() {
    let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut t = make_app();
    let (mission_id, ledger_dir, _ws) = active_mission("v530 stop active mission with linked work");

    let item = items::create_item(&t.state.db, "Atelier linked item", "goal", "/tmp").unwrap();
    items::dispatch_task(&t.state.db, &item.id, "sess-task-1", "Contract c", "do c").unwrap();
    items::dispatch_task(&t.state.db, &item.id, "sess-task-2", "Second task", "do more").unwrap();
    assert!(items::mark_task_running(&t.state.db, "sess-task-1").unwrap());
    let link = serde_json::json!({
        "item_id": item.id,
        "lead_session": "lead-session-1",
        "cwd": "/tmp",
        "sessions": { "c": "artisan-session-1" }
    });
    std::fs::write(ledger_dir.join("run.json"), serde_json::to_string(&link).unwrap()).unwrap();

    let (status, body) = post_json(
        &t.app,
        "/api/atelier/mission/stop",
        serde_json::json!({ "id": mission_id, "reason": "stop spending tokens now" }),
        Some(&t.token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "stop must be 200: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["id"], mission_id.as_str());
    assert_eq!(body["action"], "stop");
    assert_eq!(body["changed"], true);
    assert_eq!(body["status"], "stopped");
    assert_eq!(body["status_reason"], "stop spending tokens now");
    assert_eq!(body["mission"]["id"], mission_id.as_str());
    assert_eq!(body["mission"]["status"], "stopped");
    assert_eq!(body["linked_item_id"], item.id.as_str());
    assert_eq!(body["stopped_count"], 2);
    assert_eq!(body["stopped_tasks"].as_array().unwrap().len(), 2);
    for task in body["stopped_tasks"].as_array().unwrap() {
        assert_eq!(task["status"], "stopped");
    }
    assert_eq!(body["runtime_down"], false);
    assert_eq!(body["cancelled"], 4, "2 item tasks + run.json lead + session: {body}");

    let mut cancelled = drain_cancels(&mut t.command_rx);
    cancelled.sort();
    let mut expected = vec![
        "artisan-session-1".to_string(),
        "lead-session-1".to_string(),
        "sess-task-1".to_string(),
        "sess-task-2".to_string(),
    ];
    expected.sort();
    assert_eq!(cancelled, expected, "runtime received CancelSession for every linked session");

    // Ledger: stopped, reason recorded, lease released, contract back to ready.
    let (_, _, st) = open_mission(&mission_id).unwrap();
    assert_eq!(st.status, "stopped");
    assert_eq!(st.status_reason, "stop spending tokens now");
    assert!(st.leases.is_empty(), "live leases are cleared by MissionStopped");
    assert_eq!(st.contract_status.get("c").map(String::as_str), Some("ready"));

    // The linked Close item's dispatched rows are terminal.
    let detail = items::get_item(&t.state.db, &item.id).unwrap().unwrap();
    assert_eq!(detail.tasks.len(), 2);
    assert!(detail.tasks.iter().all(|x| x.status == items::TASK_STOPPED), "tasks stopped: {:?}", detail.tasks);

    // Read routes agree on the new state.
    let (status, list) = get_json(&t.app, "/api/atelier/missions", Some(&t.token)).await;
    assert_eq!(status, StatusCode::OK);
    let row = list["missions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == mission_id.as_str())
        .expect("mission in list");
    assert_eq!(row["status"], "stopped");
    let (status, detail_json) =
        get_json(&t.app, &format!("/api/atelier/mission?id={mission_id}"), Some(&t.token)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail_json["status"], "stopped");

    // A second stop is idempotent for the ledger and the DB rows (no new tasks
    // stopped), while the defensive cancel for run.json sessions is still sent.
    let (status, again) = post_json(
        &t.app,
        "/api/atelier/mission/stop",
        serde_json::json!({ "id": mission_id }),
        Some(&t.token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again["changed"], false);
    assert_eq!(again["status"], "stopped");
    assert_eq!(again["stopped_count"], 0);
    let (_, _, st) = open_mission(&mission_id).unwrap();
    assert_eq!(st.status, "stopped");
    drain_cancels(&mut t.command_rx);
}

#[tokio::test]
async fn stop_legacy_bridged_mission_flips_ledger_and_cancels_item_tasks() {
    let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut t = make_app();
    let item = items::create_item(&t.state.db, "Legacy Atelier item", "legacy goal", "/tmp").unwrap();
    items::dispatch_task(&t.state.db, &item.id, "sess-legacy-1", "Task one", "do it").unwrap();
    assert!(items::mark_task_running(&t.state.db, "sess-legacy-1").unwrap());
    let tasks = vec![("Task one".to_string(), "note".to_string())];
    let mission_id =
        bridge_legacy_goal(&item.id, "Legacy Atelier item", "legacy goal", "/tmp", &tasks).unwrap();
    let (_, _, before) = open_mission(&mission_id).unwrap();
    assert_eq!(before.status, "legacy");
    assert!(before.legacy);
    assert_eq!(before.legacy_item, item.id);

    let (status, body) = post_json(
        &t.app,
        "/api/atelier/mission/stop",
        serde_json::json!({ "id": mission_id }),
        Some(&t.token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "legacy stop must be 200: {body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["changed"], true, "legacy mission still records MissionStopped");
    assert_eq!(body["status"], "stopped");
    assert_eq!(body["status_reason"], "stopped from the GUI");
    assert_eq!(body["linked_item_id"], item.id.as_str());
    assert_eq!(body["stopped_count"], 1);
    assert_eq!(body["stopped_tasks"][0]["session_id"], "sess-legacy-1");
    assert_eq!(body["stopped_tasks"][0]["status"], "stopped");
    assert_eq!(body["cancelled"], 1);
    assert_eq!(body["runtime_down"], false);
    assert_eq!(drain_cancels(&mut t.command_rx), vec!["sess-legacy-1".to_string()]);

    let (_, _, after) = open_mission(&mission_id).unwrap();
    assert_eq!(after.status, "stopped");
    assert_eq!(after.legacy_item, item.id, "legacy link survives the stop");
    let detail = items::get_item(&t.state.db, &item.id).unwrap().unwrap();
    assert_eq!(detail.tasks[0].status, items::TASK_STOPPED);

    let (status, list) = get_json(&t.app, "/api/atelier/missions", Some(&t.token)).await;
    assert_eq!(status, StatusCode::OK);
    let row = list["missions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["id"] == mission_id.as_str())
        .expect("legacy mission in list");
    assert_eq!(row["status"], "stopped");
}

#[tokio::test]
async fn pause_and_resume_follow_kernel_rules_and_reject_invalid_states() {
    let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let t = make_app();
    let (mission_id, _dir, _ws) = active_mission("v530 pause resume mission");

    let (status, body) = post_json(
        &t.app,
        "/api/atelier/mission/pause",
        serde_json::json!({ "id": mission_id, "reason": "pause from GUI" }),
        Some(&t.token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "pause active: {body}");
    assert_eq!(body["action"], "pause");
    assert_eq!(body["changed"], true);
    assert_eq!(body["status"], "paused");
    assert_eq!(body["status_reason"], "pause from GUI");
    assert_eq!(open_mission(&mission_id).unwrap().2.status, "paused");

    let (status, body) = post_json(
        &t.app,
        "/api/atelier/mission/pause",
        serde_json::json!({ "id": mission_id }),
        Some(&t.token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["changed"], false, "already paused is a no-op");
    assert_eq!(body["status"], "paused");

    let (status, body) = post_json(
        &t.app,
        "/api/atelier/mission/resume",
        serde_json::json!({ "id": mission_id }),
        Some(&t.token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "resume paused: {body}");
    assert_eq!(body["action"], "resume");
    assert_eq!(body["changed"], true);
    assert_eq!(body["status"], "active");
    assert_eq!(open_mission(&mission_id).unwrap().2.status, "active");

    let (status, body) = post_json(
        &t.app,
        "/api/atelier/mission/resume",
        serde_json::json!({ "id": mission_id }),
        Some(&t.token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["changed"], false, "active mission resume is a no-op");
    assert_eq!(body["status"], "active");

    // Stop it, then pause must be rejected with a JSON conflict.
    let (status, _) = post_json(
        &t.app,
        "/api/atelier/mission/stop",
        serde_json::json!({ "id": mission_id }),
        Some(&t.token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = post_json(
        &t.app,
        "/api/atelier/mission/pause",
        serde_json::json!({ "id": mission_id }),
        Some(&t.token),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "pausing a stopped mission must be 409: {body}");
    assert_eq!(body["ok"], false);
    assert_eq!(body["error"], "invalid_state");
    assert!(body["message"].as_str().unwrap().contains("cannot pause"), "{body}");

    // A legacy bridged mission cannot be paused either.
    let legacy_id =
        bridge_legacy_goal("item-v530-legacy-pause", "Legacy", "legacy goal", "/tmp", &[]).unwrap();
    let (status, body) = post_json(
        &t.app,
        "/api/atelier/mission/pause",
        serde_json::json!({ "id": legacy_id }),
        Some(&t.token),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "invalid_state");
    assert_eq!(open_mission(&legacy_id).unwrap().2.status, "legacy");
}

#[tokio::test]
async fn stop_does_not_rewrite_terminal_landed_or_blocked_missions() {
    let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let t = make_app();
    let ws = tempfile::tempdir().unwrap();
    let (blocked_id, ledger, state) = commission(
        "v530 blocked mission stays blocked",
        ws.path(),
        vec![spec("c", "Only contract", "out.txt")],
        Budget { max_tokens: 0, wall_secs: 3600, max_checks: 0, contract_max_tokens: 0 },
    )
    .unwrap();
    block_contract(&ledger, &state, "c", "blocked for test").unwrap();
    assert_eq!(open_mission(&blocked_id).unwrap().2.status, "blocked");
    let (status, body) = post_json(
        &t.app,
        "/api/atelier/mission/stop",
        serde_json::json!({ "id": blocked_id }),
        Some(&t.token),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["changed"], false, "terminal blocked mission is not rewritten");
    assert_eq!(body["status"], "blocked");
    assert_eq!(open_mission(&blocked_id).unwrap().2.status, "blocked");
}

#[tokio::test]
async fn stop_rejects_bad_input_and_guards_the_token_gate() {
    let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let t = make_app();

    // Missing bearer token: same gate as every /api/* route.
    let (status, _) = post_json(
        &t.app,
        "/api/atelier/mission/stop",
        serde_json::json!({ "id": "anything" }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    for route in ["pause", "resume"] {
        let (status, _) = post_json(
            &t.app,
            &format!("/api/atelier/mission/{route}"),
            serde_json::json!({ "id": "anything" }),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{route} without token must be 401");
    }

    // Missing / empty / non-string id: 400 invalid_request.
    for body in [
        serde_json::json!({}),
        serde_json::json!({ "id": "" }),
        serde_json::json!({ "id": "   " }),
        serde_json::json!({ "id": 42 }),
        serde_json::json!([1, 2, 3]),
    ] {
        let (status, resp) = post_json(
            &t.app,
            "/api/atelier/mission/stop",
            body.clone(),
            Some(&t.token),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body {body} must be 400: {resp}");
        assert_eq!(resp["ok"], false);
        assert_eq!(resp["error"], "invalid_request");
    }

    // Unknown ids and traversal attempts: 404 mission_not_found (never joined into a path).
    for id in ["does-not-exist", "../../etc/passwd", "..%2F..%2Fetc%2Fpasswd", "m-../../secret", "/etc/passwd"] {
        let (status, resp) = post_json(
            &t.app,
            "/api/atelier/mission/stop",
            serde_json::json!({ "id": id }),
            Some(&t.token),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "id {id} must be 404: {resp}");
        assert_eq!(resp["error"], "mission_not_found");
    }

    // Corrupt ledger that IS enumerated by the atelier root: 500 ledger_error.
    let broken = format!("m-broken-v530-{}", std::process::id());
    let dir = data_dir().join("atelier").join("missions").join(&broken);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("events.jsonl"),
        "{\"seq\":0,\"prev\":\"not-genesis\",\"at\":1,\"event\":{\"kind\":\"mission_landed\"},\"hash\":\"bad\"}\n",
    )
    .unwrap();
    for route in ["stop", "pause", "resume"] {
        let (status, resp) = post_json(
            &t.app,
            &format!("/api/atelier/mission/{route}"),
            serde_json::json!({ "id": broken }),
            Some(&t.token),
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{route} corrupt ledger: {resp}");
        assert_eq!(resp["error"], "ledger_error");
        assert!(resp["message"].as_str().unwrap().contains("could not be read"), "{resp}");
    }
}

#[tokio::test]
async fn control_reason_is_bounded_and_defaults_are_english_ascii() {
    let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let t = make_app();
    let (mission_id, _dir, _ws) = active_mission("v530 control reason bounds");

    let long_reason = "R".repeat(400);
    let (status, body) = post_json(
        &t.app,
        "/api/atelier/mission/pause",
        serde_json::json!({ "id": mission_id, "reason": long_reason }),
        Some(&t.token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "pause with long reason: {body}");
    let stored = body["status_reason"].as_str().unwrap();
    assert_eq!(stored.chars().count(), 240, "reason clipped to 240 chars");
    assert!(stored.ends_with('\u{2026}'));
    // Only the clip ellipsis is non-ASCII; the reason text itself is ASCII.
    assert!(stored.chars().take(239).all(|c| c == 'R'), "reason body stays plain ASCII");

    // Default reason for stop is the English ASCII sentence.
    let (mission2, _, _ws2) = active_mission("v530 control reason default");
    let (status, body) = post_json(
        &t.app,
        "/api/atelier/mission/stop",
        serde_json::json!({ "id": mission2 }),
        Some(&t.token),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "stop default reason: {body}");
    assert_eq!(body["status_reason"], "stopped from the GUI");
    assert!(body["status_reason"].as_str().unwrap().is_ascii());
}
