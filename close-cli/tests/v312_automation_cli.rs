//! v3.1.2 — CLI automation surface end-to-end (process-level).
//!
//! Every test drives the real close binary in an isolated data/home directory.
//! Only std + serde_json are used, so this file also compiles against the
//! baseline tree and fails there (unknown subcommand) as a regression probe.

use std::path::PathBuf;
use std::process::Command;

use serde_json::Value;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_close")
}

struct Env {
    _dir: tempfile::TempDir,
    data: PathBuf,
    home: PathBuf,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    Env { _dir: dir, data, home }
}

fn run(e: &Env, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(bin())
        .args(args)
        .env("CLOSE_CODE_DATA_DIR", &e.data)
        .env("CLOSE_CODE_HOME", &e.home)
        .env("NO_COLOR", "1")
        .output()
        .expect("spawn close");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn run_json(e: &Env, args: &[&str]) -> Value {
    let (ok, stdout, stderr) = run(e, args);
    assert!(ok, "command failed: {args:?}\nstdout: {stdout}\nstderr: {stderr}");
    serde_json::from_str(&stdout).unwrap_or_else(|err| panic!("not JSON ({err}): {stdout}\nstderr: {stderr}"))
}

#[test]
fn schedule_cli_create_list_view_pause_resume_run_history_delete() {
    let e = env();
    let created = run_json(
        &e,
        &[
            "schedule", "create", "--title", "Ping", "--prompt", "hello scheduler",
            "--every", "60", "--target", "this_session", "--session", "s-cli", "--json",
        ],
    );
    let id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["status"], "active");
    assert_eq!(created["kind"], "every");
    assert_eq!(created["target"]["sessionId"], "s-cli");
    assert!(created["scheduledAt"].as_str().unwrap().ends_with('Z'));

    let listed = run_json(&e, &["schedule", "list", "--json"]);
    assert!(listed["items"].as_array().unwrap().iter().any(|t| t["id"] == id.as_str()));
    assert_eq!(listed["total"], 1);

    let viewed = run_json(&e, &["schedule", "view", &id, "--json"]);
    assert_eq!(viewed["title"], "Ping");

    let paused = run_json(&e, &["schedule", "edit", &id, "--pause", "--json"]);
    assert_eq!(paused["status"], "paused");
    let active_only = run_json(&e, &["schedule", "list", "--active", "--json"]);
    assert_eq!(active_only["total"], 0);
    let inactive = run_json(&e, &["schedule", "list", "--inactive", "--json"]);
    assert_eq!(inactive["total"], 1);
    let resumed = run_json(&e, &["schedule", "edit", &id, "--resume", "--json"]);
    assert_eq!(resumed["status"], "active");

    // Run now persists the prompt into the target session and a bg_jobs row.
    let tick = run_json(&e, &["schedule", "tick", "--json"]);
    // Not due yet (every 60s) -> zero deliveries.
    assert_eq!(tick["delivered"], 0);
    let ran = run_json(&e, &["schedule", "run", &id, "--json"]);
    assert_eq!(ran["id"], id.as_str());
    let history = run_json(&e, &["schedule", "history", &id, "--json"]);
    assert_eq!(history["deliveries"].as_array().unwrap().len(), 1);
    assert_eq!(history["deliveries"][0]["targetSessionId"], "s-cli");
    let jobs = run_json(&e, &["jobs", "--json"]);
    assert!(jobs.as_array().unwrap().iter().any(|j| j["kind"] == "schedule"), "{jobs}");

    let deleted = run_json(&e, &["schedule", "delete", &id, "--json"]);
    assert_eq!(deleted["deleted"], true);
    let (ok, _, stderr) = run(&e, &["schedule", "view", &id, "--json"]);
    assert!(!ok, "deleted task must not be viewable");
    assert!(stderr.contains("schedule_not_found"), "{stderr}");
}

#[test]
fn goal_cli_create_show_edit_pause_resume_complete_clear() {
    let e = env();
    let created = run_json(
        &e,
        &["goal", "create", "ship the release", "--max-rounds", "3", "--session", "g-cli", "--json"],
    );
    assert_eq!(created["phase"], "active");
    assert_eq!(created["activation"], "armed");
    assert_eq!(created["maxGoalRounds"], 3);

    let shown = run_json(&e, &["goal", "show", "--session", "g-cli", "--json"]);
    assert_eq!(shown["goal"]["objective"], "ship the release");

    let paused = run_json(&e, &["goal", "pause", "--session", "g-cli", "--json"]);
    assert_eq!(paused["phase"], "paused");
    let resumed = run_json(&e, &["goal", "resume", "--session", "g-cli", "--json"]);
    assert_eq!(resumed["phase"], "active");
    let edited = run_json(&e, &["goal", "edit", "ship v3.1.2", "--max-rounds", "5", "--session", "g-cli", "--json"]);
    assert_eq!(edited["objective"], "ship v3.1.2");
    assert_eq!(edited["maxGoalRounds"], 5);
    let done = run_json(&e, &["goal", "complete", "--session", "g-cli", "--json"]);
    assert_eq!(done["phase"], "complete");
    let cleared = run_json(&e, &["goal", "clear", "--session", "g-cli", "--json"]);
    assert_eq!(cleared["cleared"], true);
    let after = run_json(&e, &["goal", "show", "--session", "g-cli", "--json"]);
    assert!(after["goal"].is_null());

    // Blocked transition with a reason.
    run_json(&e, &["goal", "create", "blocked one", "--session", "g-cli2", "--json"]);
    let blocked = run_json(&e, &["goal", "block", "--code", "waiting", "--message", "needs key", "--session", "g-cli2", "--json"]);
    assert_eq!(blocked["phase"], "blocked");
    assert_eq!(blocked["blockedReason"]["code"], "waiting");
}

#[test]
fn team_cli_dag_claim_complete_reassign_and_errors() {
    let e = env();
    let t1 = run_json(
        &e,
        &["team", "create", "--subject", "Design", "--description", "write spec", "--write-scope", "src/a", "--root", "team-cli", "--json"],
    );
    assert_eq!(t1["id"], "task-1");
    let t2 = run_json(
        &e,
        &["team", "create", "--subject", "Build", "--description", "code it", "--blocked-by", "task-1", "--root", "team-cli", "--json"],
    );
    assert_eq!(t2["id"], "task-2");
    assert_eq!(t2["ready"], false);

    // Blocked task cannot be claimed.
    let (ok, _, stderr) = run(&e, &["team", "claim", "task-2", "--expected-revision", "1", "--root", "team-cli", "--json"]);
    assert!(!ok, "claim on blocked task must fail");
    assert!(stderr.contains("TEAM_TASK_BLOCKED"), "{stderr}");

    let claimed = run_json(&e, &["team", "claim", "task-1", "--expected-revision", "1", "--root", "team-cli", "--json"]);
    assert_eq!(claimed["status"], "in_progress");
    let done = run_json(&e, &["team", "complete", "task-1", "--expected-revision", "2", "--root", "team-cli", "--json"]);
    assert_eq!(done["status"], "completed");

    let listed = run_json(&e, &["team", "list", "--root", "team-cli", "--ready", "true", "--json"]);
    let tasks = listed["tasks"].as_array().unwrap();
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0]["id"], "task-2");

    // Root reassigns task-2 to agent-1; agent-1 completes it.
    let reassigned = run_json(
        &e,
        &["team", "update", "task-2", "--expected-revision", "1", "--action", "reassign", "--owner", "agent-1", "--root", "team-cli", "--json"],
    );
    assert_eq!(reassigned["status"], "in_progress");
    assert_eq!(reassigned["owner"], "agent-1");
    let completed = run_json(
        &e,
        &["team", "update", "task-2", "--expected-revision", "2", "--action", "complete", "--caller", "agent-1", "--root", "team-cli", "--json"],
    );
    assert_eq!(completed["status"], "completed");

    // Stale revision reported honestly.
    let (ok, _, stderr) = run(&e, &["team", "reopen", "task-2", "--expected-revision", "2", "--root", "team-cli", "--json"]);
    assert!(!ok);
    assert!(stderr.contains("TEAM_TASK_STALE_REVISION"), "{stderr}");
}

#[test]
fn workflow_cli_definitions_save_show_delete() {
    let e = env();
    let listed = run_json(&e, &["workflow", "list", "--json"]);
    assert!(listed["definitions"].as_array().unwrap().iter().any(|d| d["name"] == "ralph-loop" && d["builtin"] == true));
    let shown = run_json(&e, &["workflow", "show", "ralph-loop", "--json"]);
    assert_eq!(shown["builtin"], true);
    assert!(!shown["steps"].as_array().unwrap().is_empty());

    let file = e._dir.path().join("wf.json");
    std::fs::write(
        &file,
        r#"{
          "name": "cli-demo",
          "description": "cli saved definition",
          "steps": [
            {"id": "one", "kind": "shell", "command": "echo hi"}
          ]
        }"#,
    )
    .unwrap();
    let saved = run_json(&e, &["workflow", "save", file.to_str().unwrap(), "--json"]);
    assert_eq!(saved["name"], "cli-demo");
    let list2 = run_json(&e, &["workflow", "list", "--json"]);
    assert!(list2["definitions"].as_array().unwrap().iter().any(|d| d["name"] == "cli-demo"));
    let got = run_json(&e, &["workflow", "show", "cli-demo", "--json"]);
    assert_eq!(got["description"], "cli saved definition");
    let deleted = run_json(&e, &["workflow", "delete", "cli-demo", "--json"]);
    assert_eq!(deleted["deleted"], "cli-demo");
    let (ok, _, stderr) = run(&e, &["workflow", "show", "cli-demo", "--json"]);
    assert!(!ok);
    assert!(stderr.contains("WORKFLOW_NOT_FOUND"), "{stderr}");

    // Built-in cannot be deleted.
    let (ok, _, stderr) = run(&e, &["workflow", "delete", "ralph-loop", "--json"]);
    assert!(!ok);
    assert!(stderr.contains("built-in"), "{stderr}");
}

#[test]
fn webhook_cli_create_trigger_notifications_edit_test_delete() {
    let e = env();
    let created = run_json(
        &e,
        &[
            "webhook", "create", "--name", "cli-hook", "--secret", "s3cret", "--action", "notify",
            "--message", "hi {{payload.name}}", "--title", "Hello {{payload.name}}", "--json",
        ],
    );
    let id = created["id"].as_str().unwrap().to_string();
    assert_eq!(created["hasSecret"], true);
    assert!(created.get("secret").is_none(), "secret must stay out of CLI JSON");

    let triggered = run_json(&e, &["webhook", "trigger", &id, "--body", r#"{"name":"ada"}"#, "--event", "delivery", "--json"]);
    assert_eq!(triggered["action"], "notify");
    assert_eq!(triggered["notification"]["title"], "Hello ada");
    assert_eq!(triggered["notification"]["message"], "hi ada");

    let notices = run_json(&e, &["webhook", "notifications", "--json"]);
    assert_eq!(notices["unread"], 1);
    let read = run_json(&e, &["webhook", "read", "--all", "--json"]);
    assert_eq!(read["read"], 1);
    let unread = run_json(&e, &["webhook", "notifications", "--unread", "--json"]);
    assert!(unread["notifications"].as_array().unwrap().is_empty());

    let disabled = run_json(&e, &["webhook", "edit", &id, "--disable", "--json"]);
    assert_eq!(disabled["enabled"], false);
    let enabled = run_json(&e, &["webhook", "edit", &id, "--enable", "--json"]);
    assert_eq!(enabled["enabled"], true);

    let tested = run_json(&e, &["webhook", "test", &id, "--json"]);
    assert_eq!(tested["action"], "notify");
    let listed = run_json(&e, &["webhook", "list", "--json"]);
    assert!(listed["rules"].as_array().unwrap().iter().any(|r| r["id"] == id.as_str()));

    let deleted = run_json(&e, &["webhook", "delete", &id, "--json"]);
    assert_eq!(deleted["deleted"], true);
    let after = run_json(&e, &["webhook", "list", "--json"]);
    assert!(after["rules"].as_array().unwrap().is_empty());
}


#[test]
fn workflow_cli_runs_shell_definition_and_records_run() {
    let e = env();
    let file = e._dir.path().join("echo-flow.json");
    std::fs::write(
        &file,
        r#"{
          "name": "echo-flow",
          "description": "shell only",
          "steps": [
            {"id": "one", "kind": "shell", "command": "echo hello-flow"},
            {"id": "two", "kind": "shell", "command": "echo {{steps.one}} world", "depends_on": ["one"]}
          ]
        }"#,
    )
    .unwrap();
    let saved = run_json(&e, &["workflow", "save", file.to_str().unwrap(), "--json"]);
    assert_eq!(saved["name"], "echo-flow");

    let ran = run_json(&e, &["workflow", "run", "echo-flow", "--session", "wf-cli-session", "--json"]);
    assert_eq!(ran["status"], "completed", "{ran}");
    assert_eq!(ran["agents_started"], 0);
    let result = ran["result"].as_str().unwrap_or("");
    assert!(result.contains("hello-flow"), "result: {ran}");
    let run_id = ran["id"].as_str().unwrap().to_string();

    let runs = run_json(&e, &["workflow", "runs", "--json"]);
    assert!(runs.as_array().unwrap().iter().any(|r| r["id"] == run_id.as_str()));
    let one = run_json(&e, &["workflow", "runs", &run_id, "--json"]);
    assert_eq!(one["workflow"], "echo-flow");
    assert_eq!(one["status"], "completed");
}

#[test]
fn goal_cli_drive_runs_a_real_round_with_mock_provider_and_blocks_at_limit() {
    let e = env();
    run_json(&e, &["goal", "create", "finish via cli", "--max-rounds", "1", "--session", "g-drive", "--json"]);
    let report = run_json(
        &e,
        &["goal", "drive", "--session", "g-drive", "--provider", "mock", "--rounds", "5", "--json"],
    );
    assert_eq!(report["stop"], "round_limit", "{report}");
    assert_eq!(report["rounds_admitted"], 1);
    assert_eq!(report["goal"]["phase"], "blocked");
    assert_eq!(report["goal"]["blocked_reason"]["code"], "round-limit");
    assert_eq!(report["goal"]["rounds_started"], 1);
}

#[test]
fn webhook_cli_create_session_action_persists_a_real_session_and_job() {
    let e = env();
    let created = run_json(
        &e,
        &[
            "webhook", "create", "--name", "spawner", "--secret", "cli-test-secret",
            "--action", "create_session",
            "--title", "Hook {{payload.name}}", "--prompt", "handle {{payload.name}}", "--json",
        ],
    );
    let id = created["id"].as_str().unwrap().to_string();
    let out = run_json(&e, &["webhook", "trigger", &id, "--body", r#"{"name":"zoe"}"#, "--json"]);
    assert_eq!(out["action"], "create_session");
    let sid = out["result"]["sessionId"].as_str().unwrap();
    assert!(!sid.is_empty());
    let sessions = run_json(&e, &["session", "list", "--json"]);
    assert!(
        sessions.as_array().unwrap().iter().any(|s| s["id"] == sid),
        "triggered session must exist: {sessions}"
    );
    let jobs = run_json(&e, &["jobs", "--json"]);
    assert!(jobs.as_array().unwrap().iter().any(|j| j["kind"] == "webhook"), "{jobs}");
}
