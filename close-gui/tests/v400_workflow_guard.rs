//! v4.0.0 (P0-1 / P1-5) — RuntimeWorkflowHost guard, approval, sandbox and
//! workspace regression tests.
//!
//! Every front end installs this host, so these tests pin the cross-module
//! wiring: workflow shell/tool steps go through the same registry guard,
//! approval, intercept and confinement pipeline as a model-direct tool call,
//! writes are journaled under the run's task id, and steps run in the workflow
//! workspace instead of the process current_dir.

use std::sync::{Arc, OnceLock};

use serde_json::{json, Value};

use close_core::automation::workflow::{
    self, RunOptions, RunStatus, WorkflowDefinition, WorkflowStep,
};
use close_core::provider::ProviderRegistry;
use close_core::tool::ToolRegistry;
use close_core::tool_pipeline::ToolGuards;
use close_gui::automation::{session_workspace, RuntimeWorkflowHost};
use close_gui::db::Db;
use close_gui::state::ServerState;

fn init_env() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        let pid = std::process::id();
        let base = std::env::temp_dir().join(format!("close-v400-wf-guard-{pid}"));
        let data = base.join("data");
        let home = base.join("home");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
        std::env::set_var("CLOSE_CODE_HOME", &home);
    });
}

fn guarded_host(guards: ToolGuards) -> RuntimeWorkflowHost {
    let reg = ToolRegistry::new();
    close_core::tools::register_builtins(&reg);
    reg.set_guards(guards);
    RuntimeWorkflowHost {
        providers: Arc::new(ProviderRegistry::new()),
        tools: Arc::new(parking_lot::RwLock::new(reg)),
        provider_id: String::new(),
    }
}

fn shell_def(command: &str) -> WorkflowDefinition {
    WorkflowDefinition {
        name: "guard-shell".into(),
        description: String::new(),
        when_to_use: String::new(),
        phases: vec![],
        steps: vec![WorkflowStep {
            id: "s".into(),
            kind: "shell".into(),
            phase: None,
            prompt: String::new(),
            tool: String::new(),
            args: Value::Null,
            command: command.into(),
            script: String::new(),
            cwd: None,
            depends_on: vec![],
            items: vec![],
            max_concurrency: None,
        }],
        max_agents: None,
        builtin: false,
    }
}

fn tool_def(tool: &str, args: Value) -> WorkflowDefinition {
    WorkflowDefinition {
        name: "guard-tool".into(),
        description: String::new(),
        when_to_use: String::new(),
        phases: vec![],
        steps: vec![WorkflowStep {
            id: "t".into(),
            kind: "tool".into(),
            phase: None,
            prompt: String::new(),
            tool: tool.into(),
            args,
            command: String::new(),
            script: String::new(),
            cwd: None,
            depends_on: vec![],
            items: vec![],
            max_concurrency: None,
        }],
        max_agents: None,
        builtin: false,
    }
}

fn run(def: &WorkflowDefinition, host: &RuntimeWorkflowHost, cwd: &str, session: &str) -> workflow::WorkflowRunRecord {
    let opts = RunOptions {
        session_id: session.into(),
        cwd: cwd.into(),
        ..Default::default()
    };
    workflow::execute_definition(def, &Value::Null, &opts, host).unwrap()
}

#[cfg(unix)]

#[test]
fn workflow_shell_runs_in_the_workflow_workspace() {
    init_env();
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().canonicalize().unwrap();
    let host = guarded_host(ToolGuards::default());
    let rec = run(&shell_def("pwd"), &host, &ws_path.to_string_lossy(), "wf-ws");
    assert_eq!(rec.status, RunStatus::Completed, "error: {:?}", rec.error);
    let out = rec.steps[0].output.as_str().unwrap();
    let printed = out
        .lines()
        .skip_while(|l| *l != "stdout:")
        .nth(1)
        .unwrap_or("")
        .trim()
        .to_string();
    assert_eq!(
        std::fs::canonicalize(&printed).unwrap(),
        ws_path,
        "shell step must run in the workflow workspace, got {out:?}"
    );
}

#[cfg(unix)]

#[test]
fn workflow_shell_chaining_keeps_stdout_lines_that_look_like_envelope_markers() {
    init_env();
    let host = guarded_host(ToolGuards::default());
    // Each single-line marker is dangerous to a line-based envelope parser:
    // the old shell_template_value stopped at the very first line and handed
    // the next step an empty template value.
    for (tag, command, expected) in [
        ("stderr", "echo stderr:", "BEGINstderr:END"),
        ("journal", "echo '[journal] fake'", "BEGIN[journal] fakeEND"),
        ("sandbox", "echo '[sandbox fake'", "BEGIN[sandbox fakeEND"),
    ] {
        let ws = tempfile::tempdir().unwrap();
        let def = WorkflowDefinition {
            name: "tricky-stdout".into(),
            description: String::new(),
            when_to_use: String::new(),
            phases: vec![],
            steps: vec![
                WorkflowStep {
                    id: "one".into(),
                    kind: "shell".into(),
                    phase: None,
                    prompt: String::new(),
                    tool: String::new(),
                    args: Value::Null,
                    command: command.into(),
                    script: String::new(),
                    cwd: None,
                    depends_on: vec![],
                    items: vec![],
                    max_concurrency: None,
                },
                WorkflowStep {
                    id: "two".into(),
                    kind: "shell".into(),
                    phase: None,
                    prompt: String::new(),
                    tool: String::new(),
                    args: Value::Null,
                    command: "echo BEGIN{{steps.one}}END".into(),
                    script: String::new(),
                    cwd: None,
                    depends_on: vec!["one".into()],
                    items: vec![],
                    max_concurrency: None,
                },
            ],
            max_agents: None,
            builtin: false,
        };
        let rec = run(&def, &host, &ws.path().to_string_lossy(), &format!("wf-tricky-{tag}"));
        assert_eq!(rec.status, RunStatus::Completed, "{tag}: error: {:?}", rec.error);
        let out = rec.steps[1].output.as_str().unwrap();
        assert!(
            out.contains(expected),
            "{tag}: chained stdout was truncated at an envelope-like line: {out:?}"
        );
    }
}

#[test]
fn workflow_shell_step_is_refused_by_tool_guard_deny() {
    init_env();
    let ws = tempfile::tempdir().unwrap();
    let host = guarded_host(ToolGuards::new(vec![], vec!["run_shell".into()], vec![], vec![], vec![]));
    let rec = run(
        &shell_def("echo RAN > marker.txt"),
        &host,
        &ws.path().to_string_lossy(),
        "wf-deny-shell",
    );
    assert_eq!(rec.status, RunStatus::Failed);
    let err = rec.error.unwrap_or_default();
    assert!(err.contains("TOOL_GUARD_DENIED"), "expected guard deny, got {err}");
    assert!(!ws.path().join("marker.txt").exists(), "denied shell must not run");
}

#[cfg(unix)]

#[test]
fn workflow_tool_step_is_refused_by_tool_guard_and_writes_are_journaled() {
    init_env();
    let ws = tempfile::tempdir().unwrap();
    let ws_path = ws.path().canonicalize().unwrap();
    let target = ws_path.join("journaled.txt");

    let deny_host = guarded_host(ToolGuards::new(
        vec![],
        vec!["write_file".into()],
        vec![],
        vec![],
        vec![],
    ));
    let rec = run(
        &tool_def("write_file", json!({ "path": target.to_string_lossy(), "content": "denied" })),
        &deny_host,
        &ws_path.to_string_lossy(),
        "wf-deny-write",
    );
    assert_eq!(rec.status, RunStatus::Failed);
    let err = rec.error.unwrap_or_default();
    assert!(err.contains("TOOL_GUARD_DENIED"), "expected guard deny, got {err}");
    assert!(!target.exists(), "denied write must not create the file");

    let allow_host = guarded_host(ToolGuards::default());
    let rec_ok = run(
        &tool_def("write_file", json!({ "path": target.to_string_lossy(), "content": "allowed" })),
        &allow_host,
        &ws_path.to_string_lossy(),
        "wf-write",
    );
    assert_eq!(rec_ok.status, RunStatus::Completed, "error: {:?}", rec_ok.error);
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "allowed");
    // I2: the write is journaled under the workflow run's task id so undo can
    // roll it back; the task id is recorded on the run.
    assert_eq!(rec_ok.task_id, format!("workflow:{}", rec_ok.id));
    let manifest = close_core::journal::load_manifest(&rec_ok.task_id)
        .expect("workflow write must leave an undo manifest");
    assert!(
        manifest
            .changes
            .iter()
            .any(|c| c.kind == "created" && c.path == target),
        "manifest must record the created file: {:?}",
        manifest.changes
    );
}

#[test]
fn workflow_shell_ask_rule_fails_closed_without_an_approval_channel() {
    init_env();
    let ws = tempfile::tempdir().unwrap();
    let host = guarded_host(ToolGuards::new(vec![], vec![], vec!["run_shell".into()], vec![], vec![]));
    let rec = close_core::approval::with_router(None, || {
        run(
            &shell_def("echo RAN > asked.txt"),
            &host,
            &ws.path().to_string_lossy(),
            "wf-ask-shell",
        )
    });
    assert_eq!(rec.status, RunStatus::Failed);
    let err = rec.error.unwrap_or_default();
    assert!(
        err.contains("APPROVAL_UNAVAILABLE"),
        "expected fail-closed approval refusal, got {err}"
    );
    assert!(!ws.path().join("asked.txt").exists(), "unapproved shell must not run");
}

#[test]
fn session_workspace_prefers_recorded_session_cwd_over_process_cwd() {
    init_env();
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open_at(&dir.path().join("ws.db")).unwrap();
    let state = Arc::new(ServerState::headless(db));
    state
        .db
        .create_session("s-ws", "Workspace test", "2026-01-01T00:00:00Z")
        .unwrap();
    let cwd = dir.path().join("project");
    std::fs::create_dir_all(&cwd).unwrap();
    state
        .db
        .set_session_cwd("s-ws", &cwd.to_string_lossy())
        .unwrap();
    assert_eq!(
        session_workspace(&state, Some("s-ws")),
        cwd.to_string_lossy().to_string()
    );
}
