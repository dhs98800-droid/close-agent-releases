//! v3.1.2 — internal automation runtime tests (goal continuation, workflow/ralph
//! HTTP with a deterministic host, background workflow -> bg_jobs linkage).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc};
use tower::ServiceExt;

use close_core::automation::goal::{self, GoalPhase};
use close_core::automation::workflow::{self, AgentCall, WorkflowHost};
use close_core::provider::ProviderRegistry;
use close_gui::db::Db;
use close_gui::events::AgentEvent;
use close_gui::server::router;
use close_gui::state::{AgentCommand, ServerState};

const TOKEN: &str = "v312-auto-internal-token";

fn init_env() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let base = std::env::temp_dir().join(format!("close-v312-internal-{}", std::process::id()));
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
        let db = Db::open_at(&dir.path().join("internal.db")).unwrap();
        let (event_tx, _) = broadcast::channel::<AgentEvent>(64);
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let state = Arc::new(ServerState::new_with_db_and_token(queue_fix(event_tx), command_tx, db, TOKEN.to_string()));
        let app = router(state.clone());
        Self { _dir: dir, state, app, commands: Mutex::new(command_rx) }
    }
    async fn post(&self, uri: &str, body: Value) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("authorization", format!("Bearer {TOKEN}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
    async fn get(&self, uri: &str) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("GET")
            .uri(uri)
            .header("authorization", format!("Bearer {TOKEN}"))
            .body(Body::empty())
            .unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
    async fn delete(&self, uri: &str) -> (StatusCode, Value) {
        let req = Request::builder()
            .method("DELETE")
            .uri(uri)
            .header("authorization", format!("Bearer {TOKEN}"))
            .body(Body::empty())
            .unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }
    fn next_chat(&self) -> Option<(String, String, String)> {
        let mut rx = self.commands.lock().unwrap();
        while let Ok(cmd) = rx.try_recv() {
            if let AgentCommand::Chat { task_id, session_id, input, .. } = cmd {
                return Some((task_id, session_id, input));
            }
        }
        None
    }
}

fn queue_fix(tx: broadcast::Sender<AgentEvent>) -> broadcast::Sender<AgentEvent> {
    tx
}

struct MockHost {
    calls: AtomicUsize,
}

impl WorkflowHost for MockHost {
    fn run_agent(&self, call: &AgentCall) -> Result<String, String> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if call.prompt.contains("Round: 1/") {
            return Ok(json!({
                "status": "continue",
                "summary": "first round",
                "evidence": [],
                "nextSteps": ["second round"],
                "blocker": ""
            })
            .to_string());
        }
        if call.prompt.contains("Round: 2/") {
            return Ok(json!({
                "status": "complete",
                "summary": "ralph complete",
                "evidence": ["verified"],
                "nextSteps": [],
                "blocker": ""
            })
            .to_string());
        }
        Ok(format!("agent-{n}:{}", call.prompt.chars().take(20).collect::<String>()))
    }
    fn run_tool(&self, name: &str, args: &Value, _cwd: &str) -> Result<String, String> {
        Ok(format!("tool:{name}:{}", args))
    }
}

#[test]
fn goal_auto_continuation_after_turn_disarms_on_restart_and_blocks_at_limit() {
    let h = Harness::new();
    init_env();
    let session = "auto-goal-session";
    goal::create(session, "finish the objective", Some(2)).unwrap();

    // After a completed turn the hook admits round 1 and queues it in-session.
    assert!(close_gui::automation::maybe_continue_goal(&h.state, session));
    let (task_id, sid, input) = h.next_chat().expect("round 1 chat queued");
    assert_eq!(sid, session);
    assert_eq!(task_id, goal::get(session).unwrap().unwrap().last_round_task_id);
    assert!(input.contains("<goal_round>"));
    assert!(input.contains("Round: 1/2"));
    assert_eq!(goal::get(session).unwrap().unwrap().rounds_started, 1);

    // Simulated restart (process-local activation dropped) -> no continuation.
    goal::disarm_all();
    assert!(!close_gui::automation::maybe_continue_goal(&h.state, session));
    assert!(h.next_chat().is_none());

    // Human resumes; round 2 is admitted; cap is reached and blocked honestly.
    let cur = goal::get(session).unwrap().unwrap();
    let resumed = goal::resume(session, &cur.id, cur.revision).unwrap();
    assert_eq!(resumed.activation(), "armed");
    assert!(close_gui::automation::maybe_continue_goal(&h.state, session));
    let (_, _, input2) = h.next_chat().expect("round 2 chat queued");
    assert!(input2.contains("Round: 2/2"));
    assert!(!close_gui::automation::maybe_continue_goal(&h.state, session));
    let blocked = goal::get(session).unwrap().unwrap();
    assert_eq!(blocked.phase, GoalPhase::Blocked);
    assert_eq!(blocked.blocked_reason.as_ref().unwrap().code, "round-limit");
    assert!(h.next_chat().is_none());
}

#[tokio::test]
async fn workflow_and_ralph_http_run_end_to_end_with_mock_host() {
    let h = Harness::new();
    init_env();
    let host = Arc::new(MockHost { calls: AtomicUsize::new(0) });
    workflow::set_global_host(Some(host));

    let def = json!({
        "name": "http-audit",
        "description": "http workflow",
        "phases": [{"title": "Scan", "detail": ""}],
        "steps": [
            {"id": "scan", "kind": "map", "phase": "Scan", "prompt": "inspect {{item}} for {{args.goal}}", "items": ["a", "b"], "max_concurrency": 2},
            {"id": "sum", "kind": "agent", "depends_on": ["scan"], "prompt": "summarize {{steps.scan}}"}
        ],
        "max_agents": 4
    });
    let (status, saved) = h.post("/api/workflows", def).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["definition"]["name"], "http-audit");

    let (status, listed) = h.get("/api/workflows").await;
    assert_eq!(status, StatusCode::OK);
    assert!(listed["definitions"].as_array().unwrap().iter().any(|d| d["name"] == "http-audit"));

    let (status, ran) = h.post("/api/workflows/http-audit/run", json!({"args": {"goal": "audit"}})).await;
    assert_eq!(status, StatusCode::OK, "{ran}");
    assert_eq!(ran["ok"], true);
    assert_eq!(ran["run"]["status"], "completed");
    assert_eq!(ran["run"]["agents_started"], 3);
    let run_id = ran["run"]["id"].as_str().unwrap().to_string();
    let (status, got) = h.get(&format!("/api/workflows/runs/{run_id}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(got["run"]["status"], "completed");
    // Plan ledger linkage: one item per step, all completed.
    let plan = close_core::plan_ledger::list_for(&format!("workflow:{run_id}"));
    assert_eq!(plan.items.len(), 2);
    assert!(plan.items.iter().all(|i| i.status == close_core::plan_ledger::TodoStatus::Completed));

    // Ralph through HTTP with the same host.
    let (status, ralph) = h
        .post("/api/workflows/ralph", json!({"objective": "finish migration", "max_rounds": 5, "session_id": "ralph-s1"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{ralph}");
    assert_eq!(ralph["result"]["status"], "complete");
    assert_eq!(ralph["result"]["rounds_started"], 2);
    let task_id = ralph["result"]["workflow_task_id"].as_str().unwrap().to_string();
    let plan = close_core::plan_ledger::list_for(&task_id);
    assert_eq!(plan.items.len(), 2);
    assert!(plan.items.iter().all(|i| i.status == close_core::plan_ledger::TodoStatus::Completed));

    // Invalid definition (cycle) is rejected.
    let bad = json!({
        "name": "bad-cycle",
        "steps": [
            {"id": "a", "kind": "agent", "prompt": "x", "depends_on": ["b"]},
            {"id": "b", "kind": "agent", "prompt": "y", "depends_on": ["a"]}
        ]
    });
    let (status, err) = h.post("/api/workflows", bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(err["error"], "WORKFLOW_INVALID");

    let (status, deleted) = h.delete("/api/workflows/http-audit").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(deleted["deleted"], "http-audit");
    workflow::set_global_host(None);
}

#[test]
fn background_workflow_tool_registers_and_settles_a_bg_job() {
    let h = Harness::new();
    init_env();
    close_core::automation::set_current_session("wf-bg-session");
    let tools = close_gui::tool_surface::build_shared_registry(h.state.clone(), Arc::new(ProviderRegistry::new()));
    // install_workflow_runtime set the real host; swap in a deterministic one
    // for this test while keeping the DbWorkflowJobSink installed.
    workflow::set_global_host(Some(Arc::new(MockHost { calls: AtomicUsize::new(0) })));
    let tool = tools.read().tool("workflow").expect("workflow tool registered");
    let out = tool
        .run(json!({
            "definition": "inline",
            "meta": {"name": "bg-job-demo"},
            "steps": [{"id": "a", "kind": "agent", "prompt": "hello bg"}],
            "run_in_background": true
        }))
        .expect("background workflow accepted");
    let parsed: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["kind"], "background");
    let job_id = parsed["jobId"].as_str().unwrap().to_string();
    let mut waited = 0;
    let mut row = None;
    while waited < 300 {
        if let Some(r) = h.state.db.bg_get(&job_id).unwrap() {
            if r.status == "succeeded" || r.status == "failed" {
                row = Some(r);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
        waited += 1;
    }
    let row = row.expect("background workflow job must settle");
    assert_eq!(row.kind, "workflow");
    assert_eq!(row.status, "succeeded");
    assert!(row.summary.as_deref().unwrap_or("").contains("agent-"));
    workflow::set_global_host(None);
}
