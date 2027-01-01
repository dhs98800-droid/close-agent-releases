//! v5.3.1 — a failed turn keeps its transcript.
//!
//! In the Linux sandbox a provider timeout after 20 minutes of tool work
//! returned Err from run_continued; the TUI's history stayed empty, so the
//! user's next "continue" got "I don't have context about the previous task".
//! Agent::last_turn_transcript now publishes the partial transcript even on
//! Err, and the TUI restores it.

use super::*;
use crate::provider::{ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry, Role};
use std::sync::atomic::{AtomicUsize, Ordering};

struct FailAfterToolCall {
    calls: AtomicUsize,
}

impl ModelProvider for FailAfterToolCall {
    fn id(&self) -> &str {
        "fail-after-tool"
    }
    fn model(&self) -> &str {
        "fail-after-tool-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Ok(ChatResponse {
                content: String::new(),
                tool_calls: vec![ModelToolCall {
                    id: "call-1".into(),
                    name: "add".into(),
                    arguments: serde_json::json!({}),
                    signature: None,
                }],
                usage: None,
                stop_reason: None,
            })
        } else {
            Err(anyhow::anyhow!("simulated provider outage"))
        }
    }
}

#[test]
fn a_provider_error_after_tool_work_keeps_the_partial_transcript() {
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(FailAfterToolCall { calls: AtomicUsize::new(0) });
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "add".into(),
            description: "add".into(),
            parameters: serde_json::json!({}),
        },
        |_| Ok("4".to_string()),
    ));
    let config = AgentConfig {
        provider_id: "fail-after-tool".into(),
        max_steps: 4,
        intercept: crate::intercept::InterceptMode::Off,
        journal_enabled: false,
        ..Default::default()
    };
    let agent = Agent::new(providers, tools, config);
    let history = vec![
        ChatMessage::system("system contract"),
        ChatMessage::user("first question"),
    ];
    let err = agent
        .run_continued(history, "continue please")
        .expect_err("the provider fails on the second request");
    assert!(err.to_string().contains("simulated provider outage"), "{err}");
    let partial = agent
        .last_turn_transcript()
        .expect("a failed turn must still publish its transcript");
    assert!(
        partial
            .iter()
            .any(|m| m.role == Role::User && m.content.contains("continue please")),
        "the new user turn must be in the transcript: {partial:?}"
    );
    assert!(
        partial.iter().any(|m| m.role == Role::Tool && m.content.contains('4')),
        "the tool result produced before the error must survive: {partial:?}"
    );
    assert!(
        partial.iter().any(|m| m.role == Role::Assistant && !m.tool_calls.is_empty()),
        "the assistant tool-call step must survive so the next turn can replay it: {partial:?}"
    );
}
