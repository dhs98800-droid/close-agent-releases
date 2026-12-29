//! v3.0 R2-A: a window that cannot hold its own floor must fail, not spin.
//!
//! The measured defect: a 4,096-token window whose system prompt needs ~6.5k
//! compacted, reported ladder_fits=false, and kept calling tools 75 times.
//! These tests pin the three decisions that replace the spin:
//!
//! 1. floor >= window  -> zero requests, one clear error;
//! 2. fit_request_to_window never cuts the system prompt, and reports failure;
//! 3. a small window gets the narrow surface (<= 6 tools) so the floor fits.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use close_core::agent::{
    compaction_target, fit_request_to_window, prompt_floor_tokens, Agent, AgentConfig,
    NARROW_WIRE_TOOLS,
};
use close_core::provider::{ChatRequest, ChatResponse, ModelProvider, ProviderRegistry};
use close_core::tool::ToolRegistry;

/// Records what the agent actually sent. A provider that is never called is
/// the only proof of "zero requests".
#[derive(Default)]
struct Recorder {
    sent: AtomicUsize,
    tools: AtomicUsize,
    names: std::sync::Mutex<Vec<String>>,
}

struct CountingProvider {
    rec: Arc<Recorder>,
}

impl ModelProvider for CountingProvider {
    fn id(&self) -> &str {
        "counting"
    }
    fn model(&self) -> &str {
        "counting-model"
    }
    fn chat(&self, req: ChatRequest) -> anyhow::Result<ChatResponse> {
        self.rec.sent.fetch_add(1, Ordering::SeqCst);
        self.rec.tools.store(req.tools.len(), Ordering::SeqCst);
        *self.rec.names.lock().unwrap() = req.tools.iter().map(|t| t.name.clone()).collect();
        Ok(ChatResponse {
            content: "done\n[DONE]".to_string(),
            tool_calls: Vec::new(),
            ..Default::default()
        })
    }
}

fn registry(rec: &Arc<Recorder>) -> Arc<ProviderRegistry> {
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(CountingProvider { rec: rec.clone() });
    providers
}

fn tools() -> Arc<parking_lot::RwLock<ToolRegistry>> {
    let reg = ToolRegistry::new();
    close_core::tools::register_builtins(&reg);
    Arc::new(parking_lot::RwLock::new(reg))
}

fn cfg(system: &str, window: usize) -> AgentConfig {
    AgentConfig {
        provider_id: "counting".into(),
        system_prompt: system.to_string(),
        context_window: window,
        max_steps: 2,
        ..Default::default()
    }
}

/// ~4 chars per ASCII token; 40k chars is about 10k tokens.
fn big_system(chars: usize) -> String {
    "x".repeat(chars)
}

#[test]
fn a_window_below_the_floor_sends_no_request() {
    let rec = Arc::new(Recorder::default());
    let agent = Agent::new(registry(&rec), tools(), cfg(&big_system(80_000), 2_048));
    let err = agent.run("do the thing").unwrap_err().to_string();
    assert_eq!(rec.sent.load(Ordering::SeqCst), 0, "no request may be sent");
    assert!(err.contains("over-window request"), "{err}");
    assert!(err.contains("needs at least"), "{err}");
    assert!(err.contains("Context window"), "{err}");
}

#[test]
fn the_floor_counts_the_system_prompt_and_the_tool_schemas() {
    let specs = tools().read().specs();
    let floor = prompt_floor_tokens(&big_system(4_000), &specs);
    assert!(floor >= 1_000, "40k chars of system prompt is ~10k tokens: {floor}");
    let only_system = prompt_floor_tokens(&big_system(4_000), &[]);
    assert!(floor > only_system, "tool schemas must add to the floor");
}

#[test]
fn fit_never_cuts_the_system_prompt_and_reports_failure() {
    use close_core::provider::ChatMessage;
    let mut msgs = vec![
        ChatMessage::system(big_system(40_000)),
        ChatMessage::user("hi".to_string()),
    ];
    let system_before = msgs[0].content.clone();
    // Window far too small for a 10k-token system prompt.
    let fitted = fit_request_to_window(&mut msgs, 500);
    assert!(!fitted, "it cannot fit and must say so");
    assert_eq!(msgs[0].content, system_before, "the system prompt must be untouched");
}

#[test]
fn compaction_refuses_to_summarise_into_a_sliver() {
    // 4096 window, 3900 floor: only ~132 tokens of history could survive.
    assert_eq!(compaction_target(4_096, 3_900), None);
    // v3.0 R11-B1: the target now aims at the 70% line instead of the window,
    // so a paced turn has room for the steps between two rounds. 16_384 * 70%
    // is below `window - floor - 64` (13_320), so the paced figure wins.
    assert_eq!(compaction_target(16_384, 3_000), Some(11_468));
    // A floor at or above the window has no target at all.
    assert_eq!(compaction_target(4_096, 8_000), None);
}

#[test]
fn a_small_window_gets_the_narrow_surface() {
    let rec = Arc::new(Recorder::default());
    let agent = Agent::new(registry(&rec), tools(), cfg("be brief", 8_192));
    agent.run("hi").expect("a small window with a small system prompt must run");
    let n = rec.tools.load(Ordering::SeqCst);
    let names = rec.names.lock().unwrap().clone();
    assert!(n > 0, "at least one tool must ride the wire");
    assert!(n <= 6, "a small window must not carry {n} schemas: {names:?}");
    for name in &names {
        assert!(
            NARROW_WIRE_TOOLS.contains(&name.as_str()),
            "{name} is not in the narrow surface"
        );
    }
}
