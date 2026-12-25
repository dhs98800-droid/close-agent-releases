//! v1.1.22 — the advisor really reaches the worker's next request.
//!
//! The unit tests in advisor.rs prove the POLICY and the parsing. This proves
//! the WIRING: a tool-using worker consults a second provider, and the note it
//! gets is visible in the very next request — not merely counted.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use close_core::advisor::{Advisor, AdvisorConfig, AdvisorMode};
use close_core::agent::{Agent, AgentConfig};
use close_core::provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
};
use close_core::tool::{Tool, ToolArgs, ToolOutput, ToolRegistry, ToolSpec};

struct EchoTool;
impl Tool for EchoTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "echo".into(),
            description: "Test-only echo.".into(),
            parameters: serde_json::json!({"type":"object","required":[],"properties":{}}),
        }
    }
    fn run(&self, _args: ToolArgs) -> anyhow::Result<ToolOutput> {
        Ok("echo-ok".into())
    }
}

/// Worker: turn 1 asks for the echo tool, turn 2 answers in prose.
struct Worker {
    calls: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<Vec<ChatMessage>>>>,
}

impl ModelProvider for Worker {
    fn id(&self) -> &str {
        "worker-test"
    }
    fn model(&self) -> &str {
        "worker-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(req.messages.clone());
        if n == 0 {
            Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ModelToolCall {
                    id: "call-1".into(),
                    name: "echo".into(),
                    arguments: serde_json::json!({}),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            })
        } else {
            Ok(ChatResponse::text("done"))
        }
    }
}

struct AdvisorModel {
    calls: Arc<AtomicUsize>,
}

impl ModelProvider for AdvisorModel {
    fn id(&self) -> &str {
        "advisor-test"
    }
    fn model(&self) -> &str {
        "advisor-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ChatResponse::text(
            "VERDICT: CAUTION\nFINDINGS: the echo result is not verified\nRISKS: none\nNEXT: read the output",
        ))
    }
}

#[test]
fn the_advisor_note_rides_in_the_next_request() {
    let worker_calls = Arc::new(AtomicUsize::new(0));
    let advisor_calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::new(Mutex::new(Vec::new()));

    let providers = Arc::new(ProviderRegistry::new());
    providers.register(Worker {
        calls: worker_calls.clone(),
        seen: seen.clone(),
    });

    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    tools.read().register(EchoTool);

    let dir = tempfile::tempdir().unwrap();
    let cfg = AgentConfig {
        max_steps: 3,
        provider_id: "worker-test".into(),
        cwd: dir.path().to_string_lossy().to_string(),
        task_id: "t-advisor".into(),
        session_id: "s-advisor".into(),
        journal_enabled: false,
        // The loop ledger persists per session id. With no dir override this
        // fixture wrote loop-s-advisor.jsonl into the REAL data root, so the
        // Nth run of this test saw its single echo call as a repeat and
        // injected a loop reminder after the tool result — which made the
        // advisor fall back to a user note on alternating runs (50% red).
        loop_state_dir: Some(dir.path().join("loop_state").to_string_lossy().to_string()),
        intercept: close_core::intercept::InterceptMode::Off,
        judge_enabled: false,
        ..Default::default()
    };

    let advisor = Arc::new(Advisor::new(
        Arc::new(AdvisorModel { calls: advisor_calls.clone() }),
        "advisor-model",
        AdvisorConfig {
            enabled: true,
            profile: "advisor".into(),
            mode: AdvisorMode::Auto,
            max_per_turn: 1,
            every_steps: 0,
        },
    ));

    let agent = Agent::new(providers, tools, cfg).with_advisor(advisor.clone());
    let outcome = agent.run("do the thing").unwrap();

    assert!(outcome.steps >= 2, "the worker must take a second step");
    assert_eq!(
        advisor_calls.load(Ordering::SeqCst),
        1,
        "auto mode must consult exactly once (plan check, budget 1)"
    );
    let seen = seen.lock().unwrap();
    assert!(seen.len() >= 2, "the worker must have made two requests");
    let second = &seen[1];
    // v1.1.22 (review fix): the note is appended to the trailing TOOL result,
    // not pushed as a second consecutive user turn — Anthropic rejects two user
    // roles in a row, and after a tool batch the last message is role=tool.
    let note = second
        .iter()
        .find(|m| {
            m.role != close_core::provider::Role::System
                && m.content.contains("[ADVISOR REVIEW")
        })
        .expect("the advice must be in the SECOND request");
    assert_eq!(
        note.role,
        close_core::provider::Role::Tool,
        "after a tool batch the note must extend the tool result, not add a user turn"
    );
    assert!(
        note.content.contains("the echo result is not verified"),
        "the advisor's text must survive verbatim"
    );
    assert!(
        note.content.contains("internal, not the user"),
        "the note must be marked internal so it is not mistaken for user speech"
    );
}
