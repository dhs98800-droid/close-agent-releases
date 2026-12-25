//! v3.1.2 — model-facing automation tools end-to-end.
//!
//! Drives the REAL registered tools (via register_builtins) against the real
//! durable stores, with a deterministic WorkflowHost double for workflow/ralph.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use close_core::automation::goal;
use close_core::automation::workflow::{self, AgentCall, WorkflowHost, WorkflowJobSink};
use close_core::tool::ToolRegistry;
use close_core::tools::register_builtins;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn isolate(tag: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let _ = tag;
    std::env::set_var("CLOSE_CODE_DATA_DIR", dir.path());
    dir
}

fn call(reg: &ToolRegistry, name: &str, args: Value) -> anyhow::Result<String> {
    let tool = reg.tool(name).unwrap_or_else(|| panic!("tool {name} not registered"));
    tool.run(args)
}

struct MockHost {
    agent_calls: AtomicUsize,
}

impl WorkflowHost for MockHost {
    fn run_agent(&self, call: &AgentCall) -> Result<String, String> {
        self.agent_calls.fetch_add(1, Ordering::SeqCst);
        if call.prompt.contains("hello") {
            return Ok("ok-response".into());
        }
        if call.prompt.contains("Round: 1/") {
            return Ok(json!({
                "status": "continue",
                "summary": "round one done",
                "evidence": [],
                "nextSteps": ["round two"],
                "blocker": ""
            })
            .to_string());
        }
        if call.prompt.contains("Round: 2/") {
            return Ok(json!({
                "status": "complete",
                "summary": "all done",
                "evidence": ["tests pass"],
                "nextSteps": [],
                "blocker": ""
            })
            .to_string());
        }
        Err(format!("unexpected agent prompt: {}", call.prompt))
    }
    fn run_tool(&self, name: &str, args: &Value, _cwd: &str) -> Result<String, String> {
        Ok(format!("tool:{name}:{}", args["tenet"]))
    }
}

struct MockSink {
    registered: AtomicUsize,
    finished: Arc<Mutex<Option<(bool, String)>>>,
}

impl WorkflowJobSink for MockSink {
    fn register(&self, _run_id: &str, _workflow: &str, _session_id: &str) -> Result<String, String> {
        self.registered.fetch_add(1, Ordering::SeqCst);
        Ok("job-test-1".into())
    }
    fn finish(&self, _job_id: &str, _run_id: &str, ok: bool, summary: &str) {
        *self.finished.lock().unwrap() = Some((ok, summary.to_string()));
    }
}

#[test]
fn schedule_goal_team_workflow_ralph_tools_work_end_to_end() {
    let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _dir = isolate("tools");
    let reg = ToolRegistry::new();
    register_builtins(&reg);
    close_core::automation::set_current_session("auto-session");
    close_core::automation::set_current_agent("root");

    // ---- schedule tools ----
    let created: Value = serde_json::from_str(
        &call(
            &reg,
            "schedule_create",
            json!({
                "title": "standup",
                "prompt": "summarize",
                "timing": {"kind": "every", "every_seconds": 60},
                "target": "this_session"
            }),
        )
        .unwrap(),
    )
    .unwrap();
    let sch_id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["status"], "active");
    assert_eq!(created["kind"], "every");
    assert_eq!(created["target"]["kind"], "session");
    assert_eq!(created["target"]["sessionId"], "auto-session");
    assert!(created["scheduledAtLocal"].as_str().unwrap().contains('T'));

    let listed: Value = serde_json::from_str(&call(&reg, "schedule_list", json!({})).unwrap()).unwrap();
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    assert_eq!(listed["items"][0]["id"], sch_id);

    let viewed: Value = serde_json::from_str(&call(&reg, "schedule_view", json!({"id": sch_id})).unwrap()).unwrap();
    assert_eq!(viewed["id"], sch_id);

    let notfound: Value = serde_json::from_str(&call(&reg, "schedule_view", json!({"id": "nope"})).unwrap()).unwrap();
    assert_eq!(notfound["code"], "schedule_not_found");

    let paused: Value = serde_json::from_str(
        &call(
            &reg,
            "schedule_edit",
            json!({"id": sch_id, "action": "update", "active": false, "expectedUpdatedAt": created["updatedAt"]}),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(paused["status"], "paused");

    let conflict: Value = serde_json::from_str(
        &call(
            &reg,
            "schedule_edit",
            json!({"id": sch_id, "action": "update", "active": true, "expectedUpdatedAt": created["updatedAt"]}),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(conflict["code"], "schedule_conflict");

    let resumed: Value = serde_json::from_str(
        &call(
            &reg,
            "schedule_edit",
            json!({"id": sch_id, "action": "update", "active": true}),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(resumed["status"], "active");

    let deleted: Value = serde_json::from_str(
        &call(&reg, "schedule_edit", json!({"id": sch_id, "action": "delete"})).unwrap(),
    )
    .unwrap();
    assert_eq!(deleted["deleted"], true);

    // ---- goal tools ----
    let empty: Value = serde_json::from_str(&call(&reg, "get_goal", json!({})).unwrap()).unwrap();
    assert!(empty["goal"].is_null());
    let g: Value = serde_json::from_str(
        &call(&reg, "create_goal", json!({"objective": "ship the release", "max_goal_rounds": 5})).unwrap(),
    )
    .unwrap();
    assert_eq!(g["goal"]["phase"], "active");
    assert_eq!(g["activation"], "armed");
    let gid = g["goal"]["id"].as_str().unwrap().to_string();
    let rev = g["goal"]["revision"].as_u64().unwrap();

    let edited: Value = serde_json::from_str(
        &call(&reg, "update_goal", json!({"goal_id": gid, "revision": rev, "action": "edit", "objective": "ship v3.1.2"})).unwrap(),
    )
    .unwrap();
    assert_eq!(edited["goal"]["objective"], "ship v3.1.2");
    let rev = edited["goal"]["revision"].as_u64().unwrap();
    let paused_g: Value = serde_json::from_str(
        &call(&reg, "update_goal", json!({"goal_id": gid, "revision": rev, "action": "pause"})).unwrap(),
    )
    .unwrap();
    assert_eq!(paused_g["goal"]["phase"], "paused");
    let rev = paused_g["goal"]["revision"].as_u64().unwrap();
    // The model cannot resume a paused goal.
    let err = call(&reg, "update_goal", json!({"goal_id": gid, "revision": rev, "action": "resume"})).unwrap_err();
    assert!(err.to_string().contains("GOAL_TOOL_RESUME_PAUSED"), "{err}");

    // Human resume (core) re-arms; blocked threshold enforced inside a goal round.
    goal::resume("auto-session", &gid, rev).unwrap();
    assert!(goal::admit_round("auto-session").unwrap().is_some());
    let cur = goal::get("auto-session").unwrap().unwrap();
    close_core::automation::set_current_goal_round(Some(&gid));
    let err = call(
        &reg,
        "update_goal",
        json!({"goal_id": gid, "revision": cur.revision, "action": "blocked", "blocked_reason": "stuck"}),
    )
    .unwrap_err();
    assert!(err.to_string().contains("GOAL_TOOL_BLOCK_THRESHOLD"), "{err}");
    goal::admit_round("auto-session").unwrap();
    goal::admit_round("auto-session").unwrap();
    let cur = goal::get("auto-session").unwrap().unwrap();
    let blocked: Value = serde_json::from_str(
        &call(
            &reg,
            "update_goal",
            json!({"goal_id": gid, "revision": cur.revision, "action": "blocked", "blocked_reason": "missing credential"}),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(blocked["goal"]["phase"], "blocked");
    assert_eq!(blocked["goal"]["blockedReason"]["code"], "model-reported");
    assert_eq!(blocked["activation"], "disarmed");
    close_core::automation::set_current_goal_round(None);

    // ---- team task DAG tools ----
    close_core::automation::set_current_session("team-root");
    let t1: Value = serde_json::from_str(
        &call(
            &reg,
            "team_task_create",
            json!({"subject": "Design", "description": "write the spec", "write_scopes": ["src/design"]}),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(t1["id"], "task-1");
    let t2: Value = serde_json::from_str(
        &call(
            &reg,
            "team_task_create",
            json!({"subject": "Build", "description": "implement", "blocked_by": ["task-1"], "write_scopes": ["src/build"]}),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(t2["ready"], false);
    let err = call(&reg, "team_task_update", json!({"task_id": "task-2", "expected_revision": 1, "action": "claim"})).unwrap_err();
    assert!(err.to_string().contains("TEAM_TASK_BLOCKED"), "{err}");

    let claimed: Value = serde_json::from_str(
        &call(&reg, "team_task_update", json!({"task_id": "task-1", "expected_revision": 1, "action": "claim"})).unwrap(),
    )
    .unwrap();
    assert_eq!(claimed["status"], "in_progress");
    assert_eq!(claimed["owner"], "root");
    let done: Value = serde_json::from_str(
        &call(&reg, "team_task_update", json!({"task_id": "task-1", "expected_revision": 2, "action": "complete"})).unwrap(),
    )
    .unwrap();
    assert_eq!(done["status"], "completed");

    let ready: Value = serde_json::from_str(
        &call(&reg, "team_task_list", json!({"ready": true})).unwrap(),
    )
    .unwrap();
    assert_eq!(ready["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(ready["tasks"][0]["id"], "task-2");
    let got: Value = serde_json::from_str(&call(&reg, "team_task_get", json!({"task_id": "task-2"})).unwrap()).unwrap();
    assert_eq!(got["ready"], true);
    at_root_complete(&reg);

    // ---- workflow + ralph tools ----
    let finished = Arc::new(Mutex::new(None));
    workflow::set_global_host(Some(Arc::new(MockHost { agent_calls: AtomicUsize::new(0) })));
    workflow::set_job_sink(Some(Arc::new(MockSink {
        registered: AtomicUsize::new(0),
        finished: finished.clone(),
    })));

    let wf_out = call(
        &reg,
        "workflow",
        json!({
            "definition": "inline",
            "meta": {"name": "inline-demo", "description": "demo"},
            "steps": [
                {"id": "a", "kind": "agent", "prompt": "hello {{args.who}}"},
                {"id": "b", "kind": "shell", "command": "echo {{steps.a}}"}
            ],
            "args": {"who": "ada"}
        }),
    )
    .unwrap();
    let wf_json: Value = serde_json::from_str(&wf_out).unwrap();
    assert_eq!(wf_json["kind"], "foreground");
    assert_eq!(wf_json["agentsStarted"], 1);
    assert!(wf_json["result"].as_str().unwrap().contains("ok-response"));

    let bg_out = call(
        &reg,
        "workflow",
        json!({
            "definition": "inline",
            "meta": {"name": "bg-demo"},
            "steps": [{"id": "a", "kind": "agent", "prompt": "hello bg"}],
            "run_in_background": true
        }),
    )
    .unwrap();
    let bg_json: Value = serde_json::from_str(&bg_out).unwrap();
    assert_eq!(bg_json["kind"], "background");
    assert_eq!(bg_json["jobId"], "job-test-1");
    let mut waited = 0;
    while finished.lock().unwrap().is_none() && waited < 200 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 1;
    }
    let done = finished.lock().unwrap().clone().expect("background workflow must settle");
    assert!(done.0, "background workflow should succeed: {}", done.1);

    let ralph_out = call(&reg, "ralph", json!({"objective": "finish the migration", "max_rounds": 5})).unwrap();
    let parsed: Value = serde_json::from_str(&ralph_out).unwrap();
    assert_eq!(parsed["status"], "complete");
    assert_eq!(parsed["roundsStarted"], 2);
    assert_eq!(parsed["report"]["summary"], "all done");

    workflow::set_global_host(None);
    workflow::set_job_sink(None);
}

fn at_root_complete(reg: &ToolRegistry) {
    let claimed: Value = serde_json::from_str(
        &call(reg, "team_task_update", json!({"task_id": "task-2", "expected_revision": 1, "action": "claim"})).unwrap(),
    )
    .unwrap();
    assert_eq!(claimed["status"], "in_progress");
    let done: Value = serde_json::from_str(
        &call(reg, "team_task_update", json!({"task_id": "task-2", "expected_revision": 2, "action": "complete"})).unwrap(),
    )
    .unwrap();
    assert_eq!(done["status"], "completed");
    // Stale revision is refused.
    let err = call(reg, "team_task_update", json!({"task_id": "task-2", "expected_revision": 2, "action": "reopen"})).unwrap_err();
    assert!(err.to_string().contains("TEAM_TASK_STALE_REVISION"), "{err}");
}
