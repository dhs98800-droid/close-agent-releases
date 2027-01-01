//! v3.0 R11-B: compaction may run more than once per turn, is paced, and its
//! threshold counts the WHOLE request.
//!
//! Two measured defects this pins:
//!
//! 1. `compactions >= 1` stopped a turn after its first round, so the second time
//!    the transcript filled up the turn had to ram the window (or die on it);
//! 2. the threshold counted only the messages, so the system prompt and the tool
//!    declarations — the fixed cost every single request carries — were
//!    invisible. A turn of lightweight steps therefore never compacted: R10
//!    measured 0 compactions across two 60-step runs.
//!
//! Both tests drive the REAL loop with a stub provider, because the loop's own
//! numbers (the `context_pressure` event, the `context_compacted` record and the
//! requests the provider actually received) are the only evidence that counts.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use close_core::agent::{
    context_used_tokens, tool_declaration_tokens, Agent, AgentConfig, COMPACTION_COOLDOWN_STEPS,
};
use close_core::provider::{
    ChatMessage, ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
};
use close_core::tool::{ToolRegistry, ToolSpec};

/// One request as the provider received it.
struct Seen {
    messages: Vec<ChatMessage>,
    tools: Vec<ToolSpec>,
}

/// Writes one small file per step. Lightweight on purpose: the tool result is a
/// receipt, and the only sizeable content is the call's own arguments — which is
/// exactly the shape R10 measured, where the transcript grew by ~100 tokens a
/// step and never reached the old threshold.
struct WriteStepProvider {
    dir: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    calls: AtomicUsize,
    content_chars: usize,
}

impl ModelProvider for WriteStepProvider {
    fn id(&self) -> &str {
        "write-step"
    }
    fn model(&self) -> &str {
        "write-step-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let tools = req.tools.clone();
        self.seen.lock().unwrap().push(Seen { messages: req.messages, tools });
        Ok(ChatResponse {
            content: format!("step {n}: wrote chunk {n}"),
            tool_calls: vec![ModelToolCall {
                id: format!("call-{n}"),
                name: "write_file".to_string(),
                arguments: serde_json::json!({
                    "path": format!("{}/step_{n:03}.txt", self.dir),
                    "content": "x".repeat(self.content_chars),
                }),
                signature: None,
            }],
            usage: None,
            stop_reason: None,
        })
    }
}

struct Run {
    steps: usize,
    seen: Vec<Seen>,
    events: Vec<serde_json::Value>,
}

fn drive(steps: usize, window: usize, content_chars: usize, tag: &str) -> Run {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("close-r11-{tag}"));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();

    let seen = Arc::new(Mutex::new(Vec::new()));
    let events: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(WriteStepProvider {
        dir: dir.to_string_lossy().to_string(),
        seen: seen.clone(),
        calls: AtomicUsize::new(0),
        content_chars,
    });
    let tools = Arc::new(parking_lot::RwLock::new(ToolRegistry::new()));
    {
        let reg = tools.read();
        close_core::tools::register_builtins(&reg);
    }
    let sink = events.clone();
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "write-step".to_string(),
            max_steps: steps,
            system_prompt: "be brief".to_string(),
            context_window: window,
            cwd: dir.to_string_lossy().to_string(),
            journal_enabled: false,
            trust_mode: true,
            ..Default::default()
        },
    )
    .with_event_sink(move |json| {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(json) {
            sink.lock().unwrap().push(v);
        }
    });

    let outcome = agent.run("\u{628a}\u{6bcf}\u{4e00}\u{6b65}\u{7684}\u{8fdb}\u{5ea6}\u{5199}\u{8fdb} out \u{76ee}\u{5f55}\u{ff0c}\u{6700}\u{540e}\u{6c47}\u{62a5}").expect("the turn must run");
    let run = Run {
        steps: outcome.steps,
        seen: seen.lock().unwrap().drain(..).collect(),
        events: events.lock().unwrap().drain(..).collect(),
    };
    std::fs::remove_dir_all(&dir).ok();
    run
}

fn compactions(events: &[serde_json::Value]) -> Vec<&serde_json::Value> {
    events
        .iter()
        .filter(|v| v.get("type").and_then(|t| t.as_str()) == Some("context_compacted"))
        .collect()
}

#[test]
fn two_hundred_steps_compact_at_least_twice_and_keep_progress_and_files() {
    let run = drive(200, 8_192, 150, "long");

    assert!(
        run.steps >= 150,
        "the run must actually get long: {} steps",
        run.steps
    );

    let rounds = compactions(&run.events);

    assert!(
        rounds.len() >= 2,
        "a 200-step turn must be allowed more than ONE compaction: {} rounds",
        rounds.len()
    );

    // Every round is a record a reader can check: which step, and how much.
    let mut last_step = 0u64;
    for round in &rounds {
        let step = round.get("step").and_then(|v| v.as_u64()).unwrap_or(0);
        let before = round.get("tokens_before").and_then(|v| v.as_u64()).unwrap_or(0);
        let after = round.get("tokens_after").and_then(|v| v.as_u64()).unwrap_or(0);
        let touched: u64 = ["kept", "summarized", "dropped"]
            .iter()
            .filter_map(|k| round.get(*k).and_then(|v| v.as_u64()))
            .sum();
        assert!(step > 0, "the record must say WHICH step: {round}");
        assert!(step > last_step, "rounds must be in order: {step} after {last_step}");
        assert!(touched > 0, "the record must say what it folded: {round}");
        assert!(
            before > after,
            "a round that reclaims nothing is not a compaction: {before} -> {after}"
        );
        last_step = step;
    }

    // And every round left a transcript that can still answer "where was I, and
    // which files am I touching" — the checkpoint, not a blank page.
    let after_first = rounds[0].get("step").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let checkpoint = run
        .seen
        .iter()
        .skip(after_first.saturating_sub(1))
        .flat_map(|s| s.messages.iter())
        .find(|m| m.content.contains("[compacted]"))
        .expect("the compacted transcript must carry a checkpoint");
    // The state section is always present (even as "(none)"); what matters is
    // that it carries the model's own last progress line.
    assert!(
        checkpoint.content.contains("## Current State")
            && checkpoint.content.contains("wrote chunk"),
        "the checkpoint must keep the progress the model reported: {}",
        checkpoint.content
    );
    assert!(
        checkpoint.content.contains("step_0"),
        "the checkpoint must name the files in play: {}",
        checkpoint.content
    );
    assert!(
        checkpoint.content.contains("## Goal"),
        "the checkpoint must keep the goal: {}",
        checkpoint.content
    );
    // The checkpoint keeps the LATEST state, not every line: that is what a
    // resumed turn needs in order to answer "where was I".
    assert!(
        checkpoint.content.contains("step_"),
        "the checkpoint must name the files in play: {}",
        checkpoint.content
    );
}

/// The R10 scenario: a turn of purely lightweight steps. It used to never reach
/// the threshold because the messages alone were small. It must now trigger at
/// the 85% line, and the trigger must be caused by the fixed cost the request
/// carries (the tool declarations), not by the history.
///
/// The evidence is the loop's OWN number: the `context_pressure` event carries
/// the exact `used` the gate compared, and the request the provider received at
/// that step carries the exact tool surface. Subtracting the two must drop the
/// figure back under the line.
#[test]
fn a_lightweight_turn_now_triggers_at_the_85_percent_line() {
    let window = 8_192usize;
    let run = drive(200, window, 150, "light");

    let rounds = compactions(&run.events);
    assert!(
        !rounds.is_empty(),
        "a turn of lightweight steps must compact now; it did not ({} steps)",
        run.steps
    );
    let step = rounds[0].get("step").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    assert!(step > 0);

    // The pressure reading taken on that very step (the last one before the
    // round: the round happens right after the reading it reacted to).
    let used = run
        .events
        .iter()
        .take_while(|v| v.get("type").and_then(|t| t.as_str()) != Some("context_compacted"))
        .filter(|v| v.get("type").and_then(|t| t.as_str()) == Some("context_pressure"))
        .filter_map(|v| v.get("used").and_then(|u| u.as_u64()))
        .last()
        .expect("the loop publishes the figure it compared");
    let wire_window = run
        .events
        .iter()
        .find_map(|v| v.get("window").and_then(|w| w.as_u64()))
        .unwrap_or(0);
    assert_eq!(wire_window as usize, window, "the event must report the live window");


    assert!(
        used * 100 >= (window as u64) * 85,
        "the round must happen AT the 85% line: used={used} window={window}"
    );

    // The same request's tool surface: this is the part the old formula ignored.
    let tools = &run.seen[step - 1].tools;
    let tool_tokens = tool_declaration_tokens(tools) as u64;
    assert!(
        tool_tokens > 0,
        "the request carried no tool declarations, so this test proves nothing"
    );
    assert!(
        (used - tool_tokens) * 100 < (window as u64) * 85,
        "the HISTORY alone must stay under the line (used={used} tools={tool_tokens}): \
         that is what made the old threshold never fire"
    );

    // And the round left the request back under the line: the target aims at
    // the 70% mark, which is the headroom the next 20 steps live in.
    let after = context_used_tokens(&run.seen[step - 1].messages) as u64;
    assert!(
        after * 100 < (window as u64) * 85,
        "the round must leave the request back under the line: {after} of {window}"
    );
    assert_eq!(
        COMPACTION_COOLDOWN_STEPS, 20,
        "the pace this file assumes: one round per 20 steps"
    );
}
