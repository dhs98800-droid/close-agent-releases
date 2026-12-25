//! v3.0.6 — a failure must change the next attempt.
//!
//! These tests drive the REAL agent loop (not the ledger alone) with a fake
//! provider, because the defect was in the loop: it counted consecutive
//! failures, printed a reminder, reset the counter, and let the model send the
//! same call again. What is pinned here:
//!
//! 1. three failures of one operation close that road: the fourth identical call
//!    does NOT reach the tool;
//! 2. a model that keeps re-sending the refused call is stopped by a second
//!    budget, not left to spin to max_steps;
//! 3. the turn closes as a strategy failure and names the excluded direction;
//! 4. a dead end recorded before a compaction still blocks the call in a later
//!    turn — the ledger is read back from the checkpoint, not from a variable.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use close_core::agent::{Agent, AgentConfig, AgentPhase};
use close_core::provider::{
    ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
};
use close_core::strategy::StrategyLedger;
use close_core::tool::{FnTool, ToolRegistry, ToolSpec};
use close_core::turn_outcome::Terminal;
use serde_json::json;

/// A provider that asks for the same failing tool call on every request.
struct RepeatCall {
    seen: Arc<Mutex<Vec<String>>>,
}

impl ModelProvider for RepeatCall {
    fn id(&self) -> &str {
        "repeat-call"
    }
    fn model(&self) -> &str {
        "fake-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let joined = req
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        self.seen.lock().unwrap().push(joined);
        Ok(ChatResponse {
            content: String::new(),
            tool_calls: vec![ModelToolCall {
                id: format!("c{}", req.messages.len()),
                name: "flaky_probe".to_string(),
                arguments: json!({"target": "same"}),
                signature: None,
            }],
            ..Default::default()
        })
    }
}

fn failing_tool(executions: Arc<AtomicUsize>) -> FnTool {
    FnTool::new(
        ToolSpec {
            name: "flaky_probe".to_string(),
            description: "always fails".to_string(),
            parameters: json!({"type": "object", "properties": {"target": {"type": "string"}}}),
        },
        move |_args| {
            executions.fetch_add(1, Ordering::SeqCst);
            Err(anyhow::anyhow!("probe exploded: no such symbol"))
        },
    )
}

fn build(executions: Arc<AtomicUsize>) -> (Agent, Arc<Mutex<Vec<String>>>) {
    let providers = Arc::new(ProviderRegistry::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    providers.register(RepeatCall { seen: seen.clone() });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    tools.read().register(failing_tool(executions));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "repeat-call".into(),
            max_steps: 12,
            ..Default::default()
        },
    );
    (agent, seen)
}

#[test]
fn the_fourth_identical_call_never_reaches_the_tool() {
    let executions = Arc::new(AtomicUsize::new(0));
    let (agent, seen) = build(executions.clone());
    let outcome = agent
        .run("make the probe work")
        .expect("the turn must return");

    // 1. Threshold: exactly three attempts ran.
    assert_eq!(
        executions.load(Ordering::SeqCst),
        3,
        "the same failing call ran more than FAILURE_THRESHOLD times"
    );
    assert_eq!(
        outcome.tool_calls, 3,
        "refused calls must not count as executed"
    );

    // 2. The refusal is visible to the model, with the recorded reason.
    let transcript = seen.lock().unwrap().join("\n");
    assert!(
        transcript.contains("refused: flaky_probe(target=same) already failed 3 times"),
        "the model must be told the road is closed: {transcript}"
    );
    assert!(
        transcript.contains("recorded dead end"),
        "the refusal must say it is recorded: {transcript}"
    );

    // 3. The turn is bounded: two refused re-sends close it, not max_steps.
    assert_eq!(
        outcome.ended_by, "strategy_exhausted",
        "ended_by: {}",
        outcome.ended_by
    );
    assert_eq!(outcome.phase, AgentPhase::Failed);
    match &outcome.terminal {
        Terminal::Failed { stage, cause } => {
            assert_eq!(stage, "strategy");
            assert!(cause.contains("Stopped"), "cause: {cause}");
        }
        other => panic!("expected a strategy failure, got {other:?}"),
    }

    // 4. The closing answer names the excluded direction.
    assert!(
        outcome.answer.contains("Excluded directions"),
        "the answer must carry the failure report: {}",
        outcome.answer
    );
    assert!(
        outcome.answer.contains("flaky_probe(target=same)"),
        "the report must name the operation: {}",
        outcome.answer
    );
}

#[test]
fn a_dead_end_from_a_checkpoint_blocks_the_call_in_a_later_turn() {
    let executions = Arc::new(AtomicUsize::new(0));
    let (agent, seen) = build(executions.clone());

    // This is what a compaction round leaves behind: the operation under
    // Blockers, as an X line.
    let checkpoint = "[compacted] 6 earlier message(s) folded into a loss-aware checkpoint\n\n\
        ## Blockers\n\
        X1: flaky_probe(target=same) — failed 3x (epoch 0): probe exploded: no such symbol\n\n\
        ## Key Decisions\n(none)\n";
    let messages = vec![
        close_core::provider::ChatMessage::system("sys"),
        close_core::provider::ChatMessage::system(checkpoint),
        close_core::provider::ChatMessage::user("continue"),
    ];
    let outcome = agent
        .run_from(messages, None)
        .expect("the turn must return");

    assert_eq!(
        executions.load(Ordering::SeqCst),
        0,
        "a dead end read back from the checkpoint must not run again"
    );
    let transcript = seen.lock().unwrap().join("\n");
    assert!(
        transcript.contains("flaky_probe(target=same)"),
        "the restored dead end must be named: {transcript}"
    );
    assert_eq!(outcome.ended_by, "strategy_exhausted");
}

#[test]
fn compaction_renders_the_ledger_into_the_blockers_section() {
    use close_core::agent::{compact_messages_with_report_and_strategy, CompactLevel};

    let mut ledger = StrategyLedger::new();
    let args = json!({"command": "cargo test --test dead"});
    for _ in 0..3 {
        ledger.observe(
            "run_shell",
            &args,
            false,
            "error[E0425]: cannot find value",
            false,
        );
    }
    assert_eq!(ledger.excluded().len(), 1);

    let mut messages = vec![
        close_core::provider::ChatMessage::system("sys"),
        close_core::provider::ChatMessage::user("fix the build"),
    ];
    for i in 0..10 {
        messages.push(close_core::provider::ChatMessage::assistant(format!(
            "working on step {i} with a long explanation so the fold has something to fold"
        )));
        messages.push(close_core::provider::ChatMessage::tool(
            format!("t{i}"),
            "run_shell".to_string(),
            "error[E0425]: cannot find value\n".to_string(),
        ));
    }
    messages.push(close_core::provider::ChatMessage::user("continue"));
    let (compacted, _) = compact_messages_with_report_and_strategy(
        &messages,
        200,
        2,
        CompactLevel::Auto,
        Some(&ledger),
    );

    let checkpoint = compacted
        .messages
        .iter()
        .find(|m| m.content.starts_with("[compacted]"))
        .expect("a compaction round must emit a checkpoint");
    assert!(
        checkpoint.content.contains("## Blockers"),
        "the section the ledger rides in must exist: {}",
        checkpoint.content
    );
    assert!(
        checkpoint
            .content
            .contains("X1: run_shell(cargo test --test dead)"),
        "the dead end must survive the fold: {}",
        checkpoint.content
    );
    // And it is readable back out of the transcript.
    let restored = StrategyLedger::restore(&compacted.messages);
    assert_eq!(restored.excluded().len(), 1);
}

/// A provider that asks for TWO identical calls per round. This is the batch
/// boundary: once the ledger closes the road, the second call of the same
/// assistant message must not slip through and execute.
struct BatchCall {
    seen: Arc<Mutex<Vec<String>>>,
}

impl ModelProvider for BatchCall {
    fn id(&self) -> &str {
        "batch-call"
    }
    fn model(&self) -> &str {
        "fake-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let joined = req
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        self.seen.lock().unwrap().push(joined);
        let round = req.messages.len();
        Ok(ChatResponse {
            content: String::new(),
            tool_calls: vec![
                ModelToolCall {
                    id: format!("a{round}"),
                    name: "flaky_probe".to_string(),
                    arguments: json!({"target": "same"}),
                    signature: None,
                },
                ModelToolCall {
                    id: format!("b{round}"),
                    name: "flaky_probe".to_string(),
                    arguments: json!({"target": "same"}),
                    signature: None,
                },
            ],
            ..Default::default()
        })
    }
}

#[test]
fn a_batch_stops_at_the_threshold_even_mid_message() {
    let executions = Arc::new(AtomicUsize::new(0));
    let providers = Arc::new(ProviderRegistry::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    providers.register(BatchCall { seen: seen.clone() });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    tools.read().register(failing_tool(executions.clone()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "batch-call".into(),
            max_steps: 12,
            ..Default::default()
        },
    );

    let outcome = agent
        .run("probe twice per round")
        .expect("the turn must return");
    assert_eq!(
        executions.load(Ordering::SeqCst),
        3,
        "the third failure must stop the batch, not just the round"
    );
    assert_eq!(outcome.tool_calls, 3);
    assert_eq!(outcome.ended_by, "strategy_exhausted");
}
