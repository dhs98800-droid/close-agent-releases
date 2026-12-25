//! v4.0.0 (P1-3) — run_code tools.parallel nested calls keep the caller's
//! thread-local context and trigger the write-ahead tool checkpoint.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::json;

use close_core::agent::{Agent, AgentConfig};
use close_core::provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
};
use close_core::tool::{Tool, ToolArgs, ToolOutput, ToolRegistry, ToolSpec};

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "close_v400_ptc_ctx_{}_{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

struct ScriptProvider {
    calls: Arc<Mutex<usize>>,
    seen: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
    script: Vec<ChatResponse>,
}

impl ModelProvider for ScriptProvider {
    fn id(&self) -> &str {
        "v400-script"
    }
    fn model(&self) -> &str {
        "v400-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.seen.lock().unwrap().push(req.messages.clone());
        let mut n = self.calls.lock().unwrap();
        let idx = (*n).min(self.script.len() - 1);
        *n += 1;
        Ok(self.script[idx].clone())
    }
}

/// A concurrency-safe read-only probe that reports the ambient context the
/// calling thread sees.
struct CtxProbe {
    runs: Arc<AtomicUsize>,
}

impl Tool for CtxProbe {
    fn read_only(&self) -> bool {
        true
    }
    fn concurrency_safe(&self, _args: &serde_json::Value) -> bool {
        true
    }
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ctx_probe".into(),
            description: "Report ambient tool context.".into(),
            parameters: json!({"type": "object", "properties": {}}),
        }
    }
    fn run(&self, _args: ToolArgs) -> anyhow::Result<ToolOutput> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        let ctx = close_core::tool_ctx::current_or_default();
        let cc = close_core::sandbox_policy::current_call_context().unwrap_or_default();
        let policy = close_core::sandbox::Policy::current();
        let plan = close_core::plan_ledger::current_task().unwrap_or_default();
        let journal = close_core::journal::current_task();
        let cwd_guard = close_core::tools::use_skill::current_workspace();
        Ok(format!(
            "owner={};session={};task={};cwd={};ctx_cwd={};policy_ws={};cc_cwd={};cc_session={};plan={};journal={};cwd_guard={};call_id={}",
            ctx.owner_key(),
            ctx.session_id,
            ctx.task_id,
            ctx.cwd.display(),
            close_core::tool_ctx::current_cwd().display(),
            policy.workspace().display(),
            cc.cwd.unwrap_or_default(),
            cc.session_id.unwrap_or_default(),
            plan,
            journal,
            cwd_guard.display(),
            ctx.call_id,
        ))
    }
}

fn run_code_call(code: &str) -> ChatResponse {
    ChatResponse {
        content: String::new(),
        tool_calls: vec![ModelToolCall {
            id: "rc-1".into(),
            name: "run_code".into(),
            arguments: json!({ "code": code, "description": "parallel context probe" }),
            signature: None,
        }],
        usage: None,
        stop_reason: None,
    }
}

fn done_call() -> ChatResponse {
    ChatResponse {
        content: "done [DONE]".into(),
        tool_calls: Vec::new(),
        usage: None,
        stop_reason: None,
    }
}

fn build_agent(
    dir: &PathBuf,
    script: Vec<ChatResponse>,
    probe_runs: Arc<AtomicUsize>,
) -> (Agent, Arc<Mutex<Vec<Vec<ChatMessage>>>>) {
    let calls = Arc::new(Mutex::new(0usize));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ScriptProvider {
        calls,
        seen: seen.clone(),
        script,
    });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.read();
        close_core::tools::register_builtins(&reg);
        reg.register(CtxProbe { runs: probe_runs });
    }
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "v400-script".into(),
            max_steps: 6,
            cwd: dir.to_string_lossy().to_string(),
            trust_mode: true,
            session_id: "sess-ctx".into(),
            task_id: "task-ctx".into(),
            journal_enabled: false,
            loop_state_dir: Some(dir.join("loop_state").to_string_lossy().to_string()),
            approval_timeout_secs: 3,
            intercept: close_core::intercept::InterceptMode::Off,
            system_prompt: "SYS".into(),
            ..Default::default()
        },
    );
    (agent, seen)
}

fn last_tool_result(seen: &Arc<Mutex<Vec<Vec<ChatMessage>>>>) -> String {
    let calls = seen.lock().unwrap();
    calls
        .iter()
        .rev()
        .find_map(|msgs| {
            msgs.iter()
                .rev()
                .find(|m| m.role == close_core::provider::Role::Tool)
                .map(|m| m.content.clone())
        })
        .unwrap_or_default()
}

#[test]
fn parallel_nested_calls_keep_session_context_and_trigger_before_tool() {
    let dir = scratch("parallel");
    let probe_runs = Arc::new(AtomicUsize::new(0));
    let seen_calls = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let seen_for_cb = seen_calls.clone();
    let (mut agent, seen) = build_agent(
        &dir,
        vec![
            run_code_call(
                "const rs = await tools.parallel([['ctx_probe',{}],['ctx_probe',{}]]); inspect(rs[0]); inspect(rs[1]);",
            ),
            done_call(),
        ],
        probe_runs.clone(),
    );
    agent = agent.with_before_tool(move |call_id, name, _args| {
        seen_for_cb
            .lock()
            .unwrap()
            .push((call_id.to_string(), name.to_string()));
        Ok(())
    });
    let outcome = agent.run("probe").expect("agent run");
    assert_eq!(probe_runs.load(Ordering::SeqCst), 2, "both parallel probes ran");
    let result = last_tool_result(&seen);
    let dir_s = dir.to_string_lossy().to_string();
    let needles: Vec<String> = vec![
        "owner=sess-ctx".into(),
        "session=sess-ctx".into(),
        "task=task-ctx".into(),
        format!("cwd={dir_s}"),
        format!("policy_ws={dir_s}"),
        format!("cc_cwd={dir_s}"),
        "cc_session=sess-ctx".into(),
        "plan=task-ctx".into(),
        "journal=task-ctx".into(),
        format!("cwd_guard={dir_s}"),
    ];
    for needle in &needles {
        assert!(
            result.contains(needle),
            "parallel nested call lost context: missing {needle:?} in {result:?} (answer={:?})",
            outcome.answer
        );
    }
    let calls = seen_calls.lock().unwrap();
    let probe_calls = calls.iter().filter(|(_, n)| n == "ctx_probe").count();
    assert!(
        probe_calls >= 2,
        "before-tool checkpoint must fire for each nested probe call, got {calls:?}"
    );
}

#[test]
fn nested_call_checkpoint_failure_prevents_the_tool_body() {
    let dir = scratch("checkpoint");
    let probe_runs = Arc::new(AtomicUsize::new(0));
    let (mut agent, seen) = build_agent(
        &dir,
        vec![
            run_code_call("const out = await tools.ctx_probe({}); inspect(out);"),
            done_call(),
        ],
        probe_runs.clone(),
    );
    agent = agent.with_before_tool(|_call_id, name, _args| {
        if name == "ctx_probe" {
            Err(anyhow::anyhow!("checkpoint boom"))
        } else {
            Ok(())
        }
    });
    let _ = agent.run("probe with failing checkpoint").expect("agent run");
    assert_eq!(
        probe_runs.load(Ordering::SeqCst),
        0,
        "a failed nested checkpoint must prevent the tool body from running"
    );
    let result = last_tool_result(&seen);
    assert!(
        result.contains("checkpoint before tool dispatch failed") || result.contains("checkpoint boom"),
        "nested checkpoint failure must surface to the model: {result:?}"
    );
}

// ── v4.0.0 QA (B2): nested call lifecycle callbacks ─────────────────────────

struct FailProbe;

impl Tool for FailProbe {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "fail_probe".into(),
            description: "Always fail with a known error.".into(),
            parameters: json!({"type": "object", "properties": {}}),
        }
    }
    fn run(&self, _args: ToolArgs) -> anyhow::Result<ToolOutput> {
        Err(anyhow::anyhow!("nested boom"))
    }
}

fn build_agent_with_extras(
    dir: &PathBuf,
    script: Vec<ChatResponse>,
    probe_runs: Arc<AtomicUsize>,
    ask_tools: Vec<String>,
    router: Option<close_core::approval::ApprovalRouter>,
) -> (Agent, Arc<Mutex<Vec<Vec<ChatMessage>>>>) {
    let calls = Arc::new(Mutex::new(0usize));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ScriptProvider {
        calls,
        seen: seen.clone(),
        script,
    });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.read();
        close_core::tools::register_builtins(&reg);
        reg.register(CtxProbe { runs: probe_runs });
        reg.register(FailProbe);
        if !ask_tools.is_empty() {
            reg.set_guards(close_core::tool_pipeline::ToolGuards::new(
                vec![],
                vec![],
                ask_tools,
                vec![],
                vec![],
            ));
        }
    }
    let mut agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "v400-script".into(),
            max_steps: 6,
            cwd: dir.to_string_lossy().to_string(),
            trust_mode: true,
            session_id: "sess-ctx".into(),
            task_id: "task-ctx".into(),
            journal_enabled: false,
            loop_state_dir: Some(dir.join("loop_state").to_string_lossy().to_string()),
            approval_timeout_secs: 3,
            intercept: close_core::intercept::InterceptMode::Off,
            system_prompt: "SYS".into(),
            ..Default::default()
        },
    );
    if let Some(r) = router {
        agent = agent.with_approval_router(r);
    }
    (agent, seen)
}

type NestedTrace = Arc<Mutex<Vec<(String, String, String, String)>>>;

fn attach_nested_trace(agent: Agent, trace: NestedTrace) -> Agent {
    let start = trace.clone();
    let finish = trace;
    agent
        .with_tool_start(move |call_id, name, _args| {
            if name != "run_code" {
                start.lock().unwrap().push((
                    "start".into(),
                    name.to_string(),
                    call_id.to_string(),
                    String::new(),
                ));
            }
        })
        .with_tool_trace(move |call_id, name, _args, status, _ms, out| {
            if name != "run_code" {
                finish.lock().unwrap().push((
                    "finish".into(),
                    name.to_string(),
                    call_id.to_string(),
                    format!("{status}|{out}"),
                ));
            }
        })
}

#[test]
fn parallel_nested_calls_report_start_and_ok_finish() {
    let dir = scratch("parallel-lifecycle");
    let probe_runs = Arc::new(AtomicUsize::new(0));
    let (agent, _seen) = build_agent_with_extras(
        &dir,
        vec![
            run_code_call(
                "const rs = await tools.parallel([['ctx_probe',{}],['ctx_probe',{}]]); inspect(rs[0]); inspect(rs[1]);",
            ),
            done_call(),
        ],
        probe_runs.clone(),
        vec![],
        None,
    );
    let trace: NestedTrace = Arc::new(Mutex::new(Vec::new()));
    let agent = attach_nested_trace(agent, trace.clone());
    let outcome = agent.run("parallel nested lifecycle").expect("agent run");
    assert_eq!(probe_runs.load(Ordering::SeqCst), 2, "both nested probes ran");
    let events = trace.lock().unwrap().clone();
    let starts: Vec<_> = events.iter().filter(|e| e.0 == "start").collect();
    let finishes: Vec<_> = events.iter().filter(|e| e.0 == "finish").collect();
    assert_eq!(starts.len(), 2, "each nested call must report start: {events:?}");
    assert_eq!(finishes.len(), 2, "each nested call must report finish: {events:?}");
    for e in &starts {
        assert!(e.2.contains(":sub:"), "nested call id must be :sub:N: {e:?}");
        assert_eq!(e.1, "ctx_probe");
    }
    for e in &finishes {
        assert!(e.2.contains(":sub:"), "nested finish keeps call id: {e:?}");
        assert!(
            e.3.starts_with("ok|"),
            "successful nested call must finish ok, got {:?} (answer={:?})",
            e.3,
            outcome.answer
        );
        assert!(
            e.3.contains("call_id=") && e.3.contains(":sub:"),
            "nested finish carries the real output: {:?}",
            e.3
        );
    }
    // Every start precedes its own finish.
    for s in &starts {
        let sp = events.iter().position(|e| e.0 == "start" && e.2 == s.2).unwrap();
        let fp = events.iter().position(|e| e.0 == "finish" && e.2 == s.2).unwrap();
        assert!(sp < fp, "start must precede finish for {}: {events:?}", s.2);
    }
}

#[test]
fn failed_nested_call_reports_error_finish() {
    let dir = scratch("nested-fail-lifecycle");
    let probe_runs = Arc::new(AtomicUsize::new(0));
    let (agent, _seen) = build_agent_with_extras(
        &dir,
        vec![
            run_code_call(
                "try { await tools.fail_probe({}); } catch (e) { inspect('caught ' + e); }",
            ),
            done_call(),
        ],
        probe_runs,
        vec![],
        None,
    );
    let trace: NestedTrace = Arc::new(Mutex::new(Vec::new()));
    let agent = attach_nested_trace(agent, trace.clone());
    let _ = agent.run("nested failure lifecycle").expect("agent run");
    let events = trace.lock().unwrap().clone();
    let finish = events
        .iter()
        .find(|e| e.0 == "finish" && e.1 == "fail_probe")
        .unwrap_or_else(|| panic!("missing fail_probe finish: {events:?}"));
    assert!(finish.2.contains(":sub:"), "{}", finish.2);
    assert!(
        finish.3.starts_with("error|"),
        "a failed nested call must report error status: {:?}",
        finish.3
    );
    assert!(
        finish.3.contains("nested boom"),
        "error text must be preserved: {:?}",
        finish.3
    );
}

#[test]
fn approved_nested_call_reports_ok_finish_after_approval() {
    let dir = scratch("nested-approval-lifecycle");
    let probe_runs = Arc::new(AtomicUsize::new(0));
    let cards: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let cards2 = cards.clone();
    let router: close_core::approval::ApprovalRouter =
        Arc::new(move |v: &close_core::approval::ApprovalView| {
            cards2.lock().unwrap().push(format!("{}:{}", v.tool, v.tool_call_id));
            let _ = close_core::approval::resolve(
                &v.approval_id,
                close_core::approval::Decision::Approve,
            );
        });
    let (agent, _seen) = build_agent_with_extras(
        &dir,
        vec![
            run_code_call("const out = await tools.ctx_probe({}); inspect(out);"),
            done_call(),
        ],
        probe_runs.clone(),
        vec!["ctx_probe".into()],
        Some(router),
    );
    let trace: NestedTrace = Arc::new(Mutex::new(Vec::new()));
    let agent = attach_nested_trace(agent, trace.clone());
    let _ = agent.run("nested approval lifecycle").expect("agent run");
    assert_eq!(probe_runs.load(Ordering::SeqCst), 1, "approved nested probe ran");
    let cards = cards.lock().unwrap().clone();
    assert!(
        cards.iter().any(|c| c.starts_with("ctx_probe:") && c.contains(":sub:")),
        "nested call must route through the approval card with its sub call id: {cards:?}"
    );
    let events = trace.lock().unwrap().clone();
    let finish = events
        .iter()
        .find(|e| e.0 == "finish" && e.1 == "ctx_probe")
        .unwrap_or_else(|| panic!("missing ctx_probe finish: {events:?}"));
    assert!(finish.3.starts_with("ok|"), "approved nested call finishes ok: {:?}", finish.3);
    assert!(finish.3.contains("call_id=") && finish.3.contains(":sub:"), "output present: {:?}", finish.3);
}
