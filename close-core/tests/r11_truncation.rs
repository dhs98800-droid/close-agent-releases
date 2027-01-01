//! v3.0 R11-A: a reply cut by the output-token limit is never reported Done.
//!
//! The three vendor fixtures (one per wire) live next to their parsers, because
//! the parse functions are private and the fixture must sit on the parse point:
//! `openai_provider::tests::a_non_streaming_length_finish_reason_is_truncation`,
//! `providers::anthropic::tests::a_max_tokens_stop_reaches_the_one_shot_response_as_truncation`,
//! `providers::gemini::tests::a_max_tokens_finish_reason_reaches_the_one_shot_response_as_truncation`.
//! Each of them asserts that the parsed answer carries `StopReason::Length` AND
//! that such a claim lands on NeedsInput, never Done.
//!
//! This file covers the part a fixture cannot: the REAL loop. A provider that
//! always stops at the limit must (1) be continued rather than accepted,
//! (2) end the turn as needs_input once the bounded continuation is spent, and
//! (3) leave the fixed line in the answer the user and the history get.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use close_core::agent::{Agent, AgentConfig};
use close_core::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry, StopReason};
use close_core::tool::ToolRegistry;
use close_core::turn_outcome::{truncation_downgrades, Terminal, TRUNCATED_ANSWER_NOTE};

/// Answers every request with prose cut off at the output-token limit.
struct TruncatingProvider {
    calls: Arc<AtomicUsize>,
}

impl ModelProvider for TruncatingProvider {
    fn id(&self) -> &str {
        "truncating"
    }
    fn model(&self) -> &str {
        "truncating-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ChatResponse {
            content: "\u{7b2c}\u{4e00}\u{6bb5}\u{5199}\u{5b8c}\u{4e86}\u{ff0c}\u{7b2c}\u{4e8c}\u{6bb5}".to_string(),
            tool_calls: Vec::new(),
            usage: None,
            stop_reason: Some(StopReason::Length),
        })
    }
}

#[test]
fn a_truncated_turn_is_never_done_and_says_so() {
    let calls = Arc::new(AtomicUsize::new(0));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(TruncatingProvider { calls: calls.clone() });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    let events: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));

    let sink = events.clone();
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "truncating".to_string(),
            max_steps: 12,
            system_prompt: "be brief".to_string(),
            context_window: 8_192,
            journal_enabled: false,
            ..Default::default()
        },
    )
    .with_event_sink(move |json| {
        sink.lock().unwrap().push(json.to_string());
    });

    let outcome = agent.run("\u{628a}\u{8fd9}\u{4efd}\u{62a5}\u{544a}\u{5199}\u{5b8c}").expect("the turn must run");

    // (1) The cut reply was NOT accepted: the loop asked again, bounded, instead
    // of settling on the fragment. Five calls = the first answer plus the four
    // continuations the cap allows.
    assert_eq!(
        calls.load(Ordering::SeqCst),
        5,
        "a truncated reply must be continued, bounded - not accepted"
    );

    // (2) The terminal state is needs_input, never done.
    let terminal = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|j| serde_json::from_str::<serde_json::Value>(j).ok())
        .find(|v| v.get("type").and_then(|t| t.as_str()) == Some("turn_outcome"))
        .and_then(|v| v.get("terminal").and_then(|t| t.as_str()).map(str::to_string))
        .expect("the loop must publish a turn_outcome event");
    assert_ne!(terminal, "done", "a truncated turn reported as done is the bug");
    assert_eq!(terminal, "needs_input");

    // (3) The fixed line is in the answer the UI and the history get.
    assert!(
        outcome.answer.contains(TRUNCATED_ANSWER_NOTE),
        "the fixed truncation line is missing: {:?}",
        outcome.answer
    );
}

/// The rule itself, without a loop: a truncated claim degrades, everything else
/// is untouched.
#[test]
fn only_a_done_claim_is_downgraded_by_truncation() {
    assert_eq!(truncation_downgrades(Terminal::Done, true), Terminal::NeedsInput);
    assert_eq!(truncation_downgrades(Terminal::Done, false), Terminal::Done);
    assert_eq!(truncation_downgrades(Terminal::Blocked, true), Terminal::Blocked);
    assert_eq!(truncation_downgrades(Terminal::Cancelled, true), Terminal::Cancelled);
    assert_eq!(truncation_downgrades(Terminal::NeedsInput, true), Terminal::NeedsInput);
    // The line names the truncation, so the UI and the history cannot drift.
    assert!(TRUNCATED_ANSWER_NOTE.contains("cut off"), "{TRUNCATED_ANSWER_NOTE}");
}
