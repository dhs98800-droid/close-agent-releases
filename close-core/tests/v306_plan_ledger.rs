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

fn is_plan_block(m: &ChatMessage) -> bool {
    m.role == close_core::provider::Role::System && m.content.starts_with("<plan-ledger")
}

#[test]
fn the_loop_refuses_a_bare_claim_and_keeps_the_plan_across_compaction() {
    let dir = std::env::temp_dir().join(format!("close-v306-plan-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();
    // Persistence and the journal both key off the data dir; keep the developer's
    // real ~/.local/share/close untouched.
    std::env::set_var("CLOSE_CODE_DATA_DIR", &dir);
    std::env::set_var("CLOSE_CODE_HOME", &dir);
    // The WORKSPACE must live outside the data dir: write_file refuses to touch
    // Close's own data/journal tree, and a fixture inside it would prove nothing
    // but that guard.
    let work = std::env::temp_dir().join(format!("close-v306-plan-work-{}", std::process::id()));
    std::fs::remove_dir_all(&work).ok();
    std::fs::create_dir_all(&work).unwrap();
    close_core::plan_ledger::reset("plan-e2e");

    let seen = Arc::new(Mutex::new(Vec::new()));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(ScriptedPlan {
        dir: work.to_string_lossy().to_string(),
        seen: seen.clone(),
        calls: AtomicUsize::new(0),
    });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.read();
        close_core::tools::register_builtins(&reg);
    }
    let events: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "scripted-plan".to_string(),
            task_id: "plan-e2e".to_string(),
            max_steps: 20,
            system_prompt: "be brief".to_string(),
            context_window: 8_192,
            cwd: work.to_string_lossy().to_string(),
            journal_enabled: true,
            trust_mode: true,
            ..Default::default()
        },
    )
    .with_event_sink(move |json| {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(json) {
            sink.lock().unwrap().push(v);
        }
    });
    let outcome = agent.run("edit a note and keep the plan honest").expect("the turn must run");
    let requests: Vec<Seen> = seen.lock().unwrap().drain(..).collect();
    let events: Vec<serde_json::Value> = events.lock().unwrap().drain(..).collect();

    assert!(requests.len() >= 6, "the script must have run, got {} requests", requests.len());
    assert!(outcome.steps > 0);

    // ── 1. the plan block rides on the FIRST request, before any plan exists,
    //      only once the tool has been called. Request 1 has no block.
    assert!(
        !requests[0].messages.iter().any(is_plan_block),
        "no plan yet, so no block"
    );

    // ── 2. the false claim was refused, and the model SAW the refusal.
    let after_claim = &requests[2];
    let refusal = after_claim
        .messages
        .iter()
        .filter(|m| m.role == close_core::provider::Role::Tool)
        .map(|m| m.content.clone())
        .find(|c| c.contains("todo_write"))
        .or_else(|| {
            after_claim
                .messages
                .iter()
                .filter(|m| m.role == close_core::provider::Role::Tool)
                .map(|m| m.content.clone())
                .next_back()
        })
        .unwrap_or_default();
    assert!(
        refusal.contains("REFUSED completions"),
        "the model must be told its claim was refused, got: {refusal}"
    );
    assert!(
        refusal.contains("no action since this step started"),
        "the refusal must say WHY, got: {refusal}"
    );
    assert!(
        refusal.contains("[>] edit note.txt"),
        "the step must still read in_progress, got: {refusal}"
    );

    // ── 3. after the real write, the honest tick is accepted with progress.
    // NOTE: pick by CONTENT, not per-request: the revision-1 answer also says
    // "evidenced" (0/2) and comes first in every request.
    let after_tick = requests
        .iter()
        .flat_map(|r| r.messages.iter())
        .filter(|m| m.role == close_core::provider::Role::Tool)
        .map(|m| m.content.clone())
        .find(|c| c.contains("evidence: write_file") && c.contains("evidenced"))
        .expect("an accepted tick must carry its evidence");
    assert!(after_tick.contains("progress 50%"), "computed progress: {after_tick}");

    // ── 4. compaction really happened…
    let compactions = events
        .iter()
        .filter(|v| v.get("type").and_then(|t| t.as_str()) == Some("context_compacted"))
        .count();
    assert!(compactions >= 1, "the scenario must exercise compaction, got {compactions}");

    // ── 5. …and the LAST request still carries the plan, with its progress,
    //      while the transcript no longer carries the todo_write call itself.
    let last = requests.last().expect("at least one request");
    let block = last
        .messages
        .iter()
        .find(|m| is_plan_block(m))
        .map(|m| m.content.clone())
        .unwrap_or_default();
    assert!(!block.is_empty(), "the plan block vanished after compaction");
    assert!(block.contains("edit note.txt"), "the steps must survive: {block}");
    assert!(block.contains("progress=\"50%\""), "the computed rate must survive: {block}");
    assert!(
        !last
            .messages
            .iter()
            .any(|m| m.tool_calls.iter().any(|c| c.name == "todo_write")),
        "the compaction must have folded the original todo_write call away, \
         otherwise this test would not prove the block is the carrier"
    );

    close_core::plan_ledger::reset("plan-e2e");
    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&work).ok();
}
