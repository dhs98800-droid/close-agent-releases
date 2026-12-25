//! v3.2 old-tree red probe (compiles against BOTH main 7ced90f and the new tree).
//!
//! Demonstrates, with the pre-existing public Agent API only, two behavior gaps
//! the agent-loop work closes:
//!   1. Exclusive calls must form a barrier: a read call AFTER a mutating call
//!      may not start before the mutating call finished.
//!   2. The rolling pool must honor a bounded default cap (10, reference default)
//!      instead of spawning every concurrency-safe call at once.
//!
//! On the baseline tree (git archive 7ced90f) both assertions FAIL; on the new
//! tree both pass.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use close_core::agent::{Agent, AgentConfig};
use close_core::intercept::InterceptMode;
use close_core::provider::{
    ChatRequest, ChatResponse, ModelProvider, ModelToolCall, ProviderRegistry,
};
use close_core::tool::{FnTool, ToolRegistry, ToolSpec};
use close_core::tool_gate::{GateLimits, ToolGate};
use parking_lot::RwLock;
use serde_json::{json, Value};

struct ProbeProvider {
    replies: Mutex<VecDeque<ChatResponse>>,
}

impl ProbeProvider {
    fn new(replies: Vec<ChatResponse>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
        }
    }
}

impl ModelProvider for ProbeProvider {
    fn id(&self) -> &str {
        "probe"
    }
    fn model(&self) -> &str {
        "probe-model"
    }
    fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
        Ok(self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| ChatResponse::text("done\n[DONE]")))
    }
}

fn tool_calls(calls: Vec<(&str, &str, Value)>) -> ChatResponse {
    ChatResponse {
        content: String::new(),
        tool_calls: calls
            .into_iter()
            .map(|(id, name, args)| ModelToolCall {
                id: id.to_string(),
                name: name.to_string(),
                arguments: args,
                signature: None,
            })
            .collect(),
        usage: None,
        stop_reason: None,
    }
}

fn unlimited_gate() -> Option<Arc<ToolGate>> {
    // limit = 0 disables the process-wide gate so the probe measures the
    // LOOP's own scheduling, not a separate ceiling.
    Some(Arc::new(ToolGate::new(GateLimits::new(
        0,
        256,
        Duration::from_secs(30),
    ))))
}

#[test]
fn exclusive_call_is_a_barrier_between_parallel_reads() {
    let events = Arc::new(Mutex::new(Vec::<String>::new()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    for name in ["read_file", "write_file"] {
        let events = events.clone();
        let tool_name = name.to_string();
        tools.write().register(FnTool::new(
            ToolSpec {
                name: tool_name.clone(),
                description: "probe".into(),
                parameters: json!({}),
            },
            move |args| {
                let id = args["id"].as_str().unwrap_or("?").to_string();
                events.lock().unwrap().push(format!("start:{id}"));
                std::thread::sleep(Duration::from_millis(args["sleep_ms"].as_u64().unwrap_or(20)));
                events.lock().unwrap().push(format!("end:{id}"));
                Ok(format!("{tool_name}-{id}"))
            },
        ));
    }
    let provider = ProbeProvider::new(vec![
        tool_calls(vec![
            ("c1", "read_file", json!({"id": "r1", "sleep_ms": 90})),
            ("c2", "write_file", json!({"id": "w1", "sleep_ms": 25})),
            ("c3", "read_file", json!({"id": "r2", "sleep_ms": 25})),
        ]),
        ChatResponse::text("done\n[DONE]"),
    ]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(provider);
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "probe".into(),
            max_steps: 4,
            intercept: InterceptMode::Off,
            journal_enabled: false,
            tool_gate: unlimited_gate(),
            ..Default::default()
        },
    );
    let outcome = agent.run("barrier probe").expect("run succeeds");
    assert_eq!(outcome.tool_calls, 3);
    let evs = events.lock().unwrap().clone();
    let pos = |s: &str| evs.iter().position(|e| e == s).unwrap_or(usize::MAX);
    assert!(pos("start:r1") < pos("end:r1"), "log: {evs:?}");
    assert!(
        pos("end:r1") < pos("start:w1"),
        "exclusive call must wait for the preceding parallel pool: {evs:?}"
    );
    assert!(
        pos("end:w1") < pos("start:r2"),
        "a parallel call AFTER an exclusive call must wait for the barrier: {evs:?}"
    );
}

#[test]
fn default_parallel_pool_never_exceeds_ten_concurrent_bodies() {
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    {
        let active = active.clone();
        let peak = peak.clone();
        tools.write().register(FnTool::new(
            ToolSpec {
                name: "read_file".into(),
                description: "probe read".into(),
                parameters: json!({}),
            },
            move |_args| {
                let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(80));
                active.fetch_sub(1, Ordering::SeqCst);
                Ok("ok".to_string())
            },
        ));
    }
    let calls: Vec<(String, String, Value)> = (0..15)
        .map(|i| (format!("c{i}"), "read_file".to_string(), json!({"i": i})))
        .collect();
    let provider = ProbeProvider::new(vec![
        tool_calls(
            calls
                .iter()
                .map(|(id, name, args)| (id.as_str(), name.as_str(), args.clone()))
                .collect(),
        ),
        ChatResponse::text("done\n[DONE]"),
    ]);
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(provider);
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "probe".into(),
            max_steps: 4,
            intercept: InterceptMode::Off,
            journal_enabled: false,
            tool_gate: unlimited_gate(),
            ..Default::default()
        },
    );
    let outcome = agent.run("pool cap probe").expect("run succeeds");
    assert_eq!(outcome.tool_calls, 15);
    let p = peak.load(Ordering::SeqCst);
    assert!(
        p <= 10,
        "default rolling pool cap is 10; observed {p} concurrent tool bodies"
    );
    assert!(p >= 2, "the pool must still run safe calls concurrently (observed {p})");
}
