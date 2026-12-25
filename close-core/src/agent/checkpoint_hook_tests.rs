use super::*;
use crate::provider::{ChatRequest, ChatResponse, MockProvider, ModelProvider, ProviderRegistry};
use crate::tool::{FnTool, ToolRegistry, ToolSpec};
use parking_lot::RwLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

// v3.2: durable write-ahead checkpoints (fail-closed)
#[test]
fn before_request_checkpoint_failure_blocks_the_provider_call() {
    struct CountingProvider(Arc<AtomicUsize>);
    impl ModelProvider for CountingProvider {
        fn id(&self) -> &str {
            "counting"
        }
        fn model(&self) -> &str {
            "counting-model"
        }
        fn chat(&self, _req: ChatRequest) -> anyhow::Result<ChatResponse> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok(ChatResponse::text("answer\n[DONE]"))
        }
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(CountingProvider(calls.clone()));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "counting".into(),
            max_steps: 4,
            ..Default::default()
        },
    )
    .with_before_request(|_step| Err(anyhow::anyhow!("disk full")));
    let err = agent
        .run("work")
        .expect_err("checkpoint failure must abort the turn");
    assert!(
        err.to_string()
            .contains("checkpoint before model request failed"),
        "{err}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "the provider must not be called when the request checkpoint fails (fail-closed)"
    );
}

#[test]
fn before_request_checkpoint_receives_each_step() {
    let seen = Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));
    let seen_cb = seen.clone();
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(MockProvider::new("mock", "mock-model", "done\n[DONE]"));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "mock".into(),
            max_steps: 4,
            ..Default::default()
        },
    )
    .with_before_request(move |step| {
        seen_cb.lock().unwrap().push(step);
        Ok(())
    });
    let outcome = agent.run("hello").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    assert_eq!(*seen.lock().unwrap(), vec![1]);
}

#[test]
fn before_tool_checkpoint_failure_prevents_the_tool_body() {
    let ran = Arc::new(AtomicUsize::new(0));
    let ran_cb = ran.clone();
    let seen_calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_cb = seen_calls.clone();
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(MockProvider::new("mock", "mock-model", "done\n[DONE]").with_tool("add"));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "add".into(),
            description: "add".into(),
            parameters: serde_json::json!({}),
        },
        move |_| {
            ran_cb.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Ok("4".to_string())
        },
    ));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "mock".into(),
            max_steps: 4,
            ..Default::default()
        },
    )
    .with_before_tool(move |call_id, name, _args| {
        seen_cb.lock().unwrap().push(format!("{name}:{call_id}"));
        Err(anyhow::anyhow!("checkpoint refused"))
    });
    let outcome = agent.run("compute").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    assert_eq!(
        ran.load(std::sync::atomic::Ordering::Relaxed),
        0,
        "the tool body must not run when its checkpoint fails (fail-closed)"
    );
    assert_eq!(
        seen_calls.lock().unwrap().len(),
        1,
        "exactly one dispatched call was checkpointed"
    );
    assert!(seen_calls.lock().unwrap()[0].starts_with("add:"));
    assert!(
        !outcome.answer.contains("4"),
        "the failed checkpoint reason reaches the model, not a tool result: {}",
        outcome.answer
    );
}

#[test]
fn before_tool_checkpoint_runs_before_the_tool_body_after_start() {
    let order = Arc::new(std::sync::Mutex::new(Vec::<&'static str>::new()));
    let o_start = order.clone();
    let o_cp = order.clone();
    let o_body = order.clone();
    let providers = Arc::new(ProviderRegistry::new());
    providers.register(MockProvider::new("mock", "mock-model", "done\n[DONE]").with_tool("add"));
    let tools = Arc::new(RwLock::new(ToolRegistry::new()));
    tools.write().register(FnTool::new(
        ToolSpec {
            name: "add".into(),
            description: "add".into(),
            parameters: serde_json::json!({}),
        },
        move |_| {
            o_body.lock().unwrap().push("body");
            Ok("4".to_string())
        },
    ));
    let agent = Agent::new(
        providers,
        tools,
        AgentConfig {
            provider_id: "mock".into(),
            max_steps: 4,
            ..Default::default()
        },
    )
    .with_tool_start(move |_c, _n, _a| o_start.lock().unwrap().push("start"))
    .with_before_tool(move |_c, _n, _a| {
        o_cp.lock().unwrap().push("checkpoint");
        Ok(())
    });
    let outcome = agent.run("compute").unwrap();
    assert_eq!(outcome.outcome, TurnOutcome::Settled);
    let got = order.lock().unwrap().clone();
    assert_eq!(
        got,
        vec!["start", "checkpoint", "body"],
        "order was {got:?}"
    );
}
