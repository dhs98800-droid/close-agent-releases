//! v3.2 tool parity integration tests — terminal_*, run_code (PTC), present,
//! document_*, session_*, job_*, and the guarded allow/deny/ask pipeline.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use serde_json::json;

use close_core::agent::{Agent, AgentConfig};
use close_core::provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
};
use close_core::tool::{FnTool, ToolRegistry, ToolSpec};
use close_core::tool_ctx::ToolExecCtx;
use close_core::tool_pipeline::{ExecutionMode, GuardDecision, ToolGuards};
use close_core::tools::{
    self, BUILTIN_TOOL_NAMES, MODEL_EXPOSED_TOOLS,
};

fn registry() -> ToolRegistry {
    let reg = ToolRegistry::new();
    tools::register_builtins(&reg);
    reg
}

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "close_v320_parity_{}_{}",
        std::process::id(),
        tag
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn new_reference_parity_tools_are_registered_and_visible() {
    let reg = registry();
    let exposed: Vec<String> = reg.specs().into_iter().map(|s| s.name).collect();
    for name in [
        "terminal_open",
        "terminal_send",
        "terminal_read",
        "terminal_signal",
        "terminal_close",
        "terminal_list",
        "run_code",
        "present",
        "document_read",
        "document_create",
        "document_convert",
        "document_render",
        "document_recalculate",
        "session_search",
        "session_event_search",
        "session_trace",
        "session_event_trace",
        "session_event_read",
        "list_session",
        "list_workspace",
        "job_list",
        "job_output",
        "job_kill",
    ] {
        assert!(BUILTIN_TOOL_NAMES.contains(&name), "{name} missing from BUILTIN_TOOL_NAMES");
        assert!(MODEL_EXPOSED_TOOLS.contains(&name), "{name} missing from MODEL_EXPOSED_TOOLS");
        assert!(reg.has(name), "{name} not registered");
        assert!(exposed.iter().any(|e| e == name), "{name} not on the model surface");
    }
    // Close's own tools are preserved.
    for own in ["self_evolve", "calc", "json_query", "cargo_exec"] {
        assert!(reg.has(own), "Close-unique tool {own} was dropped");
    }
}

#[test]
fn registry_metadata_and_execution_mode_are_fail_closed() {
    let reg = registry();
    assert_eq!(reg.execution_mode("terminal_read", &json!({"sessionId":"pty-1"})), ExecutionMode::Parallel);
    assert_eq!(reg.execution_mode("terminal_list", &json!({})), ExecutionMode::Parallel);
    assert_eq!(reg.execution_mode("terminal_send", &json!({"sessionId":"p","text":"ls"})), ExecutionMode::Exclusive);
    assert_eq!(reg.execution_mode("run_code", &json!({"code":"1","description":"x"})), ExecutionMode::Exclusive);
    assert_eq!(reg.execution_mode("present", &json!({"files":[]})), ExecutionMode::Exclusive);
    assert_eq!(reg.execution_mode("document_render", &json!({"input":"a.pdf"})), ExecutionMode::Parallel);
    assert_eq!(reg.execution_mode("document_convert", &json!({"input":"a.docx","format":"txt"})), ExecutionMode::Exclusive);
    assert_eq!(reg.execution_mode("session_search", &json!({"query":"x"})), ExecutionMode::Parallel);
    assert_eq!(reg.execution_mode("job_output", &json!({"job_id":"job-1"})), ExecutionMode::Parallel);
    assert_eq!(reg.execution_mode("no_such_tool", &json!({})), ExecutionMode::Exclusive);
    let meta = reg.tool_meta("document_render").expect("meta");
    assert!(meta.read_only && meta.concurrency_safe);
    let meta = reg.tool_meta("terminal_send").expect("meta");
    assert!(!meta.read_only && meta.side_effecting);
}

#[test]
fn guard_rules_deny_allow_and_ask_are_registry_level() {
    let reg = ToolRegistry::new();
    let ran = Arc::new(Mutex::new(0usize));
    let ran2 = ran.clone();
    reg.register(FnTool::new(
        ToolSpec {
            name: "echo_probe".into(),
            description: "Echo probe.".into(),
            parameters: json!({"type":"object","properties":{"text":{"type":"string"}}}),
        },
        move |args| {
            *ran2.lock().unwrap() += 1;
            Ok(format!("echo {}", args.get("text").and_then(|v| v.as_str()).unwrap_or("")))
        },
    ));
    reg.set_guards(ToolGuards::new(
        vec!["allowed_probe".into()],
        vec!["echo_probe".into()],
        vec!["ask_probe".into()],
        vec![],
        vec![],
    ));
    assert!(matches!(
        reg.guard_decision("echo_probe", &json!({"text":"hi"})),
        Some(GuardDecision::Deny { .. })
    ));
    assert_eq!(
        reg.guard_decision("allowed_probe", &json!({})),
        Some(GuardDecision::Allow)
    );
    assert!(matches!(
        reg.guard_decision("ask_probe", &json!({})),
        Some(GuardDecision::Ask { .. })
    ));
    // Deny refuses before the body runs.
    let res = reg.execute("echo_probe", json!({"text":"hi"}), "c-deny").expect("result");
    assert!(!res.success, "denied call must fail: {}", res.output);
    assert!(res.output.contains("TOOL_GUARD_DENIED"), "{}", res.output);
    assert_eq!(*ran.lock().unwrap(), 0, "denied body must not run");
    // Ask/deny calls are exclusive for scheduling.
    reg.set_guards(ToolGuards::new(vec![], vec![], vec!["read_file".into()], vec![], vec![]));
    assert_eq!(reg.execution_mode("read_file", &json!({})), ExecutionMode::Exclusive);
}

// ── Agent-level guard pipeline (allow/deny/ask through intercept_gate) ──────

struct ScriptProvider {
    calls: Arc<Mutex<usize>>,
    seen: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
    script: Vec<ChatResponse>,
}

impl ModelProvider for ScriptProvider {
    fn id(&self) -> &str {
        "v320-script"
    }
    fn model(&self) -> &str {
        "v320-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.seen.lock().unwrap().push(req.messages.clone());
        let mut n = self.calls.lock().unwrap();
        let idx = (*n).min(self.script.len() - 1);
        *n += 1;
        Ok(self.script[idx].clone())
    }
}

fn scripted_agent(
    dir: &PathBuf,
    script: Vec<ChatResponse>,
    guards: ToolGuards,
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
        tools::register_builtins(&reg);
        reg.set_guards(guards);
    }
    let mut agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "v320-script".into(),
            max_steps: 6,
            cwd: dir.to_string_lossy().to_string(),
            trust_mode: true,
            session_id: "v320-session".into(),
            task_id: "v320-task".into(),
            journal_enabled: false,
            loop_state_dir: Some(dir.join("loop_state").to_string_lossy().to_string()),
            approval_timeout_secs: 3,
            intercept: close_core::intercept::InterceptMode::Off,
            system_prompt: "SYS".into(),
            ..Default::default()
        },
    );
    if let Some(router) = router {
        agent = agent.with_approval_router(router);
    }
    (agent, seen)
}

fn write_call(path: &PathBuf) -> ChatResponse {
    ChatResponse {
        content: String::new(),
        tool_calls: vec![ModelToolCall {
            id: "call-1".into(),
            name: "write_file".into(),
            arguments: json!({"path": path.to_string_lossy(), "content": "guarded\n"}),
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

#[test]
fn agent_guard_deny_refuses_write_before_body() {
    let dir = scratch("guard-deny");
    let file = dir.join("denied.txt");
    let guards = ToolGuards::new(vec![], vec!["write_file".into()], vec![], vec![], vec![]);
    let (agent, seen) = scripted_agent(&dir, vec![write_call(&file), done_call()], guards, None);
    let _ = agent.run("write the file");
    assert!(!file.exists(), "denied write_file must not create the file");
    let calls = seen.lock().unwrap();
    let tool_result = calls
        .get(1)
        .and_then(|msgs| msgs.iter().rev().find(|m| m.role == close_core::provider::Role::Tool))
        .map(|m| m.content.clone())
        .unwrap_or_default();
    assert!(
        tool_result.contains("TOOL_GUARD_DENIED") || tool_result.contains("tool guard"),
        "tool result must carry the guard denial: {tool_result:?}"
    );
}

#[test]
fn agent_guard_ask_routes_through_approval_card() {
    // Approve path: the router resolves the card immediately and the write runs.
    let dir = scratch("guard-ask-approve");
    let file = dir.join("approved.txt");
    let seen_cards: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let cards2 = seen_cards.clone();
    let router: close_core::approval::ApprovalRouter = Arc::new(move |v: &close_core::approval::ApprovalView| {
        cards2.lock().unwrap().push(format!("{}:{}", v.tool, v.risk_class.clone().unwrap_or_default()));
        let _ = close_core::approval::resolve(&v.approval_id, close_core::approval::Decision::Approve);
    });
    let guards = ToolGuards::new(vec![], vec![], vec!["write_file".into()], vec![], vec![]);
    let (agent, _seen) = scripted_agent(
        &dir,
        vec![write_call(&file), done_call()],
        guards,
        Some(router),
    );
    let _ = agent.run("write the file");
    assert!(file.exists(), "approved guard-ask call must run");
    let cards = seen_cards.lock().unwrap();
    assert!(
        cards.iter().any(|c| c.starts_with("write_file:guard_ask")),
        "approval card must carry the guard_ask class: {cards:?}"
    );

    // Reject path: a denied card refuses the call and leaves the file absent.
    let dir2 = scratch("guard-ask-deny");
    let file2 = dir2.join("rejected.txt");
    let router2: close_core::approval::ApprovalRouter = Arc::new(|v: &close_core::approval::ApprovalView| {
        let _ = close_core::approval::resolve(&v.approval_id, close_core::approval::Decision::Deny);
    });
    let guards2 = ToolGuards::new(vec![], vec![], vec!["write_file".into()], vec![], vec![]);
    let (agent2, seen2) = scripted_agent(
        &dir2,
        vec![write_call(&file2), done_call()],
        guards2,
        Some(router2),
    );
    let _ = agent2.run("write the file");
    assert!(!file2.exists(), "rejected guard-ask call must not run");
    let calls = seen2.lock().unwrap();
    let tool_result = calls
        .get(1)
        .and_then(|msgs| msgs.iter().rev().find(|m| m.role == close_core::provider::Role::Tool))
        .map(|m| m.content.clone())
        .unwrap_or_default();
    assert!(tool_result.contains("APPROVAL_REJECTED"), "got: {tool_result:?}");
}

// ── terminal_* end-to-end through the registry ──────────────────────────────

#[cfg(unix)]

#[test]
fn terminal_tools_keep_shell_state_across_calls() {
    let dir = scratch("terminal");
    let reg = registry();
    let ctx = ToolExecCtx {
        owner_id: "owner-term".into(),
        session_id: "owner-term".into(),
        cwd: dir.clone(),
        call_id: "term-call".into(),
        ..Default::default()
    };
    close_core::tool_ctx::with_ctx(ctx, || {
        let open = reg
            .execute("terminal_open", json!({"type":"shell","name":"main"}), "t-open")
            .expect("terminal_open");
        assert!(open.success, "open failed: {}", open.output);
        let session_id = open
            .output
            .split("started terminal session ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .expect("session id")
            .to_string();
        let r1 = reg
            .execute("terminal_send", json!({"sessionId": session_id, "text":"N=7"}), "t-send-1")
            .expect("send 1");
        assert!(r1.success, "send1: {}", r1.output);
        let r2 = reg
            .execute(
                "terminal_send",
                json!({"sessionId": session_id, "text":"echo PRODUCT=$((N*6))"}),
                "t-send-2",
            )
            .expect("send 2");
        assert!(r2.output.contains("PRODUCT=42"), "state lost: {}", r2.output);
        assert!(r2.output.contains("[wait: "), "missing wait marker: {}", r2.output);
        let read = reg
            .execute("terminal_read", json!({"sessionId": session_id}), "t-read")
            .expect("read");
        assert!(read.output.contains("PRODUCT=42"), "scrollback: {}", read.output);
        let list = reg.execute("terminal_list", json!({}), "t-list").expect("list");
        assert!(list.output.contains(&session_id), "list: {}", list.output);
        let sig = reg
            .execute("terminal_signal", json!({"sessionId": session_id, "signal":"SIGKILL"}), "t-sig")
            .expect("signal");
        assert!(!sig.success, "SIGKILL must be rejected");
        let close = reg
            .execute("terminal_close", json!({"sessionId": session_id}), "t-close")
            .expect("close");
        assert!(close.output.contains("closed terminal session"), "{}", close.output);
        let list2 = reg.execute("terminal_list", json!({}), "t-list-2").expect("list2");
        assert!(list2.output.contains("no terminal sessions"), "{}", list2.output);
    });
}

// ── run_code end-to-end through the Agent loop ──────────────────────────────

#[test]
fn run_code_orchestrates_nested_tools_through_the_agent() {
    let dir = scratch("ptc");
    let script = vec![
        ChatResponse {
            content: String::new(),
            tool_calls: vec![ModelToolCall {
                id: "rc-1".into(),
                name: "run_code".into(),
                arguments: json!({
                    "code": "const out = await tools.calc({ expression: '2 + 2' }); inspect(out);",
                    "description": "Compute 2+2 via calc"
                }),
                signature: None,
            }],
            usage: None,
            stop_reason: None,
        },
        done_call(),
    ];
    let guards = ToolGuards::default();
    let (agent, seen) = scripted_agent(&dir, script, guards, None);
    let outcome = agent.run("compute").expect("agent run");
    let calls = seen.lock().unwrap();
    let tool_results: Vec<String> = calls
        .iter()
        .flat_map(|msgs| msgs.iter())
        .filter(|m| m.role == close_core::provider::Role::Tool)
        .map(|m| m.content.clone())
        .collect();
    assert!(
        tool_results.iter().any(|c| c.contains("4")),
        "nested calc result must reach the model: tool_results={tool_results:?} calls={} answer={:?} ended_by={}",
        calls.len(),
        outcome.answer,
        outcome.ended_by
    );
}

// ── document_* and present end-to-end through the registry ──────────────────

#[test]
fn document_tools_and_present_work_end_to_end() {
    let dir = scratch("documents");
    let reg = registry();
    let ctx = ToolExecCtx {
        owner_id: "doc-session".into(),
        session_id: "doc-session".into(),
        cwd: dir.clone(),
        call_id: "doc-call".into(),
        ..Default::default()
    };
    close_core::tool_ctx::with_ctx(ctx, || {
        let created = reg
            .execute(
                "document_create",
                json!({
                    "format": "xlsx",
                    "path": "budget.xlsx",
                    "sheets": [{
                        "name": "Budget",
                        "rows": [
                            ["Item", "Qty", "Price", "Total"],
                            ["Widgets", 3, 4.5, "=B2*C2"],
                            ["Sum", null, null, "=SUM(D2:D2)"]
                        ]
                    }]
                }),
                "d-create",
            )
            .expect("document_create");
        assert!(created.success, "create: {}", created.output);
        assert!(dir.join("budget.xlsx").is_file());

        let read = reg
            .execute("document_read", json!({"input":"budget.xlsx","mode":"json"}), "d-read")
            .expect("document_read");
        assert!(read.output.contains("Budget"), "read: {}", read.output);

        let recalc = reg
            .execute("document_recalculate", json!({"input":"budget.xlsx","format":"xlsx"}), "d-recalc")
            .expect("document_recalculate");
        assert!(recalc.success, "recalc: {}", recalc.output);
        let recalc_file = recalc
            .output
            .split(": ")
            .nth(1)
            .and_then(|rest| rest.lines().next())
            .expect("recalc output path")
            .trim()
            .to_string();
        let rerun = reg
            .execute("document_read", json!({"input": recalc_file, "mode":"text"}), "d-read2")
            .expect("read recalculated");
        assert!(rerun.output.contains("13.5"), "recalculated value missing: {}", rerun.output);

        let conv = reg
            .execute(
                "document_convert",
                json!({"input":"budget.xlsx","format":"csv","sheet":"Budget"}),
                "d-convert",
            )
            .expect("document_convert");
        assert!(conv.success, "convert: {}", conv.output);
        assert!(conv.output.contains("Converted "), "{}", conv.output);

        let render = reg
            .execute(
                "document_render",
                json!({"input":"budget.xlsx","sheet":"Budget","range":"A1:D3"}),
                "d-render",
            )
            .expect("document_render");
        assert!(render.success, "render: {}", render.output);
        assert!(render.output.contains("saved_path:"), "{}", render.output);
        let png = render
            .output
            .lines()
            .find_map(|l| l.strip_prefix("saved_path:"))
            .expect("png path");
        assert!(std::path::Path::new(png).is_file(), "rendered png missing: {png}");

        close_core::deliverables::clear();
        let present = reg
            .execute(
                "present",
                json!({"files":[{"path":"budget.xlsx","description":"Budget workbook"}]}),
                "d-present",
            )
            .expect("present");
        assert!(present.success, "present: {}", present.output);
        assert!(present.output.contains("Presented "), "{}", present.output);
        let records = close_core::deliverables::list_for_session("doc-session");
        assert_eq!(records.len(), 1, "present must record one delivery");
        assert_eq!(records[0].files.len(), 1);
        assert_eq!(records[0].files[0].description.as_deref(), Some("Budget workbook"));
    });
}

#[test]
fn terminal_background_send_and_job_tools_work() {
    let dir = scratch("terminal-bg");
    let reg = registry();
    let ctx = ToolExecCtx {
        owner_id: "bg-owner".into(),
        session_id: "bg-owner".into(),
        cwd: dir.clone(),
        call_id: "bg-call".into(),
        ..Default::default()
    };
    close_core::tool_ctx::with_ctx(ctx, || {
        let open = reg
            .execute("terminal_open", json!({"type":"shell"}), "bg-open")
            .expect("open");
        assert!(open.success, "{}", open.output);
        let session_id = open
            .output
            .split("started terminal session ")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .expect("session id")
            .to_string();
        let send = reg
            .execute(
                "terminal_send",
                json!({"sessionId": session_id, "text":"echo BG_OK", "run_in_background": true}),
                "bg-send",
            )
            .expect("background send");
        assert!(send.output.contains("started background job "), "{}", send.output);
        let job_id = send
            .output
            .split_whitespace()
            .last()
            .expect("job id")
            .to_string();
        let out = reg
            .execute(
                "job_output",
                json!({"job_id": job_id, "wait": true, "timeout_ms": 4000}),
                "bg-output",
            )
            .expect("job_output");
        assert!(out.output.contains("BG_OK"), "bg output: {}", out.output);
        assert!(out.output.contains("job "), "{}", out.output);
        let list = reg.execute("job_list", json!({}), "bg-list").expect("job_list");
        assert!(list.output.contains(&job_id), "job_list: {}", list.output);

        // Long-running background work can be killed through job_kill.
        let send2 = reg
            .execute(
                "terminal_send",
                json!({"sessionId": session_id, "text":"sleep 30", "run_in_background": true}),
                "bg-send-2",
            )
            .expect("background send 2");
        let job_id2 = send2
            .output
            .split_whitespace()
            .last()
            .expect("job id 2")
            .to_string();
        std::thread::sleep(std::time::Duration::from_millis(80));
        let kill = reg
            .execute("job_kill", json!({"job_id": job_id2, "reason":"test"}), "bg-kill")
            .expect("job_kill");
        assert!(kill.output.contains("requested cancellation"), "{}", kill.output);
        let after = reg
            .execute(
                "job_output",
                json!({"job_id": job_id2, "wait": true, "timeout_ms": 4000}),
                "bg-output-2",
            )
            .expect("job_output 2");
        assert!(after.output.contains("status=killed"), "{}", after.output);
        let closed = reg
            .execute("terminal_close", json!({"sessionId": session_id}), "bg-close")
            .expect("close");
        assert!(closed.output.contains("closed terminal session"), "{}", closed.output);
    });
}

#[test]
fn document_external_tools_report_typed_unavailable_errors() {
    let dir = scratch("documents-ext");
    let reg = registry();
    let ctx = ToolExecCtx {
        owner_id: "doc-ext".into(),
        session_id: "doc-ext".into(),
        cwd: dir.clone(),
        call_id: "doc-ext-call".into(),
        ..Default::default()
    };
    close_core::tool_ctx::with_ctx(ctx, || {
        let pdf = reg
            .execute(
                "document_create",
                json!({"format":"pdf","path":"note.pdf","content":"Hello PDF"}),
                "x-create-pdf",
            )
            .expect("create pdf");
        assert!(pdf.success, "{}", pdf.output);
        if close_core::document_kit::find_pdftoppm().is_none() {
            let render = reg
                .execute(
                    "document_render",
                    json!({"input":"note.pdf","renderer":"poppler"}),
                    "x-render-poppler",
                )
                .expect("render call returns");
            assert!(!render.success, "renderer poppler must fail without pdftoppm: {}", render.output);
            assert!(
                render.output.contains("pdftoppm") || render.output.contains("OFFICE_UNAVAILABLE"),
                "{}",
                render.output
            );
        }
        let docx = reg
            .execute(
                "document_create",
                json!({"format":"docx","path":"note.docx","content":"# Title\n\nBody"}),
                "x-create-docx",
            )
            .expect("create docx");
        assert!(docx.success, "{}", docx.output);
        if close_core::document_kit::find_soffice().is_none() {
            let conv = reg
                .execute(
                    "document_convert",
                    json!({"input":"note.docx","format":"odt"}),
                    "x-convert-odt",
                )
                .expect("convert call returns");
            assert!(!conv.success, "odt must fail without LibreOffice: {}", conv.output);
            assert!(
                conv.output.contains("soffice") || conv.output.contains("OFFICE_UNAVAILABLE"),
                "{}",
                conv.output
            );
        }
    });
}
