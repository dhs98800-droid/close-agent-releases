//! v3.1.2 — HTTP automation API end-to-end (schedule / goal / team / webhook).
//!
//! Drives the SHIPPED router (including api_auth) over real HTTP requests and
//! asserts on the real SQLite rows / command channel / durable stores. Only
//! pre-existing public APIs are imported, so this file also compiles against
//! the baseline tree and fails there (routes 404) as a regression probe.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc};
use tower::ServiceExt;

use close_gui::db::Db;
use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

const TOKEN: &str = "v312-automation-token";

fn init_env() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let pid = std::process::id();
        let base = std::env::temp_dir().join(format!("close-v312-auto-{pid}"));
        let data = base.join("data");
        let home = base.join("home");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
        std::env::set_var("CLOSE_CODE_HOME", &home);
    });
}

struct Harness {
    _dir: tempfile::TempDir,
    state: Arc<ServerState>,
    app: Router,
    commands: Mutex<mpsc::UnboundedReceiver<AgentCommand>>,
}

impl Harness {
    fn new() -> Self {
        init_env();
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open_at(&dir.path().join("auto.db")).unwrap();
        let (event_tx, _) = broadcast::channel::<AgentEvent>(64);
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let state = Arc::new(ServerState::new_with_db_and_token(
            event_tx,
            command_tx,
            db,
            TOKEN.to_string(),
        ));
        let app = router(state.clone());
        Self {
            _dir: dir,
            state,
            app,
            commands: Mutex::new(command_rx),
        }
    }

    async fn request(&self, method: &str, uri: &str, body: Option<Value>, auth: bool) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(uri);
        if auth {
            builder = builder.header("authorization", format!("Bearer {TOKEN}"));
        }
        let req = if let Some(b) = body {
            builder
                .header("content-type", "application/json")
                .body(Body::from(b.to_string()))
                .unwrap()
        } else {
            builder.body(Body::empty()).unwrap()
        };
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let json = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
        (status, json)
    }

    async fn get(&self, uri: &str) -> (StatusCode, Value) {
        self.request("GET", uri, None, true).await
    }
    async fn post(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        self.request("POST", uri, Some(body), true).await
    }
    async fn patch(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        self.request("PATCH", uri, Some(body), true).await
    }
    async fn delete(&self, uri: &str) -> (StatusCode, Value) {
        self.request("DELETE", uri, None, true).await
    }

    fn next_command(&self) -> Option<AgentCommand> {
        let mut rx = self.commands.lock().unwrap();
        match rx.try_recv() {
            Ok(cmd) => Some(cmd),
            Err(_) => None,
        }
    }
}

fn chat_fields(cmd: AgentCommand) -> Option<(String, String, String)> {
    match cmd {
        AgentCommand::Chat { task_id, session_id, input, .. } => Some((task_id, session_id, input)),
        _ => None,
    }
}

#[tokio::test]
async fn schedule_http_crud_run_history_and_new_session_delivery() {
    let h = Harness::new();
    let ts = close_gui::now_iso();
    h.state.db.create_session("sched-s1", "sched test", &ts).unwrap();
    h.state.set_active_session("sched-s1".to_string());

    // Unauthorized without the API token.
    let (status, _) = h.request("GET", "/api/schedule", None, false).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, created) = h
        .post(
            "/api/schedule",
            json!({
                "title": "Ping me",
                "prompt": "run the scheduled check",
                "timing": {"kind": "after", "after_seconds": 3600},
                "target": "this_session",
                "session_id": "sched-s1"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["ok"], true);
    let id = created["task"]["id"].as_str().unwrap().to_string();
    let updated_at = created["task"]["updatedAt"].as_str().unwrap().to_string();
    assert_eq!(created["task"]["target"]["sessionId"], "sched-s1");

    let (status, listed) = h.get("/api/schedule?limit=50").await;
    assert_eq!(status, StatusCode::OK);
    assert!(listed["items"].as_array().unwrap().iter().any(|t| t["id"] == id.as_str()));

    let (status, viewed) = h.get(&format!("/api/schedule/{id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(viewed["task"]["title"], "Ping me");

    // Pause with CAS, stale CAS is a 409 conflict.
    let (status, paused) = h
        .patch(
            &format!("/api/schedule/{id}"),
            json!({"active": false, "expectedUpdatedAt": updated_at}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(paused["task"]["status"], "paused");
    let (status, conflict) = h
        .patch(
            &format!("/api/schedule/{id}"),
            json!({"active": true, "expectedUpdatedAt": updated_at}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["error"], "schedule_conflict");

    let (status, resumed) = h.patch(&format!("/api/schedule/{id}"), json!({"active": true})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resumed["task"]["status"], "active");

    // Run now delivers a Chat command and records a bg_jobs row + receipt.
    let (status, ran) = h.post(&format!("/api/schedule/{id}/run"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{ran}");
    let cmd = h.next_command().expect("run now must wake the runtime");
    let (_, session_id, input) = chat_fields(cmd).expect("chat command");
    assert_eq!(session_id, "sched-s1");
    assert_eq!(input, "run the scheduled check");
    let jobs = h.state.db.bg_list("sched-s1", None).unwrap();
    assert!(jobs.iter().any(|j| j.kind == "schedule"), "bg job row missing: {jobs:?}");

    let (status, history) = h.get(&format!("/api/schedule/history?id={id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(history["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(history["deliveries"][0]["targetSessionId"], "sched-s1");

    // new_once target: due tick creates the session once and reuses it.
    let (status, created2) = h
        .post(
            "/api/schedule",
            json!({
                "title": "New once",
                "prompt": "fresh session prompt",
                "timing": {"kind": "after", "after_seconds": 1},
                "target": "new_once"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created2}");
    let id2 = created2["task"]["id"].as_str().unwrap().to_string();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let (tick_status, tick) = h.post("/api/schedule/tick", json!({})).await;
    assert_eq!(tick_status, StatusCode::OK, "{tick}");
    assert_eq!(tick["delivered"], 1, "{tick}");
    let receipt = &tick["receipts"][0];
    let new_session = receipt["target_session_id"].as_str().unwrap().to_string();
    assert_eq!(receipt["new_session"], true);
    assert!(h.state.db.session_exists(&new_session).unwrap());
    let cmd = h.next_command().expect("new session chat queued");
    let (_, target_session, input) = chat_fields(cmd).expect("chat command");
    assert_eq!(target_session, new_session);
    assert_eq!(input, "fresh session prompt");
    // Task still active (NewOnce recurring? after is one-shot -> ended) — but
    // the allocated session id was persisted on the target.
    let (_, viewed2) = h.get(&format!("/api/schedule/{id2}")).await;
    assert_eq!(viewed2["task"]["target"]["sessionId"], new_session.as_str());

    let (status, deleted) = h.delete(&format!("/api/schedule/{id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["deleted"], true);
    let (status, _) = h.get(&format!("/api/schedule/{id}")).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn goal_http_create_pause_resume_complete_and_clear() {
    let h = Harness::new();
    let (status, none) = h.get("/api/goal?session=goal-http-1").await;
    assert_eq!(status, StatusCode::OK);
    assert!(none["goal"].is_null());

    let (status, created) = h
        .post("/api/goal", json!({"session_id": "goal-http-1", "objective": "finish the report", "max_goal_rounds": 4}))
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["goal"]["phase"], "active");
    assert_eq!(created["goal"]["activation"], "armed");

    // A second active goal is a conflict.
    let (status, _) = h
        .post("/api/goal", json!({"session_id": "goal-http-1", "objective": "another"}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, paused) = h
        .post("/api/goal/command", json!({"session_id": "goal-http-1", "command": "pause"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{paused}");
    assert_eq!(paused["goal"]["phase"], "paused");
    assert_eq!(paused["goal"]["activation"], "disarmed");

    let (status, resumed) = h
        .post("/api/goal/command", json!({"session_id": "goal-http-1", "command": "resume"}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resumed["goal"]["phase"], "active");
    assert_eq!(resumed["goal"]["activation"], "armed");

    let (status, edited) = h
        .post("/api/goal/command", json!({"session_id": "goal-http-1", "command": "edit finish v2"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["goal"]["objective"], "finish v2");

    let (status, done) = h
        .post("/api/goal/command", json!({"session_id": "goal-http-1", "command": "complete"}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(done["goal"]["phase"], "complete");

    let (status, cleared) = h
        .post("/api/goal/command", json!({"session_id": "goal-http-1", "command": "clear"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{cleared}");
    assert_eq!(cleared["action"], "clear");
    let (_, after) = h.get("/api/goal?session=goal-http-1").await;
    assert!(after["goal"].is_null());
}

#[tokio::test]
async fn team_http_dag_claim_complete_conflict_and_list() {
    let h = Harness::new();
    let root = "team-http-root";
    let (status, a) = h
        .post("/api/team/tasks", json!({"root": root, "subject": "Design", "description": "spec", "write_scopes": ["src/a"]}))
        .await;
    assert_eq!(status, StatusCode::OK, "{a}");
    let id1 = a["task"]["id"].as_str().unwrap().to_string();
    let (status, b) = h
        .post(
            "/api/team/tasks",
            json!({"root": root, "subject": "Build", "description": "code", "blocked_by": [id1], "write_scopes": ["src/a/b"]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{b}");
    let id2 = b["task"]["id"].as_str().unwrap().to_string();
    assert_eq!(b["task"]["ready"], false);

    // Claiming a blocked task fails.
    let (status, blocked) = h
        .post(
            &format!("/api/team/tasks/{id2}/update"),
            json!({"root": root, "caller": "root", "expected_revision": 1, "action": "claim"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{blocked}");
    assert_eq!(blocked["error"], "TEAM_TASK_BLOCKED");

    let (status, claimed) = h
        .post(
            &format!("/api/team/tasks/{id1}/update"),
            json!({"root": root, "caller": "root", "expected_revision": 1, "action": "claim"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["task"]["status"], "in_progress");
    // Attacker cannot complete someone else's task.
    let (status, denied) = h
        .post(
            &format!("/api/team/tasks/{id1}/update"),
            json!({"root": root, "caller": "intruder", "expected_revision": 2, "action": "complete"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(denied["error"], "TEAM_TASK_UNAUTHORIZED");
    let (status, done) = h
        .post(
            &format!("/api/team/tasks/{id1}/update"),
            json!({"root": root, "caller": "root", "expected_revision": 2, "action": "complete"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["task"]["status"], "completed");

    // Stale revision is a 409.
    let (status, stale) = h
        .post(
            &format!("/api/team/tasks/{id1}/update"),
            json!({"root": root, "caller": "root", "expected_revision": 2, "action": "reopen"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["error"], "TEAM_TASK_STALE_REVISION");

    let (status, ready) = h.get(&format!("/api/team/tasks?root={root}&ready=true")).await;
    assert_eq!(status, StatusCode::OK);
    let tasks = ready["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["id"], id2.as_str());

    let (status, got) = h.get(&format!("/api/team/tasks/{id2}?root={root}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got["task"]["ready"], true);
}

#[tokio::test]
async fn webhook_http_public_trigger_hmac_notifications_and_actions() {
    let h = Harness::new();
    // Signed notify rule.
    let (status, created) = h
        .post(
            "/api/webhooks",
            json!({
                "name": "Deploy notice",
                "secret": "topsecret",
                "event_filter": "push",
                "action": {"kind": "notify", "title": "Deploy {{payload.x}}", "message": "event {{event}}"}
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let rule_id = created["rule"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["rule"]["hasSecret"], true);
    assert!(created["rule"].get("secret").is_none(), "secret must never leak");

    let body = r#"{"x":"y"}"#;
    // Public endpoint: no API token needed, but HMAC is required.
    let (status, _) = h.request("POST", &format!("/hooks/{rule_id}"), Some(json!({"x":"y"})), false).await;
    // The JSON extractor re-serialises {"x":"y"} identically, so missing signature is 401.
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Raw signed request (HMAC-SHA256("topsecret", "{\"x\":\"y\"}")).
    let sig = "sha256=d7e24e228517cbf2280f0ac4ee52a2ef9155413d834a4c51174eded50cfff2fc";
    let req = Request::builder()
        .method("POST")
        .uri(format!("/hooks/{rule_id}"))
        .header("content-type", "application/json")
        .header("x-close-event", "push")
        .header("x-close-signature", sig)
        .body(Body::from(body))
        .unwrap();
    let resp = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let dispatch: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(dispatch["dispatch"]["action"], "notify");
    assert_eq!(dispatch["dispatch"]["notification"]["title"], "Deploy y");

    // Wrong event is filtered out (409).
    let req = Request::builder()
        .method("POST")
        .uri(format!("/hooks/{rule_id}"))
        .header("x-close-event", "pull")
        .header("x-close-signature", sig)
        .body(Body::from(body))
        .unwrap();
    let resp = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CONFLICT);

    // create_session action: opens a session + queues a Chat turn.
    let (status, c2) = h
        .post(
            "/api/webhooks",
            json!({
                "name": "Open session",
                "secret": "open-secret",
                "action": {"kind": "create_session", "title": "Issue {{payload.title}}", "prompt": "handle {{payload.title}}"}
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{c2}");
    let r2 = c2["rule"]["id"].as_str().unwrap().to_string();
    // P2-1: unsigned delivery is refused; the signed one triggers the action.
    let raw_body = r#"{"title":"boom"}"#;
    let sig = close_core::automation::webhook::sign_body("open-secret", raw_body.as_bytes());
    let req = Request::builder()
        .method("POST")
        .uri(format!("/hooks/{r2}"))
        .header("content-type", "application/json")
        .header("x-close-signature", sig.clone())
        .body(Body::from(raw_body))
        .unwrap();
    let resp = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let d2: Value = serde_json::from_slice(&bytes).unwrap();
    let new_sid = d2["dispatch"]["result"]["sessionId"].as_str().unwrap();
    assert!(h.state.db.session_exists(new_sid).unwrap());
    let cmd = h.next_command().expect("webhook create_session queues a chat");
    let (_, sid, input) = chat_fields(cmd).unwrap();
    assert_eq!(sid, new_sid);
    assert_eq!(input, "handle boom");
    let webhook_jobs = h.state.db.bg_list(new_sid, None).unwrap();
    assert!(webhook_jobs.iter().any(|j| j.kind == "webhook"), "webhook bg job missing: {webhook_jobs:?}");

    // Notifications list + mark read.
    let (status, notices) = h.get("/api/webhooks/notifications").await;
    assert_eq!(status, StatusCode::OK);
    let list = notices["notifications"].as_array().unwrap();
    assert!(list.len() >= 2);
    assert_eq!(notices["unread"].as_u64().unwrap() >= 2, true);
    let (status, read) = h.post("/api/webhooks/notifications/read", json!({"all": true})).await;
    assert_eq!(status, StatusCode::OK, "{read}");
    let (_, after) = h.get("/api/webhooks/notifications?unread=true").await;
    assert_eq!(after["notifications"].as_array().unwrap().len(), 0);

    // Self-test + disable + delete.
    let (status, tested) = h.post(&format!("/api/webhooks/{rule_id}/test"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{tested}");
    let (status, disabled) = h.patch(&format!("/api/webhooks/{rule_id}"), json!({"enabled": false})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(disabled["rule"]["enabled"], false);
    let (status, deleted) = h.delete(&format!("/api/webhooks/{rule_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["deleted"], true);
}

#[tokio::test]
async fn automation_js_is_served_publicly_and_wired_in_index() {
    let h = Harness::new();
    let req = Request::builder().uri("/").body(Body::empty()).unwrap();
    let resp = h.app.clone().oneshot(req).await.unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let html = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(html.contains("automation.js"), "index must load automation.js");
    assert!(html.contains("id=\"automation-btn\""), "topbar needs the automation button");
    let req = Request::builder().uri("/automation.js").body(Body::empty()).unwrap();
    let resp = h.app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK, "automation.js must be public");
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let js = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(js.contains("CloseAutomation"));
    assert!(js.contains("/api/schedule"));
    assert!(js.contains("/api/webhooks"));
}
