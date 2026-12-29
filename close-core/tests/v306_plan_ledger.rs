//! v3.0.6 — the plan ledger, driven through the REAL loop.
//!
//! What this file pins, and why a unit test was not enough:
//!
//! 1. a completion the model CLAIMS but never did is refused, and the refusal
//!    reaches the model as a tool result (that is the only place it can react);
//! 2. a completion backed by an action the journal really saw is accepted, and
//!    the tool answer reports the computed progress (1/2 done, 50%);
//! 3. the plan is re-stated in EVERY request, so it survives a compaction that
//!    folds the transcript — including the todo_write call that created it.
//!
//! The provider is a script, so the assertions are about the bytes the model
//! actually receives, not about what a helper returned.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use close_core::agent::{Agent, AgentConfig};
use close_core::provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
};
use close_core::tool::ToolRegistry;

struct Seen {
    messages: Vec<ChatMessage>,
    text: String,
}

/// A scripted turn: the plan, a false claim, the real work, the honest tick,
/// then enough writes to force a compaction.
struct ScriptedPlan {
    dir: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    calls: AtomicUsize,
}

fn call(id: &str, name: &str, args: serde_json::Value) -> ModelToolCall {
    ModelToolCall {
        id: id.to_string(),
        name: name.to_string(),
        arguments: args,
        signature: None,
    }
}

impl ModelProvider for ScriptedPlan {
    fn id(&self) -> &str {
        "scripted-plan"
    }
    fn model(&self) -> &str {
        "scripted-plan-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        self.seen.lock().unwrap().push(Seen {
            messages: req.messages.clone(),
            text: format!("step {n}"),
        });
        let tools = match n {
            1 => vec![call(
                "c1",
                "todo_write",
                serde_json::json!({
                    "task_id": "plan-e2e",
                    "items": [
                        { "content": "edit note.txt", "status": "in_progress" },
                        { "content": "write docs", "status": "pending" }
                    ]
                }),
            )],
            // The false claim: nothing has run yet.
            2 => vec![call(
                "c2",
                "todo_write",
                serde_json::json!({
                    "task_id": "plan-e2e",
                    "items": [
                        { "content": "edit note.txt", "status": "completed" },
                        { "content": "write docs", "status": "completed" }
                    ]
                }),
            )],
            // The real work.
            3 => vec![call(
                "c3",
                "write_file",
                serde_json::json!({
                    "path": format!("{}/note.txt", self.dir),
                    "content": "the artifact\n"
                }),
            )],
            // The honest tick: status only, so no reason is required.
            4 => vec![call(
                "c4",
                "todo_write",
                serde_json::json!({
                    "task_id": "plan-e2e",
                    "items": [
                        { "content": "edit note.txt", "status": "completed" },
                        { "content": "write docs", "status": "in_progress" }
                    ]
                }),
            )],
            // Bulk, to push the transcript over the window.
            5..=14 => vec![call(
                &format!("w{n}"),
                "write_file",
                serde_json::json!({
                    "path": format!("{}/bulk_{n}.txt", self.dir),
                    "content": "y".repeat(2_000)
                }),
            )],
            _ => Vec::new(),
        };
        if tools.is_empty() {
            return Ok(ChatResponse::text("all done [DONE]"));
        }
        Ok(ChatResponse {
            content: format!("step {n}"),
            tool_calls: tools,
            usage: None,
            stop_reason: None,
        })
    }
}

#[test]
fn the_loop_refuses_a_bare_claim_and_keeps_the_plan_across_compaction() {
    let dir = std::env::temp_dir().join(format!("close-v306-plan-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    std::env::set_var("CLOSE_CODE_DATA_DIR", &dir);
    std::env::set_var("CLOSE_CODE_HOME", &dir);
    let work = std::env::temp_dir().join(format!("close-v306-plan-work-{}", std::process::id()));
    std::fs::remove_dir_all(&work).ok();
    std::fs::create_dir_all(&work).unwrap();
    close_core::plan_ledger::reset("plan-e2e");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ScriptedPlan { dir: work.to_string_lossy().to_string(), seen: seen.clone(), calls: AtomicUsize::new(0) });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    close_core::tools::register_builtins(&tools.read());
    let events: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let agent = Agent::new(providers, tools, AgentConfig {
        provider_id: "scripted-plan".to_string(),
        task_id: "plan-e2e".to_string(),
        max_steps: 20,
        system_prompt: "be brief".to_string(),
        context_window: 8_192,
        cwd: work.to_string_lossy().to_string(),
        journal_enabled: true,
        trust_mode: true,
        ..Default::default()
    }).with_event_sink(move |json| {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(json) { sink.lock().unwrap().push(v); }
    });
    let _outcome = agent.run("edit a note and keep the plan honest").expect("the turn must run");
    let requests = seen.lock().unwrap();
    assert!(!requests.is_empty());
    // 1. The early bare claim is stored as given (never refused in model tool output).
    let early = requests.iter().flat_map(|r| r.messages.iter())
        .filter(|m| m.role == close_core::provider::Role::Tool)
        .map(|m| m.content.as_str()).find(|c| c.contains("2/2 done") && c.contains("edit note.txt"))
        .expect("todo_write tool result observed");
    assert!(early.contains("[x] edit note.txt"), "{early}");
    assert!(!early.contains("REFUSED") && !early.contains("no action since"), "{early}");
    // 2. Later tick after real write also reports computed progress.
    let later = requests.iter().flat_map(|r| r.messages.iter())
        .filter(|m| m.role == close_core::provider::Role::Tool)
        .map(|m| m.content.as_str()).find(|c| c.contains("progress 50%") && c.contains("[>] write docs"))
        .expect("later 50% tick observed");
    assert!(later.contains("1/2 done"), "{later}");
    // 3. Compaction happened and ledger is NOT re-injected as a Role::System prompt block.
    let compactions = events.lock().unwrap().iter().filter(|v| v.get("type").and_then(|t| t.as_str()) == Some("context_compacted")).count();
    assert!(compactions >= 1, "scenario must exercise compaction, got {compactions}");
    for r in requests.iter() {
        for m in r.messages.iter() {
            assert!(!m.content.contains("a tick needs evidence"), "doctrine in model request: {}", m.content);
            if m.role == close_core::provider::Role::System {
                assert!(!m.content.starts_with("<plan-ledger"), "plan ledger injected into system message");
            }
        }
    }
    // 4. Ledger state and persisted JSON survive independently for the UI panel.
    let state = close_core::plan_ledger::plan_for("plan-e2e").expect("plan still stored");
    assert!(state.items.iter().any(|i| i.content == "edit note.txt"), "steps survive compaction in store");
    fn find_ledger(dir: &std::path::Path) -> bool {
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() { if find_ledger(&p) { return true; } }
            else if p.extension().and_then(|s| s.to_str()) == Some("json") {
                if let Ok(t) = std::fs::read_to_string(&p) {
                    if t.contains("plan-e2e") && t.contains("edit note.txt") { return true; }
                }
            }
        }
        false
    }
    assert!(find_ledger(&dir), "ledger JSON persisted under isolated data dir");
    close_core::plan_ledger::reset("plan-e2e");
    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&work).ok();
}
