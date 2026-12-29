//! v5.2.0 dual-charter regression tests (also used verbatim as baseline
//! reverse probes: every API referenced here exists on both 5.1.1 and 5.2.0).

use close_core::agent::{build_system_prompt_for_wire, Agent, AgentConfig};
use close_core::provider::{ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry, Role};
use close_core::prompts::{DONE_CONTRACT, MAX_STEPS_PROMPT, SUMMARY_TEMPLATE};
use close_core::tool::{Tool, ToolRegistry, ToolSpec};
use close_core::tools::todo_write::{TodoStatus, TodoWriteTool};
use close_core::turn_outcome::{classify, Evidence, FileChange, Terminal};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[test]
fn normal_prompt_has_no_verify_doctrine() {
    let dir = tempfile::tempdir().unwrap();
    let p = build_system_prompt_for_wire(
        close_core::config::AutonomyLevel::Balanced,
        dir.path().to_str().unwrap(),
        "openai",
    );
    for bad in ["Verification and Evidence", "Done means verify", "Self-discipline:", "THINK BEFORE YOU ACT", "CRAFT LOOP"] {
        assert!(!p.contains(bad), "system prompt still contains {bad:?}");
    }
}

#[test]
fn done_contract_marks_reply_end_not_verified() {
    assert!(!DONE_CONTRACT.to_lowercase().contains("verified"), "{DONE_CONTRACT}");
    assert!(DONE_CONTRACT.contains("[DONE] marks only that your reply is finished"), "{DONE_CONTRACT}");
}

#[test]
fn manual_has_no_workflow_chain() {
    let m = close_core::manual::manual_rendered();
    assert!(!m.contains("read -> apply_patch"), "workflow chain still in manual");
    assert!(m.contains("tool_help"));
    assert!(m.to_lowercase().contains("last non-empty line"));
}

struct ScriptWriteThenText {
    calls: AtomicUsize,
    seen: Arc<Mutex<Vec<Vec<close_core::provider::ChatMessage>>>>,
}

impl ModelProvider for ScriptWriteThenText {
    fn id(&self) -> &str { "probe-w" }
    fn model(&self) -> &str { "probe-w-model" }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.seen.lock().unwrap().push(req.messages.clone());
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ModelToolCall {
                    id: "w1".into(),
                    name: "write_file".into(),
                    arguments: json!({"path": "out.txt", "content": "hi"}),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            })
        } else {
            Ok(ChatResponse::text("Wrote out.txt; ready to report."))
        }
    }
}

#[test]
fn loop_write_without_test_file_gets_no_forced_test_or_verify_nudge() {
    let dir = tempfile::tempdir().unwrap();
    let providers = Arc::new(ProviderRegistry::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    providers.register(ScriptWriteThenText { calls: AtomicUsize::new(0), seen: seen.clone() });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    tools.write().register(close_core::tools::write_file::WriteFileTool);
    let agent = Agent::new(providers, tools, AgentConfig {
        provider_id: "probe-w".into(),
        cwd: dir.path().to_str().unwrap().to_string(),
        max_steps: 5,
        journal_enabled: false,
        intercept: close_core::intercept::InterceptMode::Off,
        ..Default::default()
    });
    let _ = agent.run("write a pytest unit test helper").unwrap();
    for msgs in seen.lock().unwrap().iter() {
        for m in msgs {
            for bad in ["Write the tests", "has not been verified", "You wrote tests but have not run", "explicitly requires tests"] {
                assert!(!m.content.contains(bad), "model request contains {bad:?}: {}", m.content);
            }
        }
    }
    let ev = Evidence {
        files: vec![FileChange { path: "out.txt".into(), added: 1, removed: 0 }],
        commands: vec![],
        notes: vec![],
        failures: vec![],
        verified_reads: vec![],
    };
    assert_eq!(classify(Terminal::Done, ev, None).terminal, Terminal::Done, "write without command is not downgraded");
}

struct OneShotDone;
impl ModelProvider for OneShotDone {
    fn id(&self) -> &str { "probe-once" }
    fn model(&self) -> &str { "probe-once" }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        Ok(ChatResponse::text("ok\n[DONE]"))
    }
}

struct CaptureSys;
struct CaptureProvider { seen: Arc<Mutex<Vec<Vec<close_core::provider::ChatMessage>>>> }
impl ModelProvider for CaptureProvider {
    fn id(&self) -> &str { "probe-cap" }
    fn model(&self) -> &str { "probe-cap" }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.seen.lock().unwrap().push(req.messages);
        Ok(ChatResponse::text("ok\n[DONE]"))
    }
}

#[test]
fn plan_ledger_never_injected_into_system_messages() {
    let task_id = "probe-plan-520-task";
    close_core::plan_ledger::reset(task_id);
    TodoWriteTool.run(json!({
        "task_id": task_id,
        "items": [{ "content": "step a", "status": "completed" }]
    })).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let providers = Arc::new(ProviderRegistry::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    providers.register(CaptureProvider { seen: seen.clone() });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(providers, tools, AgentConfig {
        provider_id: "probe-cap".into(),
        task_id: task_id.to_string(),
        cwd: dir.path().to_str().unwrap().to_string(),
        journal_enabled: false,
        intercept: close_core::intercept::InterceptMode::Off,
        ..Default::default()
    });
    let _ = agent.run("hello").unwrap();
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty());
    for msgs in seen.iter() {
        for m in msgs {
            if m.role == Role::System {
                assert!(!m.content.contains("<plan-ledger"), "plan ledger injected into system message: {}", m.content);
                assert!(!m.content.contains("a tick needs evidence"), "{}", m.content);
            }
        }
    }
}

#[test]
fn todo_write_completed_and_structural_without_reason_stored() {
    let task_id = "probe-todo-520-task";
    close_core::plan_ledger::reset(task_id);
    let resolved = close_core::plan_ledger::resolve_task(task_id);
    close_core::plan_ledger::reset(&resolved);
    let out = TodoWriteTool.run(json!({
        "task_id": task_id,
        "items": [{ "content": "s1", "status": "completed" }]
    })).expect("todo write succeeds").to_string();
    assert!(!out.contains("REFUSED"), "{out}");
    let list = close_core::plan_ledger::list_for(&resolved);
    assert_eq!(list.items[0].status, TodoStatus::Completed);
    assert_eq!(list.items[0].content, "s1");
    let out2 = TodoWriteTool.run(json!({
        "task_id": task_id,
        "items": [
            { "content": "s1", "status": "completed" },
            { "content": "s2", "status": "pending" }
        ]
    })).expect("structural edit without reason succeeds").to_string();
    assert!(!out2.contains("REFUSED"), "{out2}");
    assert_eq!(close_core::plan_ledger::list_for(&resolved).items.len(), 2);
}

#[test]
fn wire_summary_sends_full_four_element_contract() {
    let reg = ToolRegistry::new();
    close_core::tools::register_builtins(&reg);
    let spec = reg.spec("read_file").unwrap();
    let w = close_core::tool_docs::wire_summary("read_file", &spec.description);
    assert!(w.contains("Not for") && w.contains("Returns"), "four-element text must reach wire: {w}");
}

#[test]
fn core_tool_required_schema_matches_defaults() {
    let reg = ToolRegistry::new();
    close_core::tools::register_builtins(&reg);
    let todo = reg.spec("todo_write").unwrap();
    assert_eq!(todo.parameters["required"], json!(["items"]));
    let ld = reg.spec("list_dir").unwrap();
    assert_eq!(ld.parameters["required"], json!([]));
}

#[test]
fn default_and_summary_prompts_have_no_verify_dogma() {
    assert!(!close_core::agent::DEFAULT_SYSTEM_PROMPT.to_lowercase().contains("verif"), "default prompt still mandates verify");
    assert!(!SUMMARY_TEMPLATE.to_lowercase().contains("verified"));
    assert!(!MAX_STEPS_PROMPT.to_lowercase().contains("verified"));
}
